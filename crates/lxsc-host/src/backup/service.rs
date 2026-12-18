use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::body::{Body, Bytes};
use futures_util::StreamExt;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Notify, OwnedMutexGuard},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::{archive, crypto, models::*, schedule, types::*};
use crate::{
    config::Config,
    db::{Db, now_ms},
    secret::{SecretBox, random_token},
    stats::date,
};

pub(crate) const UPLOAD_MAX_BYTES: usize = 1024 * 1024 * 1024;
const SETTINGS_KEY: &str = "backups.settings";
const LAST_AUTO_KEY: &str = "backups.lastAuto";
const PLAN_TTL: i64 = 15 * 60_000;
const UPLOAD_TTL: i64 = 30 * 60_000;
const EXPORT_TTL: i64 = 5 * 60_000;

#[derive(Clone)]
pub(crate) struct BackupService(Arc<Inner>);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StoredSettings {
    auto: bool,
    time: String,
    keep: u32,
    passphrase: Option<String>,
    webdav: super::remote::WebDavConfig,
    s3: super::remote::S3Config,
}
impl Default for StoredSettings {
    fn default() -> Self {
        Self {
            auto: true,
            time: "04:00".into(),
            keep: 7,
            passphrase: None,
            webdav: Default::default(),
            s3: Default::default(),
        }
    }
}

struct Inner {
    root: PathBuf,
    db: Db,
    secret: SecretBox,
    external: Option<String>,
    outbound: crate::outbound::OutboundClient,
    operation: Arc<Mutex<()>>,
    restart_pending: AtomicBool,
    restart: CancellationToken,
    stop: CancellationToken,
    changed: Notify,
    task: StdMutex<Option<JoinHandle<()>>>,
    downloads: StdMutex<HashMap<String, Download>>,
}

struct Download {
    user_id: i64,
    expires_at: i64,
    file: File,
    _temp_path: tempfile::TempPath,
    passphrase: Option<String>,
    filename: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadMetadata {
    user_id: i64,
    expires_at: i64,
}

impl BackupService {
    pub(crate) async fn new(
        config: &Config,
        db: Db,
        secret: SecretBox,
        outbound: crate::outbound::OutboundClient,
        restart: CancellationToken,
    ) -> anyhow::Result<Self> {
        let root = config.data_dir.canonicalize()?;
        let directory = root.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            for path in [
                directory.join("restore"),
                directory.join("restore/uploads"),
                directory.join("restore/plans"),
            ] {
                private_dir(&path)?;
            }
            Ok(())
        })
        .await??;
        Ok(Self(Arc::new(Inner {
            root,
            db,
            secret,
            external: config.secret_key.clone().filter(|value| !value.is_empty()),
            outbound,
            operation: Arc::new(Mutex::new(())),
            restart_pending: AtomicBool::new(false),
            restart,
            stop: CancellationToken::new(),
            changed: Notify::new(),
            task: StdMutex::new(None),
            downloads: StdMutex::new(HashMap::new()),
        })))
    }

    fn lock(&self) -> Result<OwnedMutexGuard<()>> {
        if self.0.stop.is_cancelled() || self.0.restart_pending.load(Ordering::Acquire) {
            return Err(BackupError::Busy);
        }
        self.0
            .operation
            .clone()
            .try_lock_owned()
            .map_err(|_| BackupError::Busy)
    }

    pub(crate) fn start(&self) {
        let mut task = self.0.task.lock().expect("备份任务锁未中毒");
        if task.is_none() {
            let service = self.clone();
            *task = Some(tokio::spawn(async move {
                service.run().await;
            }));
        }
    }

    pub(crate) fn request_stop(&self) {
        self.0.stop.cancel();
        self.0.downloads.lock().expect("下载令牌锁未中毒").clear();
    }

    pub(crate) async fn shutdown(&self) {
        self.request_stop();
        let task = self.0.task.lock().expect("备份任务锁未中毒").take();
        if let Some(task) = task {
            let _ = task.await;
        }
        // 恢复前不能在快照或预检仍持有数据库连接时替换文件。
        let _guard = self.0.operation.lock().await;
    }

    async fn settings(&self) -> Result<StoredSettings> {
        let mut settings = self
            .0
            .db
            .setting(SETTINGS_KEY)
            .await?
            .map(|value| serde_json::from_str::<StoredSettings>(&value))
            .transpose()
            .map_err(anyhow::Error::from)?
            .unwrap_or_default();
        for value in [
            &mut settings.webdav.password,
            &mut settings.s3.secret_access_key,
        ] {
            if !value.is_empty() {
                *value = self.0.secret.decrypt(value)?;
            }
        }
        if let Some(value) = settings.passphrase.as_mut() {
            *value = self.0.secret.decrypt(value)?;
        }
        if schedule::minutes(&settings.time).is_none() || !(1..=60).contains(&settings.keep) {
            return Err(BackupError::BadRequest(
                "时间须为 00:00–23:59，保留份数须为 1–60 的整数".into(),
            ));
        }
        Ok(settings)
    }

    fn settings_view(settings: &StoredSettings) -> BackupSettings {
        BackupSettings {
            auto: settings.auto,
            time: settings.time.clone(),
            keep: settings.keep,
            has_passphrase: settings.passphrase.is_some(),
            webdav: WebDavSettingsView {
                enabled: settings.webdav.enabled,
                url: settings.webdav.url.clone(),
                username: settings.webdav.username.clone(),
                has_password: !settings.webdav.password.is_empty(),
                path: settings.webdav.path.clone(),
            },
            s3: S3SettingsView {
                enabled: settings.s3.enabled,
                endpoint: settings.s3.endpoint.clone(),
                region: settings.s3.region.clone(),
                bucket: settings.s3.bucket.clone(),
                access_key_id: settings.s3.access_key_id.clone(),
                has_secret_access_key: !settings.s3.secret_access_key.is_empty(),
                prefix: settings.s3.prefix.clone(),
                force_path_style: settings.s3.force_path_style,
            },
        }
    }

    async fn store_settings(&self, mut settings: StoredSettings) -> Result<()> {
        for value in [
            &mut settings.webdav.password,
            &mut settings.s3.secret_access_key,
        ] {
            if !value.is_empty() {
                *value = self.0.secret.encrypt(value)?;
            }
        }
        if let Some(value) = settings.passphrase.as_mut() {
            *value = self.0.secret.encrypt(value)?;
        }
        self.0
            .db
            .set_setting(
                SETTINGS_KEY,
                &serde_json::to_string(&settings).map_err(anyhow::Error::from)?,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn view(&self) -> Result<BackupsView> {
        let stored = self.settings().await?;
        let settings = Self::settings_view(&stored);
        let last = self.0.root.join("restore/last.json");
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for (target, enabled, result) in [
            (
                "webdav",
                stored.webdav.enabled,
                stored.webdav.list(&self.0.outbound).await,
            ),
            (
                "s3",
                stored.s3.enabled,
                stored.s3.list(&self.0.outbound).await,
            ),
        ] {
            match result {
                Ok(mut found) if enabled => {
                    let count = found.len();
                    let usage_bytes = found.iter().map(|entry| entry.size).sum();
                    items.extend(found.drain(..).map(|remote| BackupEntry {
                        name: remote.name,
                        kind: "remote".into(),
                        created_at: remote.modified_at.unwrap_or(0),
                        size: remote.size,
                        host_version: String::new(),
                        schema_version: 0,
                        key_included: false,
                        target: target.into(),
                        encrypted: None,
                    }));
                    targets.push(RemoteTargetStatus {
                        target: target.into(),
                        enabled,
                        ok: true,
                        count,
                        usage_bytes,
                        error: None,
                    });
                }
                Err(error) if enabled => targets.push(RemoteTargetStatus {
                    target: target.into(),
                    enabled,
                    ok: false,
                    count: 0,
                    usage_bytes: 0,
                    error: Some(error.to_string()),
                }),
                _ => targets.push(RemoteTargetStatus {
                    target: target.into(),
                    enabled,
                    ok: true,
                    count: 0,
                    usage_bytes: 0,
                    error: None,
                }),
            }
        }
        items.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.name.cmp(&a.name))
        });
        #[cfg(test)]
        let local_items = {
            let directory = self.0.root.join("backups");
            blocking(move || {
                if directory.exists() {
                    Ok(entries(&directory)?)
                } else {
                    Ok(Vec::new())
                }
            })
            .await?
        };
        #[cfg(test)]
        items.extend(local_items);
        let last_restore = blocking(move || {
            let mut last_restore = read_json_optional::<LastRestore>(&last)?;
            if let Some(last_restore) = last_restore.as_mut()
                && !last_restore.ok
            {
                last_restore.error = Some("恢复失败，请检查宿主日志".into());
            }
            Ok(last_restore)
        })
        .await?;
        let last_auto = self
            .0
            .db
            .setting(LAST_AUTO_KEY)
            .await?
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .map_err(anyhow::Error::from)?;
        let usage_bytes = targets.iter().map(|target| target.usage_bytes).sum();
        Ok(BackupsView {
            items,
            targets,
            next_auto_at: if settings.auto && (settings.webdav.enabled || settings.s3.enabled) {
                schedule::next_at(now_ms(), &settings.time)
            } else {
                None
            },
            settings,
            last_auto,
            running: self.0.operation.try_lock().is_err()
                || self.0.restart_pending.load(Ordering::Acquire),
            key_mode: self.key_mode().into(),
            usage_bytes,
            last_restore,
        })
    }

    fn key_mode(&self) -> &'static str {
        if self.0.external.is_some() {
            "external"
        } else {
            "file"
        }
    }

    pub(crate) async fn update_settings(&self, patch: SettingsPatch) -> Result<BackupsView> {
        let guard = self.lock()?;
        let service = self.clone();
        detached(async move {
            let _guard = guard;
            let mut settings = service.settings().await?;
            if let Some(auto) = patch.auto {
                settings.auto = auto;
            }
            if let Some(time) = patch.time {
                settings.time = time;
            }
            if let Some(keep) = patch.keep {
                settings.keep = keep;
            }
            if let Some(passphrase) = patch.passphrase {
                settings.passphrase = if passphrase.is_empty() {
                    None
                } else {
                    Some(passphrase)
                };
            }
            if let Some(webdav) = patch.webdav {
                if let Some(v) = webdav.enabled {
                    settings.webdav.enabled = v;
                }
                if let Some(v) = webdav.url {
                    settings.webdav.url = v;
                }
                if let Some(v) = webdav.username {
                    settings.webdav.username = v;
                }
                if let Some(v) = webdav.path {
                    settings.webdav.path = v;
                }
                if webdav.clear_password == Some(true) {
                    settings.webdav.password.clear();
                } else if let Some(v) = webdav.password.filter(|v| !v.is_empty()) {
                    settings.webdav.password = v;
                }
            }
            if let Some(s3) = patch.s3 {
                if let Some(v) = s3.enabled {
                    settings.s3.enabled = v;
                }
                if let Some(v) = s3.endpoint {
                    settings.s3.endpoint = v;
                }
                if let Some(v) = s3.region {
                    settings.s3.region = v;
                }
                if let Some(v) = s3.bucket {
                    settings.s3.bucket = v;
                }
                if let Some(v) = s3.access_key_id {
                    settings.s3.access_key_id = v;
                }
                if let Some(v) = s3.prefix {
                    settings.s3.prefix = v;
                }
                if let Some(v) = s3.force_path_style {
                    settings.s3.force_path_style = v;
                }
                if s3.clear_secret_access_key == Some(true) {
                    settings.s3.secret_access_key.clear();
                } else if let Some(v) = s3.secret_access_key.filter(|v| !v.is_empty()) {
                    settings.s3.secret_access_key = v;
                }
            }
            if schedule::minutes(&settings.time).is_none()
                || !(1..=60).contains(&settings.keep)
                || settings
                    .passphrase
                    .as_ref()
                    .is_some_and(|value| !(8..=256).contains(&value.chars().count()))
            {
                return Err(BackupError::BadRequest(
                    "时间须为 00:00–23:59，保留份数须为 1–60 的整数".into(),
                ));
            }
            service.store_settings(settings).await?;
            #[cfg(test)]
            {
                let directory = service.0.root.join("backups");
                let keep = service.settings().await?.keep as usize;
                blocking(move || {
                    if directory.exists() {
                        retain(&directory, "auto", keep)
                    } else {
                        Ok(())
                    }
                })
                .await?;
            }
            service.0.changed.notify_one();
            drop(_guard);
            service.view().await
        })
        .await
    }

    pub(crate) async fn test_remote(
        &self,
        request: TestRemoteRequest,
    ) -> Result<TestRemoteResponse> {
        let mut settings = self.settings().await?;
        match request.target {
            super::remote::RemoteTarget::WebDav => {
                let patch = request.webdav.unwrap_or_default();
                if let Some(v) = patch.enabled {
                    settings.webdav.enabled = v;
                }
                if let Some(v) = patch.url {
                    settings.webdav.url = v;
                }
                if let Some(v) = patch.username {
                    settings.webdav.username = v;
                }
                if let Some(v) = patch.path {
                    settings.webdav.path = v;
                }
                if patch.clear_password == Some(true) {
                    settings.webdav.password.clear();
                } else if let Some(v) = patch.password.filter(|v| !v.is_empty()) {
                    settings.webdav.password = v;
                }
                settings.webdav.test(&self.0.outbound).await?;
            }
            super::remote::RemoteTarget::S3 => {
                let patch = request.s3.unwrap_or_default();
                if let Some(v) = patch.endpoint {
                    settings.s3.endpoint = v;
                }
                if let Some(v) = patch.region {
                    settings.s3.region = v;
                }
                if let Some(v) = patch.bucket {
                    settings.s3.bucket = v;
                }
                if let Some(v) = patch.access_key_id {
                    settings.s3.access_key_id = v;
                }
                if let Some(v) = patch.prefix {
                    settings.s3.prefix = v;
                }
                if let Some(v) = patch.force_path_style {
                    settings.s3.force_path_style = v;
                }
                if patch.clear_secret_access_key == Some(true) {
                    settings.s3.secret_access_key.clear();
                } else if let Some(v) = patch.secret_access_key.filter(|v| !v.is_empty()) {
                    settings.s3.secret_access_key = v;
                }
                settings.s3.test(&self.0.outbound).await?;
            }
        }
        Ok(TestRemoteResponse {
            ok: true,
            message: "远端连接成功".into(),
        })
    }

    #[cfg(test)]
    pub(crate) async fn create(&self) -> Result<CreateBackupResult> {
        self.create_target(None).await
    }

    pub(crate) async fn create_target(
        &self,
        target: Option<super::remote::RemoteTarget>,
    ) -> Result<CreateBackupResult> {
        let guard = self.lock()?;
        let service = self.clone();
        detached(async move {
            let _guard = guard;
            service.snapshot("manual", target).await
        })
        .await
    }

    async fn pack_snapshot(&self, kind: &str) -> Result<(String, Manifest, tempfile::TempPath)> {
        self.0.db.server_id().await?;
        let work_root = self.0.root.join("restore");
        let work_dir_root = work_root.clone();
        let temporary = blocking(move || {
            Ok(tempfile::Builder::new()
                .prefix("snapshot-")
                .tempdir_in(work_dir_root)?)
        })
        .await?;
        let snapshot = temporary.path().join("lxsc.db");
        self.0
            .db
            .main_read(move |connection| {
                // 池中的连接带 query_only，单独的只读连接允许 VACUUM INTO 写入新文件而不开放主库写权限。
                let main: String = connection.query_row(
                    "SELECT file FROM pragma_database_list WHERE name='main'",
                    [],
                    |row| row.get(0),
                )?;
                let reader = Connection::open_with_flags(
                    main,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                reader.busy_timeout(Duration::from_secs(30))?;
                reader.execute(
                    "VACUUM INTO ?1",
                    [snapshot
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("快照路径不是有效 UTF-8"))?],
                )?;
                Ok(())
            })
            .await?;
        let root = self.0.root.clone();
        let kind = kind.to_owned();
        let mode = self.key_mode().to_owned();
        let fingerprint = self.0.secret.fingerprint();
        blocking(move || {
            let directory = temporary.path();
            fs::set_permissions(directory.join("lxsc.db"), fs::Permissions::from_mode(0o600))?;
            let snapshot =
                Connection::open(directory.join("lxsc.db")).map_err(anyhow::Error::from)?;
            let journal_mode: String = snapshot
                .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
                .map_err(anyhow::Error::from)?;
            if !journal_mode.eq_ignore_ascii_case("delete") {
                return Err(BackupError::Invalid("快照未能转换为独立数据库文件".into()));
            }
            drop(snapshot);
            assert_no_sidecars(directory)?;
            let mut files = vec![archive::file_digest(&directory.join("lxsc.db"))?];
            if mode == "file" {
                let mut source = private_file(&root.join("secret.key"))?;
                let mut destination = create_private(&directory.join("secret.key"))?;
                std::io::copy(&mut source, &mut destination)?;
                destination.sync_all()?;
                files.push(archive::file_digest(&directory.join("secret.key"))?);
            }
            let conn = Connection::open_with_flags(
                directory.join("lxsc.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(anyhow::Error::from)?;
            let schema_version = conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(anyhow::Error::from)?;
            let server_id = conn
                .query_row("SELECT value FROM meta WHERE key='serverId'", [], |row| {
                    row.get(0)
                })
                .map_err(anyhow::Error::from)?;
            drop(conn);
            let manifest = Manifest {
                format: 1,
                kind,
                created_at: now_ms(),
                host_version: env!("CARGO_PKG_VERSION").into(),
                schema_version,
                server_id,
                key_mode: mode,
                key_fingerprint: fingerprint,
                files,
            };
            let name = available_name(directory, manifest.created_at, &manifest.kind)?;
            let path = directory.join(&name);
            archive::pack(directory, &path, &manifest)?;
            let out_path = tempfile::Builder::new()
                .prefix("export-")
                .tempfile_in(&work_root)?
                .into_temp_path();
            fs::rename(&path, &out_path)?;
            Ok((name, manifest, out_path))
        })
        .await
    }

    async fn snapshot(
        &self,
        kind: &str,
        target: Option<super::remote::RemoteTarget>,
    ) -> Result<CreateBackupResult> {
        let (name, manifest, archive_path) = self.pack_snapshot(kind).await?;
        let settings = self.settings().await?;
        let default_passphrase = settings.passphrase.clone();
        let keep = settings.keep as usize;
        let work_root = self.0.root.join("restore");
        let (result, bytes) = blocking(move || {
            let bytes = if let Some(passphrase) = default_passphrase.as_ref() {
                let mut encrypted = tempfile::Builder::new()
                    .prefix("encrypted-")
                    .tempfile_in(&work_root)?;
                fs::set_permissions(encrypted.path(), fs::Permissions::from_mode(0o600))?;
                crypto::encrypt(
                    File::open(&archive_path)?,
                    encrypted.as_file_mut(),
                    passphrase,
                )?;
                encrypted.as_file().sync_all()?;
                fs::read(encrypted.path())?
            } else {
                fs::read(&archive_path)?
            };
            let mut item = entry(name, &manifest, bytes.len() as u64);
            item.encrypted = Some(default_passphrase.is_some());
            Ok((item, bytes))
        })
        .await?;
        let selected: Vec<super::remote::RemoteTarget> = match target {
            Some(target) => vec![target],
            None => [
                (super::remote::RemoteTarget::WebDav, settings.webdav.enabled),
                (super::remote::RemoteTarget::S3, settings.s3.enabled),
            ]
            .into_iter()
            .filter_map(|(target, enabled)| enabled.then_some(target))
            .collect(),
        };
        if selected.is_empty() {
            #[cfg(test)]
            {
                let path = self.0.root.join("backups").join(&result.name);
                let root = self.0.root.join("backups");
                blocking(move || {
                    private_dir(&root)?;
                    let mut file = create_private(&path)?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                    retain(&root, "auto", keep)?;
                    Ok(())
                })
                .await?;
                return Ok(CreateBackupResult {
                    name: result.name,
                    size: result.size,
                    encrypted: result.encrypted.unwrap_or(false),
                    results: vec![],
                });
            }
            #[cfg(not(test))]
            return Err(BackupError::BadRequest(
                "请先启用至少一个远端备份目标".into(),
            ));
        }
        let mut results = Vec::new();
        for target in selected {
            let result = match target {
                super::remote::RemoteTarget::WebDav => {
                    settings
                        .webdav
                        .upload(&self.0.outbound, &result.name, bytes.clone())
                        .await
                }
                super::remote::RemoteTarget::S3 => {
                    settings
                        .s3
                        .upload(&self.0.outbound, &result.name, bytes.clone())
                        .await
                }
            };
            let mut status = TargetPushResult {
                target: target.as_str().into(),
                ok: result.is_ok(),
                error: result.err().map(|e| e.to_string()),
            };
            if status.ok {
                let list = match target {
                    super::remote::RemoteTarget::WebDav => {
                        settings.webdav.list(&self.0.outbound).await
                    }
                    super::remote::RemoteTarget::S3 => settings.s3.list(&self.0.outbound).await,
                };
                if let Ok(mut entries) = list {
                    entries.sort_by(|a, b| b.name.cmp(&a.name));
                    for stale in entries.into_iter().skip(keep) {
                        let removed = match target {
                            super::remote::RemoteTarget::WebDav => {
                                settings.webdav.delete(&self.0.outbound, &stale.name).await
                            }
                            super::remote::RemoteTarget::S3 => {
                                settings.s3.delete(&self.0.outbound, &stale.name).await
                            }
                        };
                        if let Err(error) = removed {
                            status.error = Some(error.to_string());
                            status.ok = false;
                        }
                    }
                }
            }
            results.push(status);
        }
        if results.iter().all(|result| !result.ok) {
            return Err(BackupError::BadRequest("所有远端备份目标均失败".into()));
        }
        Ok(CreateBackupResult {
            name: result.name,
            size: result.size,
            encrypted: result.encrypted.unwrap_or(false),
            results,
        })
    }

    pub(crate) async fn delete(
        &self,
        target: super::remote::RemoteTarget,
        name: String,
    ) -> Result<()> {
        validate_name(&name)?;
        let _guard = self.lock()?;
        let settings = self.settings().await?;
        match target {
            super::remote::RemoteTarget::WebDav => {
                settings.webdav.delete(&self.0.outbound, &name).await
            }
            super::remote::RemoteTarget::S3 => settings.s3.delete(&self.0.outbound, &name).await,
        }
    }

    #[cfg(test)]
    pub(crate) async fn export(
        &self,
        user_id: i64,
        name: String,
        passphrase: Option<String>,
    ) -> Result<ExportView> {
        validate_name(&name)?;
        if passphrase
            .as_ref()
            .is_some_and(|value| !(8..=256).contains(&value.chars().count()))
        {
            return Err(BackupError::BadRequest("下载口令须为 8–256 个字符".into()));
        }
        let path = self.0.root.join("backups").join(&name);
        let temporary = tempfile::Builder::new()
            .prefix("export-test-")
            .tempfile_in(self.0.root.join("restore"))?;
        std::fs::copy(path, temporary.path())?;
        let encrypted = passphrase.is_some();
        let filename = format!(
            "lxsc-backup-{}{}.lxscbak",
            &name[5..20],
            if encrypted { "-encrypted" } else { "" }
        );
        let temp_path = temporary.into_temp_path();
        let file = File::open(&temp_path)?;
        let token = random_token(32);
        let expires_at = now_ms() + EXPORT_TTL;
        self.0.downloads.lock().expect("下载令牌锁未中毒").insert(
            token.clone(),
            Download {
                user_id,
                expires_at,
                file,
                _temp_path: temp_path,
                passphrase,
                filename: filename.clone(),
            },
        );
        Ok(ExportView {
            url: format!("/web/api/backups/downloads/{token}"),
            expires_at,
            encrypted,
            filename,
        })
    }

    fn register_download(
        &self,
        user_id: i64,
        name: &str,
        temp_path: tempfile::TempPath,
        passphrase: Option<String>,
        already_encrypted: bool,
    ) -> Result<ExportView> {
        let file = File::open(&temp_path)?;
        let encrypted = already_encrypted || passphrase.is_some();
        let filename = format!(
            "lxsc-backup-{}{}.lxscbak",
            &name[5..20],
            if encrypted { "-encrypted" } else { "" }
        );
        let token = random_token(32);
        let expires_at = now_ms() + EXPORT_TTL;
        let mut downloads = self.0.downloads.lock().expect("下载令牌锁未中毒");
        downloads.retain(|_, item| item.expires_at > now_ms());
        if downloads.len() >= 64 {
            return Err(BackupError::Busy);
        }
        downloads.insert(
            token.clone(),
            Download {
                user_id,
                expires_at,
                file,
                _temp_path: temp_path,
                passphrase,
                filename: filename.clone(),
            },
        );
        Ok(ExportView {
            url: format!("/web/api/backups/downloads/{token}"),
            expires_at,
            encrypted,
            filename,
        })
    }

    pub(crate) async fn export_live(
        &self,
        user_id: i64,
        passphrase: Option<String>,
    ) -> Result<ExportView> {
        let passphrase = passphrase.filter(|value| !value.is_empty());
        if passphrase
            .as_ref()
            .is_some_and(|value| !(8..=256).contains(&value.chars().count()))
        {
            return Err(BackupError::BadRequest("下载口令须为 8–256 个字符".into()));
        }
        let guard = self.lock()?;
        let service = self.clone();
        detached(async move {
            let _guard = guard;
            let (name, _manifest, temp_path) = service.pack_snapshot("manual").await?;
            service.register_download(user_id, &name, temp_path, passphrase, false)
        })
        .await
    }

    pub(crate) async fn export_remote(
        &self,
        user_id: i64,
        target: super::remote::RemoteTarget,
        name: String,
        passphrase: Option<String>,
    ) -> Result<ExportView> {
        validate_name(&name)?;
        let passphrase = passphrase.filter(|value| !value.is_empty());
        if passphrase
            .as_ref()
            .is_some_and(|value| !(8..=256).contains(&value.chars().count()))
        {
            return Err(BackupError::BadRequest("下载口令须为 8–256 个字符".into()));
        }
        let _guard = self.lock()?;
        let settings = self.settings().await?;
        let bytes = match target {
            super::remote::RemoteTarget::WebDav => {
                settings.webdav.download(&self.0.outbound, &name).await?
            }
            super::remote::RemoteTarget::S3 => {
                settings.s3.download(&self.0.outbound, &name).await?
            }
        };
        let work_root = self.0.root.join("restore");
        let (temp_path, already_encrypted) = blocking(move || {
            let mut temp_file = tempfile::Builder::new()
                .prefix("export-")
                .tempfile_in(&work_root)?;
            fs::set_permissions(temp_file.path(), fs::Permissions::from_mode(0o600))?;
            temp_file.write_all(&bytes)?;
            temp_file.as_file().sync_all()?;
            let already_encrypted = crypto::is_encrypted(temp_file.path())?;
            Ok((temp_file.into_temp_path(), already_encrypted))
        })
        .await?;
        let passphrase = if already_encrypted { None } else { passphrase };
        self.register_download(user_id, &name, temp_path, passphrase, already_encrypted)
    }

    pub(crate) async fn download(&self, user_id: i64, token: &str) -> Result<(String, Body)> {
        let guard = self.lock()?;
        let download = {
            let mut downloads = self.0.downloads.lock().expect("下载令牌锁未中毒");
            let item = downloads.get(token).ok_or(BackupError::NotFound)?;
            if item.user_id != user_id || item.expires_at <= now_ms() {
                return Err(BackupError::NotFound);
            }
            downloads.remove(token).ok_or(BackupError::NotFound)?
        };
        let stop = self.0.stop.clone();
        let filename = download.filename;
        let (sender, receiver) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(4);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let mut writer = StreamWriter {
                sender: sender.clone(),
                stop,
            };
            let result = match download.passphrase {
                Some(passphrase) => crypto::encrypt(download.file, &mut writer, &passphrase),
                None => std::io::copy(
                    &mut std::io::BufReader::with_capacity(64 * 1024, download.file),
                    &mut writer,
                )
                .map(|_| ())
                .map_err(BackupError::from),
            };
            if let Err(error) = result {
                tracing::warn!(error = %error, "备份下载失败");
                let _ = sender.try_send(Err(std::io::Error::other("备份下载失败，请检查宿主日志")));
            }
        });
        let body = Body::from_stream(futures_util::stream::unfold(
            receiver,
            |mut receiver| async { receiver.recv().await.map(|chunk| (chunk, receiver)) },
        ));
        Ok((filename, body))
    }

    pub(crate) async fn upload(&self, user_id: i64, body: Body) -> Result<UploadView> {
        let _guard = self.lock()?;
        let dir = self.0.root.join("restore/uploads");
        let temporary = tempfile::Builder::new()
            .prefix("upload-")
            .tempfile_in(&dir)?;
        let mut file = tokio::fs::File::from_std(temporary.reopen()?);
        let mut stream = body.into_data_stream();
        let mut size = 0u64;
        loop {
            let chunk = tokio::select! {
                () = self.0.stop.cancelled() => return Err(BackupError::Busy),
                result = tokio::time::timeout(Duration::from_secs(30), stream.next()) => result.map_err(|_| BackupError::BadRequest("上传超时，请重试".into()))?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            let chunk =
                chunk.map_err(|_| BackupError::BadRequest("上传中断或超过 1 GiB 上限".into()))?;
            size = size
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| BackupError::BadRequest("上传超过 1 GiB 上限".into()))?;
            if size > UPLOAD_MAX_BYTES as u64 {
                return Err(BackupError::BadRequest("上传超过 1 GiB 上限".into()));
            }
            file.write_all(&chunk).await?;
        }
        file.sync_all().await?;
        drop(file);
        let upload_id = random_token(16);
        let id = upload_id.clone();
        let encrypted = blocking(move || {
            let encrypted = crypto::is_encrypted(temporary.path())?;
            let target = dir.join(&id);
            temporary
                .persist_noclobber(&target)
                .map_err(|error| error.error)?;
            write_json(
                &dir.join(format!("{id}.json")),
                &UploadMetadata {
                    user_id,
                    expires_at: now_ms() + UPLOAD_TTL,
                },
            )?;
            Ok(encrypted)
        })
        .await?;
        Ok(UploadView {
            upload_id,
            encrypted,
            size,
        })
    }

    pub(crate) async fn prepare(
        &self,
        user_id: i64,
        request: PrepareRequest,
    ) -> Result<RestorePlan> {
        let guard = self.lock()?;
        let service = self.clone();
        detached(async move {
            let _guard = guard;
            let mut request = request;
            let root = service.0.root.clone();
            let settings = service.settings().await?;
            if request.passphrase.as_deref().is_none_or(str::is_empty) {
                request.passphrase = settings.passphrase.clone();
            }
            if let Some(target) = request.target.take() {
                let name = request
                    .backup
                    .take()
                    .ok_or_else(|| BackupError::BadRequest("请选择远端备份文件".into()))?;
                validate_name(&name)?;
                let bytes = match target {
                    super::remote::RemoteTarget::WebDav => {
                        settings.webdav.download(&service.0.outbound, &name).await?
                    }
                    super::remote::RemoteTarget::S3 => {
                        settings.s3.download(&service.0.outbound, &name).await?
                    }
                };
                let id = random_token(16);
                let target_path = root.join("restore/uploads").join(&id);
                let metadata_path = root.join("restore/uploads").join(format!("{id}.json"));
                let user_id_copy = user_id;
                let size = bytes.len();
                blocking(move || {
                    if size > UPLOAD_MAX_BYTES {
                        return Err(BackupError::BadRequest("备份超过 1 GiB 上限".into()));
                    }
                    let mut file = create_private(&target_path)?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                    write_json(
                        &metadata_path,
                        &UploadMetadata {
                            user_id: user_id_copy,
                            expires_at: now_ms() + UPLOAD_TTL,
                        },
                    )?;
                    Ok(())
                })
                .await?;
                request.upload_id = Some(id);
            } else if request.backup.is_some() {
                #[cfg(not(test))]
                return Err(BackupError::BadRequest(
                    "仅支持上传文件或指定远端备份".into(),
                ));
            }
            let external = service.0.external.clone();
            blocking(move || prepare_plan(&root, external.as_deref(), user_id, request)).await
        })
        .await
    }

    pub(crate) async fn cancel(&self, user_id: i64, token: String) -> Result<()> {
        validate_token(&token)?;
        let _guard = self.lock()?;
        let directory = self.0.root.join("restore/plans").join(token);
        blocking(move || {
            let metadata: PlanMetadata = read_json(&directory.join("metadata.json"))?;
            if metadata.user_id != user_id {
                return Err(BackupError::NotFound);
            }
            fs::remove_dir_all(directory)?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn confirm(&self, user_id: i64, token: String) -> Result<()> {
        validate_token(&token)?;
        let guard = self.lock()?;
        let service = self.clone();
        detached(async move {
            let _guard = guard;
            let directory = service.0.root.join("restore/plans").join(&token);
            let check = directory.clone();
            blocking(move || {
                let metadata: PlanMetadata = read_json(&check.join("metadata.json"))?;
                if metadata.user_id != user_id || metadata.expires_at <= now_ms() {
                    return Err(BackupError::NotFound);
                }
                Ok(())
            })
            .await?;
            // 恢复确认只提交已预检快照；不在本地创建额外备份文件。
            let root = service.0.root.clone();
            let external = service.0.external.clone();
            blocking(move || {
                let manifest: Manifest = read_json(&directory.join("manifest.json"))?;
                archive::validate_snapshot(
                    &directory,
                    &manifest,
                    Db::schema_version(),
                    external.as_deref(),
                )?;
                assert_no_sidecars(&directory)?;
                let pending = root.join("restore/pending");
                if pending.exists() {
                    return Err(BackupError::Busy);
                }
                fs::rename(&directory, &pending)?;
                let mut ready = create_private(&pending.join("READY"))?;
                ready.write_all(b"1")?;
                ready.sync_all()?;
                File::open(&pending)?.sync_all()?;
                File::open(root.join("restore"))?.sync_all()?;
                Ok(())
            })
            .await?;
            service.0.restart_pending.store(true, Ordering::Release);
            let restart = service.0.restart.clone();
            let stop = service.0.stop.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = stop.cancelled() => (),
                    () = tokio::time::sleep(Duration::from_millis(300)) => restart.cancel(),
                }
            });
            Ok(())
        })
        .await
    }

    async fn run(&self) {
        let startup_at = now_ms();
        let mut catch_up = Some(startup_at + 5 * 60_000);
        let mut last_attempt = 0i64;
        loop {
            let notified = self.0.changed.notified();
            let settings = match self.settings().await {
                Ok(settings) => settings,
                Err(error) => {
                    tracing::warn!(%error, "读取自动备份设置失败");
                    StoredSettings {
                        auto: false,
                        ..Default::default()
                    }
                }
            };
            let now = now_ms();
            let due = schedule::latest_due_at(now, &settings.time).unwrap_or(now);
            let should_check = settings.auto
                && (settings.webdav.enabled || settings.s3.enabled)
                && (due > startup_at || catch_up.is_none() || catch_up.is_some_and(|at| at <= now));
            if should_check && due > last_attempt {
                match Ok::<i64, anyhow::Error>(0) {
                    Ok(latest) if latest < due => {
                        if let Ok(guard) = self.lock() {
                            last_attempt = due;
                            let result = self.snapshot("auto", None).await;
                            let last = LastAuto {
                                at: now_ms(),
                                ok: result.is_ok(),
                                error: result
                                    .as_ref()
                                    .err()
                                    .map(|_| "自动备份失败，请检查磁盘空间与宿主日志".into()),
                                name: result.as_ref().ok().map(|entry| entry.name.clone()),
                            };
                            if let Err(error) = &result {
                                tracing::warn!(%error, "自动备份失败");
                            }
                            if let Ok(value) = serde_json::to_string(&last)
                                && let Err(error) =
                                    self.0.db.set_setting(LAST_AUTO_KEY, &value).await
                            {
                                tracing::warn!(%error, "记录自动备份结果失败");
                            }
                            drop(guard);
                        }
                    }
                    Err(error) => tracing::warn!(%error, "扫描自动备份失败"),
                    _ => (),
                }
            }
            if catch_up.is_some_and(|at| at <= now) {
                catch_up = None;
            }
            if let Ok(guard) = self.lock() {
                let root = self.0.root.clone();
                if let Err(error) = blocking(move || cleanup(&root, now_ms())).await {
                    tracing::warn!(%error, "清理备份临时文件失败");
                }
                drop(guard);
            }
            self.0
                .downloads
                .lock()
                .expect("下载令牌锁未中毒")
                .retain(|_, item| item.expires_at > now_ms());
            let mut wake_at = now + 60_000;
            if settings.auto && (settings.webdav.enabled || settings.s3.enabled) {
                if let Some(next) = schedule::next_at(now, &settings.time) {
                    wake_at = wake_at.min(next);
                }
                if let Some(catch_up) = catch_up {
                    wake_at = wake_at.min(catch_up);
                }
            }
            tokio::select! {
                biased;
                () = self.0.stop.cancelled() => break,
                () = notified => (),
                () = tokio::time::sleep(Duration::from_millis(schedule::wait_millis(now_ms(), wake_at))) => (),
            }
        }
    }
}

struct StreamWriter {
    sender: tokio::sync::mpsc::Sender<std::io::Result<Bytes>>,
    stop: CancellationToken,
}
impl Write for StreamWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut chunk = Ok(Bytes::copy_from_slice(data));
        loop {
            if self.stop.is_cancelled() {
                // std::io::copy 与 Write::write_all 重试 Interrupted；BrokenPipe 才能确保取消终止。
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            match self.sender.try_send(chunk) {
                Ok(()) => return Ok(data.len()),
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(returned)) => {
                    chunk = returned;
                    // 下载者不再消费正文时，退出信号仍须打断背压，不能拖住目录锁释放。
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn detached<T: Send + 'static>(
    future: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(future).await.map_err(anyhow::Error::from)?
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(anyhow::Error::from)?
}

fn prepare_plan(
    root: &Path,
    external: Option<&str>,
    user_id: i64,
    request: PrepareRequest,
) -> Result<RestorePlan> {
    let (source, source_name, upload) = match (request.backup, request.upload_id) {
        #[cfg(test)]
        (Some(name), None) => {
            validate_name(&name)?;
            (root.join("backups").join(&name), name, None)
        }
        #[cfg(not(test))]
        (Some(_), None) => {
            return Err(BackupError::BadRequest(
                "仅支持上传文件或指定远端备份".into(),
            ));
        }
        (None, Some(id)) => {
            validate_token(&id)?;
            let source = root.join("restore/uploads").join(&id);
            let metadata: UploadMetadata = read_json(&source.with_extension("json"))?;
            if metadata.user_id != user_id || metadata.expires_at <= now_ms() {
                return Err(BackupError::NotFound);
            }
            (source.clone(), format!("上传备份 {id}"), Some(source))
        }
        _ => {
            return Err(BackupError::BadRequest(
                "请选择本机备份或上传文件中的一种".into(),
            ));
        }
    };
    let _source_file = private_file(&source)?;
    let temporary = tempfile::Builder::new()
        .prefix("prepare-")
        .tempdir_in(root.join("restore"))?;
    let decrypted;
    let package = if crypto::is_encrypted(&source)? {
        let passphrase = request
            .passphrase
            .filter(|value| !value.is_empty())
            .ok_or(BackupError::BadPassphrase)?;
        if passphrase.chars().count() > 256 {
            return Err(BackupError::BadPassphrase);
        }
        decrypted = temporary.path().join("decrypted.lxscbak");
        let mut output = create_private(&decrypted)?;
        crypto::decrypt(private_file(&source)?, &mut output, &passphrase)?;
        output.sync_all()?;
        decrypted.as_path()
    } else {
        source.as_path()
    };
    let extracted = temporary.path().join("plan");
    private_dir(&extracted)?;
    let manifest = archive::unpack(package, &extracted)?;
    archive::validate_snapshot(&extracted, &manifest, Db::schema_version(), external)?;
    let (summary, warnings) = summarize(root, &extracted, source_name.clone(), &manifest)?;
    assert_no_sidecars(&extracted)?;
    let token = random_token(16);
    let expires_at = now_ms() + PLAN_TTL;
    write_json(
        &extracted.join("metadata.json"),
        &PlanMetadata {
            user_id,
            expires_at,
            source: source_name,
            backup_created_at: manifest.created_at,
        },
    )?;
    let plans = root.join("restore/plans");
    if fs::read_dir(&plans)?.count() >= 32 {
        return Err(BackupError::Busy);
    }
    fs::rename(&extracted, plans.join(&token))?;
    File::open(plans)?.sync_all()?;
    if let Some(upload) = upload {
        fs::remove_file(&upload)?;
        fs::remove_file(upload.with_extension("json"))?;
    }
    Ok(RestorePlan {
        token,
        expires_at,
        summary,
        warnings,
    })
}

fn summarize(
    root: &Path,
    directory: &Path,
    name: String,
    manifest: &Manifest,
) -> Result<(RestoreSummary, Vec<String>)> {
    let connection = archive::open_snapshot(&directory.join("lxsc.db"))?;
    let read = || -> anyhow::Result<_> {
        let count = |table: &str| -> anyhow::Result<u64> {
            Ok(
                connection.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get::<_, i64>(0).map(|value| value as u64)
                })?,
            )
        };
        let users = count("users")?;
        let playlists = count("playlists")?;
        let source_instances = count("source_instances")?;
        let mut statement =
            connection.prepare("SELECT id,kind,version FROM plugins ORDER BY id")?;
        let plugins = statement
            .query_map([], |row| {
                Ok(SummaryPlugin {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    version: row.get(2)?,
                    installed_here: false,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((users, playlists, source_instances, plugins))
    };
    let (users, playlists, source_instances, mut plugins) = read().map_err(|error| {
        tracing::warn!(error = %error, "读取备份数据库摘要失败");
        BackupError::Invalid("备份内的数据库已损坏".into())
    })?;
    let mut warnings = vec!["恢复会覆盖当前用户、口令与 API key；重启会清空所有网页登录会话，备份时的 Cookie 也会失效，请重新登录。插件包不在备份内。".into()];
    if manifest.schema_version < Db::schema_version() {
        warnings.push("备份来自较旧的数据结构，恢复时将自动迁移到当前版本。".into());
    }
    for plugin in &mut plugins {
        let kind = match plugin.kind.as_str() {
            "source" => "sources",
            "platform" => "platforms",
            "service" => "services",
            _ => return Err(BackupError::Invalid("插件类型无效".into())),
        };
        if !lxsc_proto::validate_plugin_id(&plugin.id) {
            return Err(BackupError::Invalid("备份含有无效插件标识".into()));
        }
        let path = root
            .join("plugins")
            .join(kind)
            .join(&plugin.id)
            .join("plugin.json");
        let disk = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<lxsc_proto::Manifest>(&bytes).ok())
            .filter(|disk| disk.id == plugin.id);
        plugin.installed_here = disk.is_some();
        match disk {
            None => warnings.push(format!("插件 {} 的本机清单缺失，恢复后需要重新安装。", plugin.id)),
            Some(disk) if disk.version != plugin.version => warnings.push(format!("插件 {}：备份登记版本为 {}，本机包为 {}；恢复后按本机版本运行并更新登记，保留备份中的启用状态与设置。", plugin.id, plugin.version, disk.version)),
            _ => (),
        }
    }
    warnings.push(
        "本机存在但备份未登记的有效插件会按现有发现逻辑重新登记并默认启用；挂载冲突时会停用。"
            .into(),
    );
    Ok((
        RestoreSummary {
            name,
            kind: Some(manifest.kind.clone()),
            created_at: manifest.created_at,
            host_version: manifest.host_version.clone(),
            schema_version: manifest.schema_version,
            current_schema_version: Db::schema_version(),
            key_mode: manifest.key_mode.clone(),
            users,
            playlists,
            source_instances,
            plugins,
        },
        warnings,
    ))
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    let valid = || -> Option<()> {
        let value = name.strip_prefix("lxsc-")?.strip_suffix(".lxscbak")?;
        if value.len() < 20
            || !value.as_bytes().get(..8)?.iter().all(u8::is_ascii_digit)
            || value.as_bytes()[8] != b'-'
            || !value.as_bytes().get(9..15)?.iter().all(u8::is_ascii_digit)
            || value.as_bytes()[15] != b'-'
        {
            return None;
        }
        let kind = &value[16..];
        let suffix = ["auto", "manual", "pre_restore"]
            .into_iter()
            .find_map(|prefix| kind.strip_prefix(prefix))?;
        if suffix.is_empty() {
            return Some(());
        }
        let sequence = suffix.strip_prefix('-')?;
        (!sequence.is_empty() && sequence.bytes().all(|byte| byte.is_ascii_digit())).then_some(())
    };
    if !name.is_ascii() || valid().is_none() {
        return Err(BackupError::BadRequest("备份文件名无效".into()));
    }
    Ok(())
}

fn validate_token(token: &str) -> Result<()> {
    if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(BackupError::NotFound);
    }
    Ok(())
}

fn available_name(directory: &Path, created_at: i64, kind: &str) -> Result<String> {
    let stem = timestamp(created_at);
    for sequence in 1..=10_000 {
        let suffix = if sequence == 1 {
            String::new()
        } else {
            format!("-{sequence}")
        };
        let name = format!("lxsc-{stem}-{kind}{suffix}.lxscbak");
        if !directory.join(&name).try_exists()? {
            return Ok(name);
        }
    }
    Err(BackupError::Busy)
}

fn timestamp(at: i64) -> String {
    let day = date::day_at(at);
    let (year, month, day_of_month) = date::civil(day);
    let seconds = (at - date::day_start(day)) / 1000;
    format!(
        "{year:04}{month:02}{day_of_month:02}-{:02}{:02}{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn entry(name: String, manifest: &Manifest, size: u64) -> BackupEntry {
    BackupEntry {
        name,
        kind: manifest.kind.clone(),
        created_at: manifest.created_at,
        size,
        host_version: manifest.host_version.clone(),
        schema_version: manifest.schema_version,
        key_included: manifest.key_mode == "file",
        target: "local".into(),
        encrypted: None,
    }
}

#[cfg(test)]
fn entries(directory: &Path) -> Result<Vec<BackupEntry>> {
    let mut items = Vec::new();
    for file in fs::read_dir(directory)? {
        let file = file?;
        let Some(name) = file.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if validate_name(&name).is_err() || !file.file_type()?.is_file() {
            continue;
        }
        match archive::inspect(&file.path()) {
            Ok(manifest) => items.push(entry(name, &manifest, file.metadata()?.len())),
            Err(error) => tracing::warn!(%error, backup = name, "忽略无效本机备份"),
        }
    }
    items.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.name.cmp(&left.name))
    });
    Ok(items)
}

#[cfg(test)]
fn retain(directory: &Path, kind: &str, keep: usize) -> Result<()> {
    for entry in entries(directory)?
        .into_iter()
        .filter(|entry| entry.kind == kind)
        .skip(keep)
    {
        fs::remove_file(directory.join(entry.name))?;
    }
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn cleanup(root: &Path, now: i64) -> Result<()> {
    let plans = root.join("restore/plans");
    for entry in fs::read_dir(plans)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if read_json::<PlanMetadata>(&entry.path().join("metadata.json"))
            .is_ok_and(|metadata| metadata.expires_at <= now)
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    let uploads = root.join("restore/uploads");
    for entry in fs::read_dir(&uploads)? {
        let entry = entry?;
        if !entry.file_type()?.is_file()
            || entry.path().extension().is_none_or(|value| value != "json")
        {
            continue;
        }
        if read_json::<UploadMetadata>(&entry.path())
            .is_ok_and(|metadata| metadata.expires_at <= now)
        {
            fs::remove_file(entry.path().with_extension(""))?;
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return Err(BackupError::Invalid("备份内部路径必须为真实目录".into()));
        }
        Ok(_) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new().mode(0o700).create(path)?
        }
        Err(error) => return Err(error.into()),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn private_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                BackupError::NotFound
            } else {
                error.into()
            }
        })?;
    if !file.metadata()?.is_file() {
        return Err(BackupError::Invalid("备份必须为普通文件".into()));
    }
    Ok(file)
}

fn create_private(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| BackupError::Invalid("内部文件路径无效".into()))?,
    )?;
    serde_json::to_writer(&mut temporary, value).map_err(anyhow::Error::from)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    File::open(path.parent().expect("内部文件有父目录"))?.sync_all()?;
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = private_file(path)?;
    serde_json::from_reader(file.take(1024 * 1024)).map_err(|error| {
        tracing::warn!(error = %error, path = %path.display(), "读取备份内部元数据失败");
        BackupError::Invalid("备份内部元数据无效".into())
    })
}

fn read_json_optional<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match read_json(path) {
        Ok(value) => Ok(Some(value)),
        Err(BackupError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

fn assert_no_sidecars(directory: &Path) -> Result<()> {
    for name in ["lxsc.db-wal", "lxsc.db-shm", "lxsc.db-journal"] {
        match fs::symlink_metadata(directory.join(name)) {
            Ok(_) => {
                return Err(BackupError::Invalid(
                    "备份快照包含意外的 SQLite 副文件，无法安全恢复".into(),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppState;

    #[tokio::test]
    async fn 到期令牌与临时文件清理并保留手动备份() -> anyhow::Result<()> {
        let directory = tempfile::tempdir_in("/tmp")?;
        let state = AppState::for_test(directory.path()).await;
        let service = &state.backups;
        let backup = service.create().await?;
        let export = service.export(1, backup.name.clone(), None).await?;
        let token = export.url.rsplit('/').next().unwrap();
        service
            .0
            .downloads
            .lock()
            .unwrap()
            .get_mut(token)
            .unwrap()
            .expires_at = now_ms() - 1;
        assert!(matches!(
            service.download(1, token).await,
            Err(BackupError::NotFound)
        ));
        let bytes = fs::read(directory.path().join("backups").join(&backup.name))?;
        let upload = service.upload(1, Body::from(bytes)).await?;
        let metadata = directory
            .path()
            .join("restore/uploads")
            .join(format!("{}.json", upload.upload_id));
        write_json(
            &metadata,
            &UploadMetadata {
                user_id: 1,
                expires_at: now_ms() - 1,
            },
        )?;
        let plan = service
            .prepare(
                1,
                PrepareRequest {
                    target: None,
                    backup: Some(backup.name.clone()),
                    upload_id: None,
                    passphrase: None,
                },
            )
            .await?;
        let plan_dir = directory.path().join("restore/plans").join(plan.token);
        let mut metadata: PlanMetadata = read_json(&plan_dir.join("metadata.json"))?;
        metadata.expires_at = now_ms() - 1;
        write_json(&plan_dir.join("metadata.json"), &metadata)?;
        cleanup(directory.path(), now_ms())?;
        assert!(!plan_dir.exists());
        assert!(
            !directory
                .path()
                .join("restore/uploads")
                .join(upload.upload_id)
                .exists()
        );
        assert!(directory.path().join("backups").join(backup.name).exists());
        service.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn 操作互斥且下载者不读正文时关闭有界并中断传输() -> anyhow::Result<()> {
        tokio::time::timeout(Duration::from_secs(90), async {
            for passphrase in [None, Some("下载阻塞测试口令".to_owned())] {
                let directory = tempfile::tempdir_in("/tmp")?;
                let state = AppState::for_test(directory.path()).await;
                let service = &state.backups;
                let guard = service.lock()?;
                assert!(matches!(service.create().await, Err(BackupError::Busy)));
                drop(guard);
                let backup = service.create().await?;
                let export = service.export(1, backup.name, passphrase).await?;
                let token = export.url.rsplit('/').next().unwrap();
                let (_name, body) = service.download(1, token).await?;
                tokio::time::timeout(Duration::from_secs(5), service.shutdown())
                    .await
                    .map_err(|_| anyhow::anyhow!("未读下载阻止备份服务关闭"))?;
                drop(body);
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("未读下载关闭场景超过整体测试期限"))??;
        Ok(())
    }

    #[tokio::test]
    async fn 恢复确认不生成恢复前本地快照() -> anyhow::Result<()> {
        let directory = tempfile::tempdir_in("/tmp")?;
        let state = AppState::for_test(directory.path()).await;
        let service = &state.backups;
        let view = service.view().await?;
        assert!(view.items.iter().all(|entry| entry.kind != "pre_restore"));
        assert!(!directory.path().join("backups").exists());
        service.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn 错口令与无效解包不会发布或遗留半成品计划() -> anyhow::Result<()> {
        let directory = tempfile::tempdir_in("/tmp")?;
        let state = AppState::for_test(directory.path()).await;
        let service = &state.backups;
        let backup = service.create().await?;
        let export = service
            .export(1, backup.name, Some("错误口令回归测试".to_owned()))
            .await?;
        let token = export.url.rsplit('/').next().unwrap();
        let (_, body) = service.download(1, token).await?;
        let bytes = axum::body::to_bytes(body, 16 * 1024 * 1024).await?;
        let upload = service.upload(1, Body::from(bytes)).await?;
        assert!(matches!(
            service
                .prepare(
                    1,
                    PrepareRequest {
                        target: None,
                        backup: None,
                        upload_id: Some(upload.upload_id),
                        passphrase: Some("错误的测试口令值".into())
                    }
                )
                .await,
            Err(BackupError::BadPassphrase)
        ));
        let upload = service
            .upload(1, Body::from(vec![0x1f, 0x8b, 0, 0]))
            .await?;
        assert!(matches!(
            service
                .prepare(
                    1,
                    PrepareRequest {
                        target: None,
                        backup: None,
                        upload_id: Some(upload.upload_id),
                        passphrase: None
                    }
                )
                .await,
            Err(BackupError::Invalid(_))
        ));
        assert_eq!(
            fs::read_dir(directory.path().join("restore/plans"))?.count(),
            0
        );
        assert!(
            !fs::read_dir(directory.path().join("restore"))?.any(|entry| entry
                .is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("prepare-")))
        );
        service.shutdown().await;
        Ok(())
    }
}
