//! 同文件系统的目录交换与失败回滚；变更任务不因 HTTP 连接取消而中断。

use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use lxsc_proto::{Manifest, PluginKind, Settings};
use tempfile::TempDir;
use tokio::{fs as async_fs, sync::OwnedSemaphorePermit};

use super::{Origin, PluginStore, StoreError, StoreResult, archive::Package, same_record};
use crate::db::{PluginRecord, now_ms};

struct Swap {
    id: String,
    previous: Option<PluginRecord>,
    previous_fault: Option<String>,
    old_moved: bool,
    new_moved: bool,
}

pub(super) fn prepare_directories(data_dir: &Path) -> StoreResult<(PathBuf, PathBuf, PathBuf)> {
    let root = data_dir.canonicalize()?.join("plugins");
    directory(&root, 0o755)?;
    for kind in [
        PluginKind::Source,
        PluginKind::Platform,
        PluginKind::Service,
    ] {
        directory(&root.join(kind.directory()), 0o755)?;
    }
    let staging = root.join(".staging");
    let backup = root.join(".backup");
    directory(&staging, 0o700)?;
    directory(&backup, 0o700)?;
    // 宿主数据目录排他锁已取得；重启后内存令牌无效，旧暂存不应继续占空间。
    for item in fs::read_dir(&staging)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            fs::remove_dir_all(item.path())?;
        } else {
            fs::remove_file(item.path())?;
        }
    }
    Ok((root, staging, backup))
}

fn directory(path: &Path, mode: u32) -> StoreResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => (),
        Ok(_) => {
            return Err(StoreError::Invalid(
                "插件管理目录必须为普通目录，不能经过符号链接".into(),
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => fs::create_dir(path)?,
        Err(error) => return Err(error.into()),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

impl PluginStore {
    pub(super) async fn current(
        &self,
        manifest: &Manifest,
        upgrade: bool,
    ) -> StoreResult<Option<PluginRecord>> {
        let current = self.0.db.plugin(&manifest.id).await?;
        if current
            .as_ref()
            .is_some_and(|record| record.kind != manifest.kind)
        {
            return Err(StoreError::Conflict(
                "同名插件已以不同 kind 安装，不能跨类型覆盖".into(),
            ));
        }
        for kind in [
            PluginKind::Source,
            PluginKind::Platform,
            PluginKind::Service,
        ] {
            let path = self.0.root.join(kind.directory()).join(&manifest.id);
            match async_fs::symlink_metadata(path).await {
                Ok(metadata) => {
                    if !metadata.is_dir() || kind != manifest.kind || current.is_none() {
                        return Err(StoreError::Conflict(
                            "磁盘存在同名、跨类型或未登记插件目录，不能覆盖".into(),
                        ));
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        if current.is_some() && !upgrade {
            return Err(StoreError::Conflict(
                "该插件已安装，请明确使用 upgrade 升级".into(),
            ));
        }
        if current.is_none() && upgrade {
            return Err(StoreError::NotFound("升级目标尚未安装，请使用普通安装"));
        }
        Ok(current)
    }

    pub(super) fn installed_record(
        &self,
        manifest: &Manifest,
        origin: &Origin,
        previous: Option<&PluginRecord>,
    ) -> PluginRecord {
        let now = now_ms();
        let mut record = previous.cloned().unwrap_or_else(|| PluginRecord {
            id: manifest.id.clone(),
            kind: manifest.kind,
            version: manifest.version.clone(),
            enabled: true,
            origin: origin.kind.into(),
            origin_url: origin.url.clone(),
            segment: manifest
                .service
                .as_ref()
                .map(|service| service.segment.clone()),
            root_mount: manifest.service.is_some(),
            settings: Settings::new(),
            installed_at: now,
            updated_at: now,
        });
        record.version = manifest.version.clone();
        record.origin = origin.kind.into();
        record.origin_url = origin.url.clone();
        // 同毫秒内的同版本重装也必须改变修订，不能让旧预检误认状态未变。
        record.updated_at = previous.map_or(now, |old| now.max(old.updated_at.saturating_add(1)));
        record
    }

    pub(super) async fn commit(
        &self,
        package: Package,
        origin: Origin,
        upgrade: bool,
        expected: Option<Option<PluginRecord>>,
        permit: OwnedSemaphorePermit,
    ) -> StoreResult<PluginRecord> {
        self.ensure_open()?;
        let store = self.clone();
        self.0
            .tasks
            .spawn(async move {
                let _permit = permit;
                store
                    .install_inner(package, origin, upgrade, expected)
                    .await
            })
            .await
            .map_err(|error| StoreError::Internal(error.into()))?
    }

    async fn install_inner(
        &self,
        package: Package,
        origin: Origin,
        upgrade: bool,
        expected: Option<Option<PluginRecord>>,
    ) -> StoreResult<PluginRecord> {
        let id = &package.manifest.id;
        let _guard = self.lock_plugin(id).await?;
        self.ensure_open()?;
        if let Some(expected) = expected {
            let actual = self.0.db.plugin(id).await?;
            if !same_record(expected.as_ref(), actual.as_ref()) {
                let message = if origin.kind == "index" {
                    "插件管理状态已变化，请刷新后重试"
                } else {
                    "预检后插件管理状态已变化，请重新预检并确认"
                };
                return Err(StoreError::Conflict(message.into()));
            }
        }
        let previous = self.current(&package.manifest, upgrade).await?;
        let record = self.installed_record(&package.manifest, &origin, previous.as_ref());
        self.0
            .supervisor
            .check_install(&record, &package.manifest)
            .map_err(|_| StoreError::Conflict("插件挂载、平台或保留设置与新清单冲突".into()))?;
        let target = self.installed_directory(&record);
        let backup = tempfile::Builder::new()
            .prefix("transaction-")
            .tempdir_in(&self.0.backup_dir)?;
        let previous_fault = self.0.db.plugin_fault(id).await?;
        if self.0.supervisor.status(id).is_some() {
            self.0.supervisor.suspend(id).await?;
        }
        let mut swap = Swap {
            id: id.clone(),
            previous,
            previous_fault,
            old_moved: false,
            new_moved: false,
        };
        let mut phase = "目录备份";
        let result = async {
            match async_fs::symlink_metadata(&target).await {
                Ok(_) => {
                    async_fs::rename(&target, backup.path().join("old")).await?;
                    swap.old_moved = true;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(StoreError::from(error)),
            }
            phase = "目录换入";
            async_fs::rename(package.directory.path(), &target).await?;
            swap.new_moved = true;
            phase = "数据库更新";
            self.0.db.upsert_plugin(&record).await?;
            self.0.db.set_plugin_fault(id, None).await?;
            phase = "首次启动";
            self.0
                .supervisor
                .install_or_replace(&target, record.clone())
                .await?;
            Ok::<_, StoreError>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(plugin = id, phase, %error, "插件热安装失败，开始回滚");
            if let Err(rollback) = self.restore(&target, backup.path(), &swap).await {
                self.failed_recovery(&swap.id, backup, rollback).await;
                return Err(StoreError::Recovery);
            }
            return Err(StoreError::RolledBack(if swap.previous.is_none() {
                "插件安装失败，已清理新包与登记"
            } else if phase == "首次启动" {
                "新插件启动或握手失败，已回滚到旧版本"
            } else {
                "插件目录或数据库替换失败，已回滚到旧版本"
            }));
        }
        // 只有新版本已就绪/保持停用后才删除旧包。私有存储在升级时始终不动。
        close_backup(backup).await;
        Ok(record)
    }

    async fn restore(&self, target: &Path, backup: &Path, swap: &Swap) -> StoreResult<()> {
        if self.0.supervisor.status(&swap.id).is_some() {
            // 回滚尚未落定，停止候选进程但不能通知音源删除旧实例。
            self.0.supervisor.suspend(&swap.id).await?;
        }
        if swap.new_moved {
            async_fs::rename(target, backup.join("failed")).await?;
        }
        if swap.old_moved {
            async_fs::rename(backup.join("old"), target).await?;
        }
        if let Some(record) = &swap.previous {
            self.0.db.upsert_plugin(record).await?;
            self.0
                .db
                .set_plugin_fault(&swap.id, swap.previous_fault.as_deref())
                .await?;
            self.0
                .supervisor
                .install_or_replace(target, record.clone())
                .await?;
        } else {
            self.0.db.remove_plugin(&swap.id, false).await?;
            if self.0.supervisor.status(&swap.id).is_some() {
                self.0.supervisor.remove(&swap.id).await?;
            }
        }
        Ok(())
    }

    async fn failed_recovery(&self, id: &str, backup: TempDir, error: StoreError) {
        let path = backup.keep();
        tracing::error!(plugin = id, backup = %path.display(), %error, "自动回滚未完成，保留插件备份");
        if self.0.supervisor.status(id).is_some() {
            let _ = self.0.supervisor.suspend(id).await;
        }
        let _ = self
            .0
            .db
            .set_plugin_fault(
                id,
                Some("插件替换失败且自动回滚未完成，请检查宿主日志中的备份目录"),
            )
            .await;
    }

    pub(crate) async fn uninstall(&self, id: &str, clear_storage: bool) -> StoreResult<()> {
        self.ensure_open()?;
        let id = id.to_owned();
        let store = self.clone();
        self.0
            .tasks
            .spawn(async move { store.uninstall_inner(&id, clear_storage).await })
            .await
            .map_err(|error| StoreError::Internal(error.into()))?
    }

    async fn uninstall_inner(&self, id: &str, clear_storage: bool) -> StoreResult<()> {
        let _guard = self.lock_plugin(id).await?;
        self.ensure_open()?;
        let record = self
            .0
            .db
            .plugin(id)
            .await?
            .ok_or(StoreError::NotFound("插件未安装"))?;
        let target = self.installed_directory(&record);
        let backup = tempfile::Builder::new()
            .prefix("uninstall-")
            .tempdir_in(&self.0.backup_dir)?;
        let previous_fault = self.0.db.plugin_fault(id).await?;
        let mut swap = Swap {
            id: id.into(),
            previous: Some(record),
            previous_fault,
            old_moved: false,
            new_moved: false,
        };
        if self.0.supervisor.status(id).is_some() {
            self.0.supervisor.suspend(id).await?;
        }
        let result = async {
            match async_fs::symlink_metadata(&target).await {
                Ok(_) => {
                    async_fs::rename(&target, backup.path().join("old")).await?;
                    swap.old_moved = true;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(StoreError::from(error)),
            }
            self.0.db.remove_plugin(id, clear_storage).await?;
            Ok::<_, StoreError>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(plugin = id, %error, "插件卸载失败，恢复原安装");
            if let Err(rollback) = self.restore(&target, backup.path(), &swap).await {
                self.failed_recovery(id, backup, rollback).await;
                return Err(StoreError::Recovery);
            }
            return Err(StoreError::RolledBack(
                "插件卸载失败，已恢复原安装与管理状态",
            ));
        }
        // 只有删库成功后才广播 Removed；损坏清单无槽位时仍允许卸载。
        if self.0.supervisor.status(id).is_some() {
            self.0.supervisor.remove(id).await?;
        }
        close_backup(backup).await;
        Ok(())
    }
}

async fn close_backup(backup: TempDir) {
    // 清理失败不能把已完成的安装/卸载谎报为失败；残留只在 .backup 内。
    match tokio::task::spawn_blocking(move || backup.close()).await {
        Ok(Ok(())) => (),
        Ok(Err(error)) => tracing::warn!(%error, "插件旧目录清理失败"),
        Err(error) => tracing::warn!(%error, "插件旧目录清理任务异常退出"),
    }
}
