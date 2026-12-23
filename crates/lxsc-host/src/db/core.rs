//! SQLite 连接池、事务边界、迁移与跨领域的基础数据。

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::Serialize;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::secret::random_token;

const MAIN_MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_main.sql"),
    include_str!("../migrations/0002_source_dispatch.sql"),
    include_str!("../migrations/0003_source_dispatch_scopes.sql"),
    include_str!("../migrations/0004_source_dispatch_roles.sql"),
];
const CACHE_MIGRATIONS: &[&str] = &[include_str!("../migrations/0001_cache.sql")];
const READ_CONNECTIONS: usize = 2;

#[derive(Clone)]
pub struct Db {
    main: Arc<Connections>,
    cache: Arc<Connections>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbPoolMetricsSnapshot {
    pub read_ops: u64,
    pub write_ops: u64,
    pub read_wait_ms_total: u64,
    pub write_wait_ms_total: u64,
    pub max_wait_ms: u64,
    pub read_exec_ms_total: u64,
    pub write_exec_ms_total: u64,
    pub max_exec_ms: u64,
    pub slow_queries: u64,
    /// SQLite 主文件与 WAL/SHM 边车文件的实际磁盘占用字节数。
    pub size_bytes: u64,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbMetricsSnapshot {
    pub main: DbPoolMetricsSnapshot,
    pub cache: DbPoolMetricsSnapshot,
}

fn disk_size_bytes(path: &Path) -> u64 {
    let mut total = fs::metadata(path).map_or(0, |meta| meta.len());
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = OsString::from(path.as_os_str());
        sidecar.push(suffix);
        total =
            total.saturating_add(fs::metadata(PathBuf::from(sidecar)).map_or(0, |meta| meta.len()));
    }
    total
}

struct Connections {
    path: PathBuf,
    writer: Arc<Mutex<Connection>>,
    readers: [Arc<Mutex<Connection>>; READ_CONNECTIONS],
    next_reader: AtomicUsize,
    read_ops: AtomicU64,
    write_ops: AtomicU64,
    read_wait_ms_total: AtomicU64,
    write_wait_ms_total: AtomicU64,
    max_wait_ms: AtomicU64,
    read_exec_ms_total: AtomicU64,
    write_exec_ms_total: AtomicU64,
    max_exec_ms: AtomicU64,
    slow_queries: AtomicU64,
}

impl Connections {
    fn snapshot(&self) -> DbPoolMetricsSnapshot {
        DbPoolMetricsSnapshot {
            read_ops: self.read_ops.load(Ordering::Relaxed),
            write_ops: self.write_ops.load(Ordering::Relaxed),
            read_wait_ms_total: self.read_wait_ms_total.load(Ordering::Relaxed),
            write_wait_ms_total: self.write_wait_ms_total.load(Ordering::Relaxed),
            max_wait_ms: self.max_wait_ms.load(Ordering::Relaxed),
            read_exec_ms_total: self.read_exec_ms_total.load(Ordering::Relaxed),
            write_exec_ms_total: self.write_exec_ms_total.load(Ordering::Relaxed),
            max_exec_ms: self.max_exec_ms.load(Ordering::Relaxed),
            slow_queries: self.slow_queries.load(Ordering::Relaxed),
            size_bytes: disk_size_bytes(&self.path),
        }
    }

    fn open(path: &Path, migrations: &[&str], main: bool) -> Result<Self> {
        let mut writer = Connection::open(path)?;
        configure_connection(&writer)?;
        let mode: String = writer.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        ensure!(mode.eq_ignore_ascii_case("wal"), "SQLite 未能启用 WAL");
        migrate(&mut writer, migrations, main)?;
        let open_reader = || -> Result<_> {
            let reader = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure_connection(&reader)?;
            reader.pragma_update(None, "query_only", true)?;
            Ok(Arc::new(Mutex::new(reader)))
        };
        Ok(Self {
            path: path.to_path_buf(),
            writer: Arc::new(Mutex::new(writer)),
            readers: [open_reader()?, open_reader()?],
            next_reader: AtomicUsize::new(0),
            read_ops: AtomicU64::new(0),
            write_ops: AtomicU64::new(0),
            read_wait_ms_total: AtomicU64::new(0),
            write_wait_ms_total: AtomicU64::new(0),
            max_wait_ms: AtomicU64::new(0),
            read_exec_ms_total: AtomicU64::new(0),
            write_exec_ms_total: AtomicU64::new(0),
            max_exec_ms: AtomicU64::new(0),
            slow_queries: AtomicU64::new(0),
        })
    }

    async fn read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let started = std::time::Instant::now();
        let start = self.next_reader.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        let mut guard = None;
        for offset in 0..self.readers.len() {
            let index = (start + offset) % self.readers.len();
            if let Ok(value) = Arc::clone(&self.readers[index]).try_lock_owned() {
                guard = Some(value);
                break;
            }
        }
        let guard = match guard {
            Some(guard) => guard,
            None => {
                let first = Arc::clone(&self.readers[start]);
                let second = Arc::clone(&self.readers[(start + 1) % self.readers.len()]);
                tokio::select! {
                    guard = first.lock_owned() => guard,
                    guard = second.lock_owned() => guard,
                }
            }
        };
        self.run(guard, operation, false, started.elapsed()).await
    }

    async fn write<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let started = std::time::Instant::now();
        let guard = Arc::clone(&self.writer).lock_owned().await;
        self.run(guard, operation, true, started.elapsed()).await
    }

    async fn run<T: Send + 'static>(
        &self,
        guard: OwnedMutexGuard<Connection>,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        write: bool,
        wait: Duration,
    ) -> Result<T> {
        let wait_ms = wait.as_millis().min(u64::MAX as u128) as u64;
        if write {
            self.write_ops.fetch_add(1, Ordering::Relaxed);
            self.write_wait_ms_total
                .fetch_add(wait_ms, Ordering::Relaxed);
        } else {
            self.read_ops.fetch_add(1, Ordering::Relaxed);
            self.read_wait_ms_total
                .fetch_add(wait_ms, Ordering::Relaxed);
        }
        self.max_wait_ms.fetch_max(wait_ms, Ordering::Relaxed);
        let started = std::time::Instant::now();
        let (result, elapsed) = tokio::task::spawn_blocking(move || {
            let mut guard = guard;
            let result = operation(&mut guard);
            (result, started.elapsed())
        })
        .await
        .context("SQLite 任务异常结束")?;
        let exec_ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
        if write {
            self.write_exec_ms_total
                .fetch_add(exec_ms, Ordering::Relaxed);
        } else {
            self.read_exec_ms_total
                .fetch_add(exec_ms, Ordering::Relaxed);
        }
        self.max_exec_ms.fetch_max(exec_ms, Ordering::Relaxed);
        if exec_ms >= 100 {
            self.slow_queries.fetch_add(1, Ordering::Relaxed);
        }
        if exec_ms >= 250 {
            tracing::warn!(write, elapsed_ms = exec_ms, "SQLite 慢查询");
        }
        result
    }

    async fn read_tx<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.read(move |conn| use_transaction(conn, TransactionBehavior::Deferred, operation))
            .await
    }

    async fn write_tx<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.write(move |conn| use_transaction(conn, TransactionBehavior::Immediate, operation))
            .await
    }
}

fn use_transaction<T>(
    connection: &mut Connection,
    behavior: TransactionBehavior,
    operation: impl FnOnce(&Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let tx = connection.transaction_with_behavior(behavior)?;
    // 闭包失败时由事务的默认 Drop 行为回滚，保持原始操作错误。
    let result = operation(&tx)?;
    tx.commit()?;
    Ok(result)
}

fn configure_connection(connection: &Connection) -> Result<()> {
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "foreign_keys", true)?;
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

fn migrate(writer: &mut Connection, migrations: &[&str], main: bool) -> Result<()> {
    let tx = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let installed: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let installed = usize::try_from(installed).context("SQLite schema 版本无效")?;
    ensure!(
        installed <= migrations.len(),
        "SQLite 的 schema 版本 {installed} 高于当前宿主支持的版本 {}",
        migrations.len()
    );
    for (index, migration) in migrations.iter().enumerate().skip(installed) {
        let version = index + 1;
        tx.execute_batch(migration)
            .with_context(|| format!("执行 SQLite 第 {version} 号迁移"))?;
        tx.pragma_update(None, "user_version", version as i64)?;
        if main {
            tx.execute(
                "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [version.to_string()],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

impl Db {
    pub fn metrics(&self) -> DbMetricsSnapshot {
        DbMetricsSnapshot {
            main: self.main.snapshot(),
            cache: self.cache.snapshot(),
        }
    }

    /// 当前宿主可以迁移到的主库 schema 版本。
    pub fn schema_version() -> u32 {
        MAIN_MIGRATIONS.len() as u32
    }

    pub async fn open(data_dir: &Path) -> Result<Self> {
        let data_dir = data_dir.to_owned();
        tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&data_dir)
                .with_context(|| format!("创建数据目录 {}", data_dir.display()))?;
            let main = Connections::open(&data_dir.join("lxsc.db"), MAIN_MIGRATIONS, true)
                .context("打开 lxsc.db")?;
            let cache = Connections::open(&data_dir.join("cache.db"), CACHE_MIGRATIONS, false)
                .context("打开 cache.db")?;
            Ok(Self {
                main: Arc::new(main),
                cache: Arc::new(cache),
            })
        })
        .await
        .context("SQLite 初始化任务异常结束")?
    }

    pub async fn main_read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.main.read(operation).await
    }

    pub async fn main_write<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.main.write(operation).await
    }

    pub async fn cache_read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.cache.read(operation).await
    }

    pub async fn cache_write<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.cache.write(operation).await
    }

    /// 在主库只读池中执行 Deferred 事务，成功提交，错误回滚。
    pub(crate) async fn main_read_tx<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.main.read_tx(operation).await
    }

    /// 在主库单写连接中执行 Immediate 事务，成功提交，错误回滚。
    pub(crate) async fn main_write_tx<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.main.write_tx(operation).await
    }

    /// 在缓存库只读池中执行 Deferred 事务，成功提交，错误回滚。
    // 留给第 2 段播放缓存的多语句读取；当前尚无生产消费者。
    #[allow(dead_code)]
    pub(crate) async fn cache_read_tx<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.cache.read_tx(operation).await
    }

    /// 在缓存库单写连接中执行 Immediate 事务，成功提交，错误回滚。
    // 留给第 2 段播放缓存的多语句写入；当前尚无生产消费者。
    #[allow(dead_code)]
    pub(crate) async fn cache_write_tx<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.cache.write_tx(operation).await
    }

    pub async fn server_id(&self) -> Result<String> {
        fn read_id(connection: &Connection) -> rusqlite::Result<String> {
            connection.query_row("SELECT value FROM meta WHERE key = 'serverId'", [], |row| {
                row.get(0)
            })
        }
        let id = match self.main_read(|conn| Ok(read_id(conn).optional()?)).await? {
            Some(id) => id,
            None => {
                self.main_write_tx(|tx| {
                    tx.execute(
                        "INSERT INTO meta(key, value) VALUES ('serverId', ?1)
                         ON CONFLICT(key) DO NOTHING",
                        [random_token(16)],
                    )?;
                    Ok(read_id(tx)?)
                })
                .await?
            }
        };
        ensure!(
            id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "数据库中的 serverId 格式无效"
        );
        Ok(id)
    }

    pub(crate) async fn plugin_fault(&self, id: &str) -> Result<Option<String>> {
        let key = fault_key(id);
        self.main_read(move |conn| {
            Ok(conn
                .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                    row.get(0)
                })
                .optional()?)
        })
        .await
    }

    pub(crate) async fn set_plugin_fault(&self, id: &str, message: Option<&str>) -> Result<()> {
        let key = fault_key(id);
        let message = message.map(str::to_owned);
        self.main_write(move |conn| {
            if let Some(message) = message {
                conn.execute("INSERT INTO meta(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![key, message])?;
            } else {
                conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
            }
            Ok(())
        }).await
    }

    pub async fn setting(&self, key: &str) -> Result<Option<String>> {
        let key = key.to_owned();
        self.main_read(move |conn| {
            Ok(conn
                .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |row| {
                    row.get(0)
                })
                .optional()?)
        })
        .await
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let (key, value) = (key.to_owned(), value.to_owned());
        self.main_write(move |conn| {
            conn.execute(
                "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
        .await
    }
}

// 故障锁定使用 meta 保存，不把套接字、PID 等运行态写进插件管理表。
pub(super) fn fault_key(id: &str) -> String {
    format!("plugin-fault:{id}")
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_uses_idle_connection_and_updates_metrics() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        let _held = Arc::clone(&db.main.readers[0]).lock_owned().await;
        let value = db
            .main_read(|conn| Ok(conn.query_row("SELECT 7", [], |row| row.get::<_, i64>(0))?))
            .await?;
        assert_eq!(value, 7);
        let metrics = db.metrics();
        assert_eq!(metrics.main.read_ops, 1);
        assert_eq!(metrics.main.write_ops, 0);
        assert!(metrics.main.read_exec_ms_total <= metrics.main.max_exec_ms);
        Ok(())
    }

    #[tokio::test]
    async fn migrations_create_tables_enable_wal_and_foreign_keys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(Db::schema_version() as usize, MAIN_MIGRATIONS.len());
        let db = Db::open(dir.path()).await?;
        for is_main in [true, false] {
            let check = |conn: &rusqlite::Connection| -> Result<()> {
                let mode: String =
                    conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
                let synchronous: i64 =
                    conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
                assert_eq!(mode.to_ascii_lowercase(), "wal");
                assert_eq!(synchronous, 1);
                Ok(())
            };
            if is_main {
                db.main_write(move |conn| check(conn)).await?;
            } else {
                db.cache_write(move |conn| check(conn)).await?;
            }
        }
        db.main_read(|conn| {
            assert_eq!(
                conn.pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))?,
                "wal"
            );
            assert!(conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))?);
            assert!(conn.pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))?);
            let version: String = conn.query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(version, MAIN_MIGRATIONS.len().to_string());
            for name in [
                "meta",
                "users",
                "api_keys",
                "settings",
                "plugins",
                "plugin_storage",
                "source_instances",
                "source_schedules",
                "tracks",
                "tracks_fts",
                "board_snapshots",
                "playlists",
                "playlist_tracks",
                "playlist_history",
                "playlist_subscriptions",
                "playlist_covers",
                "stars",
                "ratings",
                "play_queues",
                "now_playing",
                "history",
                "listening_sessions",
                "listening_days",
                "playback_logs",
                "playback_events",
            ] {
                let count: u32 = conn.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name = ?1 AND type = 'table'",
                    [name],
                    |row| row.get(0),
                )?;
                assert_eq!(count, 1, "缺少表 {name}");
            }
            assert!(conn.execute("DELETE FROM settings", []).is_err());
            Ok(())
        })
        .await?;
        db.main_write(|conn| {
            assert!(conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))?);
            assert!(
                conn.execute(
                    "INSERT INTO playlist_tracks VALUES ('not-an-existing-playlist', 0, 'track')",
                    [],
                )
                .is_err()
            );
            conn.execute(
                "INSERT INTO tracks(id, platform, key, name, artists, duration_ms, json, updated_at)
                 VALUES ('tr-xx-1', 'xx', '1', '一首歌曲名字', '歌手', 0, '{}', 0)",
                [],
            )?;
            Ok(())
        })
        .await?;
        assert_eq!(fts_matches(&db, "歌曲名").await?, 1);
        db.main_write(|conn| {
            conn.execute("UPDATE tracks SET name = '另一个名字'", [])?;
            Ok(())
        })
        .await?;
        assert_eq!(fts_matches(&db, "歌曲名").await?, 0);
        assert_eq!(fts_matches(&db, "个名字").await?, 1);
        db.cache_write(|conn| {
            conn.execute("INSERT INTO cache_meta VALUES ('fingerprint', 'old')", [])?;
            Ok(())
        })
        .await?;
        drop(db);
        fs::remove_file(dir.path().join("cache.db"))?;
        let db = Db::open(dir.path()).await?;
        db.cache_read(|conn| {
            let count: u32 =
                conn.query_row("SELECT count(*) FROM cache_meta", [], |row| row.get(0))?;
            let urls: u32 =
                conn.query_row("SELECT count(*) FROM playback_urls", [], |row| row.get(0))?;
            assert_eq!(count, 0);
            assert_eq!(urls, 0);
            assert_eq!(
                conn.pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))?,
                "wal"
            );
            assert!(conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))?);
            Ok(())
        })
        .await?;
        assert_eq!(fts_matches(&db, "个名字").await?, 1);
        Ok(())
    }

    #[test]
    fn migration_failure_rolls_back_and_future_version_is_rejected() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        assert!(
            migrate(
                &mut connection,
                &["CREATE TABLE partial (id INTEGER)", "not valid SQL"],
                false,
            )
            .is_err()
        );
        let row_count: u32 =
            connection.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
        assert_eq!(row_count, 0);
        assert_eq!(
            connection.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
            0
        );
        connection.pragma_update(None, "user_version", 7)?;
        assert!(migrate(&mut connection, CACHE_MIGRATIONS, false).is_err());
        Ok(())
    }

    #[test]
    fn 音源调度迁移让旧实例未指定角色并位于第一层() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        migrate(&mut connection, &MAIN_MIGRATIONS[..1], true)?;
        insert_source(&connection, "src-old", "")?;
        migrate(&mut connection, &MAIN_MIGRATIONS[..2], true)?;
        let (role, tier): (Option<String>, i64) = connection.query_row(
            "SELECT role,tier FROM source_instances WHERE id='src-old'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((role, tier), (None, 1));
        assert!(
            connection
                .execute("UPDATE source_instances SET role='primary'", [])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn 音源分区调度迁移继承原角色并约束单边开关() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        migrate(&mut connection, &MAIN_MIGRATIONS[..2], true)?;
        insert_source(&connection, "src-v2", "role='fallback',tier=4")?;
        migrate(&mut connection, &MAIN_MIGRATIONS[..3], true)?;
        let row: (bool, bool, Option<String>, i64) = connection.query_row(
            "SELECT dispatch_enabled,tx_enabled,tx_role,tx_tier FROM source_instances WHERE id='src-v2'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        assert_eq!(row, (true, true, Some("fallback".into()), 4));
        for statement in [
            "UPDATE source_instances SET tx_role='primary'",
            "UPDATE source_instances SET dispatch_enabled=2",
            "UPDATE source_instances SET tx_enabled=-1",
        ] {
            assert!(connection.execute(statement, []).is_err(), "{statement}");
        }
        Ok(())
    }

    #[test]
    fn 音源角色迁移保留管理员指定并把未指定者定为主力且移除层级() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        migrate(&mut connection, &MAIN_MIGRATIONS[..3], true)?;
        for (id, assignment) in [
            ("src-unset", "tier=3,tx_tier=5"),
            ("src-fallback", "role='fallback',tx_role='fallback'"),
            (
                "src-split",
                "role='normal',tx_role='fallback',dispatch_enabled=0,tx_enabled=0",
            ),
        ] {
            insert_source(&connection, id, assignment)?;
        }
        migrate(&mut connection, MAIN_MIGRATIONS, true)?;
        let mut statement = connection.prepare(
            "SELECT id,role,tx_role,dispatch_enabled,tx_enabled FROM source_instances ORDER BY id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<(String, String, String, bool, bool)>>>()?;
        let row = |id: &str, role: &str, tx: &str, enabled| {
            (id.into(), role.into(), tx.into(), enabled, enabled)
        };
        assert_eq!(
            rows,
            [
                row("src-fallback", "fallback", "fallback", true),
                row("src-split", "normal", "fallback", false),
                row("src-unset", "normal", "normal", true),
            ]
        );
        for column in ["tier", "tx_tier"] {
            assert!(
                connection
                    .prepare(&format!("SELECT {column} FROM source_instances"))
                    .is_err()
            );
        }
        // 角色约束在移除层级列后仍然有效。
        for column in ["role", "tx_role"] {
            assert!(
                connection
                    .execute(
                        &format!("UPDATE source_instances SET {column}='primary'"),
                        []
                    )
                    .is_err()
            );
        }
        Ok(())
    }

    fn insert_source(connection: &Connection, id: &str, assignment: &str) -> Result<()> {
        connection.execute(
            "INSERT OR IGNORE INTO plugins(id,kind,version,origin,installed_at,updated_at)
             VALUES ('lx','source','1.0.0','local',0,0)",
            [],
        )?;
        connection.execute(
            "INSERT INTO source_instances(id,plugin_id,name,fingerprint,state,created_at,updated_at)
             VALUES (?1,'lx','旧实例','fp','ready',0,0)",
            [id],
        )?;
        if !assignment.is_empty() {
            connection.execute(
                &format!("UPDATE source_instances SET {assignment} WHERE id=?1"),
                [id],
            )?;
        }
        Ok(())
    }

    async fn fts_matches(db: &Db, query: &str) -> Result<u32> {
        let query = query.to_owned();
        db.main_read(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM tracks_fts WHERE tracks_fts MATCH ?1",
                [query],
                |row| row.get(0),
            )?)
        })
        .await
    }

    #[tokio::test]
    async fn server_id_and_settings_persist_across_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        let (left, right) = tokio::join!(db.server_id(), db.server_id());
        let id = left?;
        assert_eq!(id, right?);
        assert_eq!(hex::decode(&id)?.len(), 16);
        assert!(db.setting("search_limit").await?.is_none());
        db.set_setting("search_limit", "40").await?;
        db.set_setting("search_limit", "80").await?;
        drop(db);
        let db = Db::open(dir.path()).await?;
        assert_eq!(db.server_id().await?, id);
        assert_eq!(db.setting("search_limit").await?.as_deref(), Some("80"));
        Ok(())
    }

    #[tokio::test]
    async fn main_transactions_commit_and_roll_back_on_the_expected_connections() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        db.main_write_tx(|tx| {
            assert!(!tx.is_autocommit());
            assert!(!tx.pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))?);
            tx.execute(
                "INSERT INTO settings VALUES ('transaction', 'committed')",
                [],
            )?;
            Ok(())
        })
        .await?;
        let failed: Result<()> = db
            .main_write_tx(|tx| {
                tx.execute("UPDATE settings SET value = 'uncommitted'", [])?;
                tx.execute("INSERT INTO settings VALUES ('rollback', 'value')", [])?;
                anyhow::bail!("测试主库写事务回滚")
            })
            .await;
        assert_eq!(failed.unwrap_err().to_string(), "测试主库写事务回滚");
        let failed: Result<()> = db
            .main_read_tx(|_| anyhow::bail!("测试主库读事务退出"))
            .await;
        assert_eq!(failed.unwrap_err().to_string(), "测试主库读事务退出");
        for _ in 0..READ_CONNECTIONS {
            db.main_read_tx(|tx| {
                assert!(!tx.is_autocommit());
                assert!(tx.pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))?);
                let value: String = tx.query_row(
                    "SELECT value FROM settings WHERE key = 'transaction'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(value, "committed");
                let rolled_back: u32 = tx.query_row(
                    "SELECT count(*) FROM settings WHERE key = 'rollback'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(rolled_back, 0);
                assert!(tx.execute("DELETE FROM settings", []).is_err());
                Ok(())
            })
            .await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn cache_transactions_commit_and_roll_back_on_the_expected_connections() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        db.cache_write_tx(|tx| {
            assert!(!tx.is_autocommit());
            assert!(!tx.pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))?);
            tx.execute(
                "INSERT INTO cache_meta VALUES ('transaction', 'committed')",
                [],
            )?;
            Ok(())
        })
        .await?;
        let failed: Result<()> = db
            .cache_write_tx(|tx| {
                tx.execute("UPDATE cache_meta SET value = 'uncommitted'", [])?;
                tx.execute("INSERT INTO cache_meta VALUES ('rollback', 'value')", [])?;
                anyhow::bail!("测试缓存库写事务回滚")
            })
            .await;
        assert_eq!(failed.unwrap_err().to_string(), "测试缓存库写事务回滚");
        let failed: Result<()> = db
            .cache_read_tx(|_| anyhow::bail!("测试缓存库读事务退出"))
            .await;
        assert_eq!(failed.unwrap_err().to_string(), "测试缓存库读事务退出");
        for _ in 0..READ_CONNECTIONS {
            db.cache_read_tx(|tx| {
                assert!(!tx.is_autocommit());
                assert!(tx.pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))?);
                let value: String = tx.query_row(
                    "SELECT value FROM cache_meta WHERE key = 'transaction'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(value, "committed");
                let rolled_back: u32 = tx.query_row(
                    "SELECT count(*) FROM cache_meta WHERE key = 'rollback'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(rolled_back, 0);
                assert!(tx.execute("DELETE FROM cache_meta", []).is_err());
                Ok(())
            })
            .await?;
        }
        Ok(())
    }
}
