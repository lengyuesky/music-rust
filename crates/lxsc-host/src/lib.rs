//! 宿主启动入口与业务模块登记点。
//!
//! - 新增业务模块：在本文件添加一行 `mod`。
//! - 数据库领域：在 `db/mod.rs` 添加一行 `mod`，按需 re-export；领域各自编写 `impl Db`。
//! - 新宿主能力分组：在 `hostapi/mod.rs` 添加 `mod` 与 `merge` 两行；已有八组直接改领域文件，
//!   命名为 `info/auth_users/catalog/library/reporting/playback/cover/storage`。
//! - 新 Web 领域：在 `web/mod.rs` 添加 `mod` 与 `merge` 两行；已有十组已登记，
//!   命名为 `auth/users/settings/plugins/sources/catalog/cover/library/stats/stream`。
//! - 新共享服务：只在 `state.rs` 的 `AppServices` 添加字段，并在 `AppState::new` 初始化。
//! - 音频与封面：分别进入 `media/audio.rs` 与 `media/cover.rs`；宿主外网访问统一进入 `outbound`。
//! - 第 2 段所有表已在 `src/migrations/0001_main.sql` 与 `0001_cache.sql` 建好。结构调整直接改
//!   对应 0001 并在汇报说明，不各自新增 0002；版本 1 不自动重跑，使用可丢弃开发数据或协调迁移。

pub mod config;
pub mod db;
pub mod plugins;
pub mod secret;

mod admin_api;
mod auth;
pub(crate) mod backup;
mod catalog;
mod coverart;
mod hostapi;
#[cfg(test)]
mod integration_tests;
mod library;
mod media;
mod outbound;
mod playback;
mod router;
mod settings;
mod sources;
mod state;
mod stats;
mod template;
mod web;

pub(crate) use state::AppState;

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind},
    net::SocketAddr,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use lxsc_proto::MAX_PLUGIN_ID_LEN;
use tokio::{
    net::{TcpListener, UnixListener},
    signal::unix::{SignalKind, signal},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    backup::apply::AppliedRestore,
    config::Config,
    db::Db,
    plugins::supervisor::{PluginTiming, Supervisor},
    router::{ClientAddr, ClientListener, RequestRegistry},
    secret::SecretBox,
};

/// 正在运行的宿主。退出时调用 [`Host::shutdown`] 等待所有子进程被回收。
pub struct Host {
    addr: SocketAddr,
    state: AppState,
    tcp_stop: CancellationToken,
    api_stop: CancellationToken,
    tcp_task: Option<JoinHandle<io::Result<()>>>,
    api_task: Option<JoinHandle<io::Result<()>>>,
    _socket: OwnedSocket,
    // 按声明顺序先移除套接字，再释放数据目录的排他锁。
    _lock: File,
}

impl Host {
    pub async fn start(config: Config) -> Result<Self> {
        Self::start_with_timing(config, PluginTiming::default()).await
    }

    #[doc(hidden)]
    pub async fn start_with_timing(config: Config, timing: PluginTiming) -> Result<Self> {
        ensure!(
            !config.trust_proxy || !config.trusted_proxies.is_empty(),
            "启用 trust_proxy 必须设置 trusted_proxies"
        );
        let path = config.data_dir.clone();
        let (data_dir, run_dir, lock, restore) =
            tokio::task::spawn_blocking(move || -> Result<_> {
                let (data_dir, run_dir, lock) = prepare_run(&path)?;
                let restore = AppliedRestore::begin(&data_dir)?;
                Ok((data_dir, run_dir, lock, restore))
            })
            .await
            .context("恢复准备任务异常结束")??;
        let (db, secret_box) = initialize_with_restore(&config, &data_dir, restore).await?;
        let supervisor = Supervisor::new(
            db.clone(),
            secret_box.clone(),
            run_dir.clone(),
            config.proxy.clone(),
            config.log_level.clone(),
            timing,
        );
        let bind = if config.listen.starts_with(':') {
            format!("0.0.0.0{}", config.listen)
        } else {
            config.listen.clone()
        };
        let tcp_listener = TcpListener::bind(&bind)
            .await
            .with_context(|| format!("无法监听 HTTP 地址 {bind}"))?;
        let addr = tcp_listener.local_addr()?;
        let socket_path = run_dir.join("host.sock");
        let unix_listener = UnixListener::bind(&socket_path).context("无法监听宿主能力套接字")?;
        let socket = OwnedSocket(socket_path);
        tokio::fs::set_permissions(&socket.0, fs::Permissions::from_mode(0o600)).await?;
        let requests = RequestRegistry::default();
        let state = AppState::new(config, db, secret_box, supervisor, requests).await?;
        let api = hostapi::router(state.clone());
        let ingress = router::router(state.clone());
        let tcp_stop = CancellationToken::new();
        let api_stop = CancellationToken::new();
        let cancel = tcp_stop.clone();
        let tcp_task = tokio::spawn(async move {
            axum::serve(
                ClientListener(tcp_listener),
                ingress.into_make_service_with_connect_info::<ClientAddr>(),
            )
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
        });
        let cancel = api_stop.clone();
        let api_task = tokio::spawn(async move {
            axum::serve(unix_listener, api)
                .with_graceful_shutdown(cancel.cancelled_owned())
                .await
        });
        let host = Self {
            addr,
            state,
            tcp_stop,
            api_stop,
            tcp_task: Some(tcp_task),
            api_task: Some(api_task),
            _socket: socket,
            _lock: lock,
        };
        host.state.sources.start();
        host.state.playback.start();
        if let Err(error) = host
            .state
            .supervisor
            .discover_and_start(&data_dir.join("plugins"))
            .await
        {
            let _ = host.shutdown().await;
            return Err(error);
        }
        host.state.catalog.start();
        host.state.library.start();
        host.state.backups.start();
        tracing::info!(%addr, "宿主已启动");
        Ok(host)
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn supervisor(&self) -> &Supervisor {
        &self.state.supervisor
    }

    #[doc(hidden)]
    pub async fn restart_requested(&self) {
        self.state.restart.cancelled().await;
    }

    pub async fn shutdown(mut self) -> Result<()> {
        // 先停止备份调度并等待文件操作结束，避免数据库关闭后仍有快照任务。
        self.state.backups.shutdown().await;
        // 停止接收新客户端请求，但允许插件在停止时继续使用宿主能力。
        self.tcp_stop.cancel();
        self.state.playback.request_stop();
        let tcp = finish(self.tcp_task.take()).await;
        self.state.plugin_store.shutdown().await;
        self.state.library.shutdown().await;
        self.state.playback.shutdown().await;
        self.state.sources.shutdown().await;
        self.state.catalog.shutdown().await;
        self.state.settings.shutdown().await;
        self.state.supervisor.shutdown().await;
        self.api_stop.cancel();
        let api = finish(self.api_task.take()).await;
        let _ = fs::remove_file(&self._socket.0);
        // 显式释放内核 flock，避免同进程其他线程刚 fork 尚未 exec 时延迟释放文件锁。
        let _ = self._lock.unlock();
        tcp.and(api)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.state.backups.request_stop();
        self.tcp_stop.cancel();
        self.state.plugin_store.request_stop();
        self.state.library.stop();
        self.state.playback.request_stop();
        self.state.sources.request_stop();
        self.state.catalog.stop();
        self.state.settings.request_stop();
        self.state.supervisor.request_stop();
        self.api_stop.cancel();
        // 成员声明顺序会先移除 OwnedSocket，再释放 _lock；不要在这里提前 unlock。
    }
}

async fn finish(task: Option<JoinHandle<io::Result<()>>>) -> Result<()> {
    if let Some(mut task) = task {
        match timeout(Duration::from_secs(2), &mut task).await {
            Ok(result) => result??,
            Err(_) => {
                task.abort();
                // 等待取消真正完成，确保监听器和状态句柄在进程内重启前释放。
                let _ = task.await;
                tracing::warn!("HTTP 服务在退出期限内仍有未完成的请求");
            }
        }
    }
    Ok(())
}

/// 二进制入口与进程集成测试使用同一启动和信号处理流程。
pub async fn entrypoint() -> Result<()> {
    let config = tokio::task::spawn_blocking(Config::load).await??;
    let level: tracing::Level = config.log_level.parse()?;
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(io::stderr)
        .try_init();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    loop {
        let host = Host::start(config.clone()).await?;
        let restart = tokio::select! {
            biased;
            _ = terminate.recv() => false,
            _ = interrupt.recv() => false,
            _ = host.restart_requested() => true,
        };
        if restart {
            tracing::info!("收到恢复重启请求，正在停止插件");
        } else {
            tracing::info!("收到退出信号，正在停止插件");
        }
        host.shutdown().await?;
        if !restart {
            return Ok(());
        }
    }
}

/// 恢复只覆盖密钥与数据库装配；端口占用、插件环境等后续错误不能触发数据回滚。
async fn initialize_with_restore(
    config: &Config,
    data_dir: &Path,
    mut restore: Option<AppliedRestore>,
) -> Result<(Db, SecretBox)> {
    loop {
        let initialization = initialize_data(config, data_dir).await;
        let (mut applied, error) = match initialization {
            Ok(initialized) => {
                let Some(mut applied) = restore.take() else {
                    return Ok(initialized);
                };
                let (applied, committed) = tokio::task::spawn_blocking(move || {
                    let committed = applied.commit();
                    (applied, committed)
                })
                .await
                .context("恢复提交任务异常结束")?;
                match committed {
                    Ok(()) => return Ok(initialized),
                    Err(error) => {
                        // 所有 SQLite 连接必须先关闭，才能覆盖恢复失败后的数据库文件。
                        drop(initialized);
                        (applied, error)
                    }
                }
            }
            Err(error) => {
                let Some(applied) = restore.take() else {
                    return Err(error);
                };
                (applied, error)
            }
        };
        let message = format!("恢复后的数据初始化失败：{error:#}");
        tracing::warn!(error = %error, "恢复未完成，正在回滚并重新打开原数据");
        tokio::task::spawn_blocking(move || applied.rollback(&message))
            .await
            .context("恢复回滚任务异常结束")??;
        // 恢复标记已消费，下一轮仅启动原数据；原数据本身损坏时正常返回启动错误。
    }
}

async fn initialize_data(config: &Config, data_dir: &Path) -> Result<(Db, SecretBox)> {
    let path = data_dir.to_owned();
    let key = config.secret_key.clone();
    let secret_box = tokio::task::spawn_blocking(move || SecretBox::load(&path, key.as_deref()))
        .await
        .context("密钥加载任务异常结束")??;
    let db = Db::open(data_dir).await?;
    db.server_id().await?;
    db.bootstrap_admin(&config.admin_user, &config.admin_password, &secret_box)
        .await?;
    Ok((db, secret_box))
}

struct OwnedSocket(PathBuf);

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn prepare_run(path: &Path) -> Result<(PathBuf, PathBuf, File)> {
    fs::create_dir_all(path).context("创建数据目录失败")?;
    let data_dir = path.canonicalize().context("解析数据目录失败")?;
    let run_dir = data_dir.join("run");
    // 即使尚未安装插件，也必须为最长合法 id 的套接字预留空间。
    let longest_socket = run_dir.join(format!("{}.sock", "a".repeat(MAX_PLUGIN_ID_LEN)));
    check_socket_path(&longest_socket)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(data_dir.join(".host.lock"))?;
    lock.try_lock()
        .context("无法取得数据目录锁；确认未启动另一个宿主")?;
    match fs::symlink_metadata(&run_dir) {
        Ok(metadata) => ensure!(metadata.is_dir(), "run 须为目录，不能是符号链接"),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            DirBuilder::new().mode(0o700).create(&run_dir)?
        }
        Err(error) => return Err(error).context("无法检查 run 目录"),
    }
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(&run_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    fs::create_dir_all(data_dir.join("covers"))?;
    Ok((data_dir, run_dir, lock))
}

pub(crate) fn check_socket_path(path: &Path) -> Result<()> {
    let max = if cfg!(target_os = "linux") { 107 } else { 103 };
    ensure!(
        path.as_os_str().as_encoded_bytes().len() <= max,
        "Unix 套接字路径超过 {max} 字节，请通过 LXSC_DATA_DIR 使用更短的数据目录：{}",
        path.display()
    );
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn startup_reserves_space_for_the_longest_plugin_socket() -> Result<()> {
        let root = tempfile::tempdir_in("/tmp")?;
        let root_path = root.path().canonicalize()?;
        // 数据目录在此临时根目录下；其后的 /run/ 与最长文件名占 42 字节。
        let max_component_len = 107 - root_path.as_os_str().as_encoded_bytes().len() - 1 - 42;
        let prefix = "a".repeat(max_component_len - 1);
        prepare_run(&root_path.join(format!("{prefix}b")))?;

        // 字符数不变，但 é 比 b 多占一字节。即使没有插件，启动也必须拒绝。
        let Err(error) = prepare_run(&root_path.join(format!("{prefix}é"))) else {
            panic!("应拒绝 108 字节的最长套接字路径");
        };
        let message = error.to_string();
        assert!(message.contains("107 字节"));
        assert!(message.contains("LXSC_DATA_DIR"));
        Ok(())
    }

    #[tokio::test]
    async fn 恢复后的密钥数据库或迁移失败仍以原数据启动并可再次重启() -> Result<()> {
        for failure in ["损坏数据库", "空密钥", "未来版本"] {
            let root = tempfile::tempdir_in("/tmp")?;
            let config = Config {
                data_dir: root.path().to_owned(),
                listen: "127.0.0.1:0".into(),
                admin_password: "test-admin-password".into(),
                ..Config::default()
            };
            let original = Host::start(config.clone()).await?;
            original.state.db.set_setting("恢复校验", "原数据").await?;
            let encrypted = original.state.secret_box.encrypt("原密钥可用")?;
            original.shutdown().await?;
            let path = root.path().to_owned();
            tokio::task::spawn_blocking(move || -> Result<()> {
                let pending = path.join("restore/pending");
                fs::create_dir(&pending)?;
                fs::write(
                    pending.join("manifest.json"),
                    r#"{"format":1,"keyMode":"file"}"#,
                )?;
                fs::write(
                    pending.join("metadata.json"),
                    serde_json::to_vec(&serde_json::json!({
                        "source": "失败启动测试", "backupCreatedAt": 1234,
                    }))?,
                )?;
                fs::copy(path.join("lxsc.db"), pending.join("lxsc.db"))?;
                fs::copy(path.join("secret.key"), pending.join("secret.key"))?;
                match failure {
                    "损坏数据库" => fs::write(pending.join("lxsc.db"), "这不是数据库")?,
                    "空密钥" => fs::write(pending.join("secret.key"), " ")?,
                    _ => {
                        let connection = rusqlite::Connection::open(pending.join("lxsc.db"))?;
                        connection.pragma_update(None, "user_version", Db::schema_version() + 1)?;
                    }
                }
                fs::write(pending.join("READY"), "1")?;
                Ok(())
            })
            .await??;
            let restored = Host::start(config.clone()).await?;
            assert_eq!(
                restored.state.db.setting("恢复校验").await?.as_deref(),
                Some("原数据")
            );
            assert_eq!(restored.state.secret_box.decrypt(&encrypted)?, "原密钥可用");
            let path = root.path().to_owned();
            tokio::task::spawn_blocking(move || -> Result<()> {
                let last: serde_json::Value =
                    serde_json::from_slice(&fs::read(path.join("restore/last.json"))?)?;
                assert_eq!(last["ok"], false, "{failure}");
                assert_eq!(last["source"], "失败启动测试");
                assert!(!path.join("restore/previous").exists());
                assert!(!path.join("restore/pending").exists());
                Ok(())
            })
            .await??;
            restored.shutdown().await?;
            assert!(!root.path().join("run/host.sock").exists());
            // 第三次启动必须能重新取得锁和监听同一个 Unix 套接字路径。
            Host::start(config).await?.shutdown().await?;
        }
        Ok(())
    }
}
