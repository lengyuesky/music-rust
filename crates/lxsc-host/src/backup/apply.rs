//! 在加载密钥和打开 SQLite 前应用恢复计划，并以落盘日志保护原数据。

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::db::now_ms;

const DATABASE_FILES: &[&str] = &["lxsc.db", "lxsc.db-wal", "lxsc.db-shm"];
const CACHE_FILES: &[&str] = &[
    "cache.db",
    "cache.db-wal",
    "cache.db-shm",
    "cache.db-journal",
];
const JOURNAL: &str = "journal.json";
const MAX_JSON_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RestoreMetadata {
    source: String,
    backup_created_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestHeader {
    format: u32,
    key_mode: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Phase {
    Applying,
    Installing,
    Installed,
    RollingBack,
    RolledBack,
    Committed,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    version: u32,
    phase: Phase,
    metadata: RestoreMetadata,
    install_key: bool,
    originals: Vec<String>,
    // 必须先同步所有原文件的移动，再持久化此字段，之后才能安装备份。
    backed_up: bool,
    error: Option<String>,
}

/// 同步文件事务；宿主必须在持有数据目录锁时，于阻塞线程调用这些方法。
///
/// 不在 Drop 中操作文件：异步任务取消或进程异常退出后，由下次启动读取日志恢复。
/// 回滚复制原文件而不消耗 previous，避免回滚中断后误删已经恢复的数据。
pub(crate) struct AppliedRestore {
    data_dir: PathBuf,
    restore_dir: PathBuf,
    journal: Journal,
}

impl AppliedRestore {
    pub(crate) fn begin(data_dir: &Path) -> Result<Option<Self>> {
        let restore_dir = data_dir.join("restore");
        if !directory_exists(&restore_dir)? {
            return Ok(None);
        }
        private_directory(&restore_dir)?;
        let previous = restore_dir.join("previous");
        let previous_exists = directory_exists(&previous).map_err(|error| {
            tracing::warn!(error = %error, path = %previous.display(), "检查恢复前数据目录失败");
            manual_recovery_error(
                data_dir,
                &previous,
                &restore_dir.join("pending"),
                "无法安全检查 previous 目录",
            )
        })?;
        if previous_exists {
            private_directory(&previous)?;
            let journal_path = previous.join(JOURNAL);
            let journal_exists = match fs::symlink_metadata(&journal_path) {
                Ok(metadata) if metadata.is_file() => true,
                Ok(_) => {
                    return Err(manual_recovery_error(
                        data_dir,
                        &previous,
                        &restore_dir.join("pending"),
                        "journal.json 不是普通文件或是符号链接",
                    ));
                }
                Err(error) if error.kind() == ErrorKind::NotFound => false,
                Err(error) => {
                    tracing::warn!(error = %error, path = %journal_path.display(), "检查恢复事务日志失败");
                    return Err(manual_recovery_error(
                        data_dir,
                        &previous,
                        &restore_dir.join("pending"),
                        "无法检查 journal.json",
                    ));
                }
            };
            if journal_exists {
                let journal: Journal = read_json(&journal_path).map_err(|error| {
                    tracing::warn!(error = %error, path = %journal_path.display(), "读取恢复事务日志失败");
                    manual_recovery_error(
                        data_dir,
                        &previous,
                        &restore_dir.join("pending"),
                        "journal.json 缺失或损坏",
                    )
                })?;
                validate_journal(&journal).map_err(|error| {
                    tracing::warn!(error = %error, path = %journal_path.display(), "恢复事务日志状态无效");
                    manual_recovery_error(
                        data_dir,
                        &previous,
                        &restore_dir.join("pending"),
                        "journal.json 状态无效",
                    )
                })?;
                let mut interrupted = Self {
                    data_dir: data_dir.to_owned(),
                    restore_dir,
                    journal,
                };
                match interrupted.journal.phase {
                    Phase::Committed => interrupted.finish_committed()?,
                    Phase::RolledBack => interrupted.finish_rollback()?,
                    _ => {
                        let error = interrupted
                            .journal
                            .error
                            .clone()
                            .unwrap_or_else(|| "上次恢复在提交前中断，已恢复原数据".to_owned());
                        interrupted.rollback(&error)?;
                    }
                }
                return Ok(None);
            }
            // 首次日志落盘前可能断电，但只有空目录或未发布的日志暂存文件可清理。
            // previous 中出现任何原数据时都必须拒绝猜测，日志暂存文件也只能是普通文件。
            for entry in fs::read_dir(&previous)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let safe_temporary = name.starts_with("journal-") && name.ends_with(".tmp");
                let managed_original = managed_files(true).any(|allowed| name == allowed);
                if managed_original || !safe_temporary || regular_file(&entry.path())?.is_none() {
                    return Err(manual_recovery_error(
                        data_dir,
                        &previous,
                        &restore_dir.join("pending"),
                        "journal.json 缺失，但 previous 中含有数据或无法识别的文件",
                    ));
                }
            }
            remove_tree(&previous)?;
            sync_directory(&restore_dir)?;
        }

        let pending = restore_dir.join("pending");
        if fs::symlink_metadata(&pending).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
            return Ok(None);
        }
        let plan = validate_pending(&pending);
        let (metadata, install_key) = match plan {
            Ok(plan) => plan,
            Err(error) => {
                let failure_metadata = if directory_exists(&pending).unwrap_or(false) {
                    read_json::<RestoreMetadata>(&pending.join("metadata.json")).ok()
                } else {
                    None
                };
                tracing::warn!(error = %error, "恢复计划无效，继续使用原数据");
                record_result(
                    &restore_dir,
                    failure_metadata.as_ref(),
                    Some("恢复计划无效，已保留原数据"),
                )?;
                remove_tree(&pending)?;
                sync_directory(&restore_dir)?;
                return Ok(None);
            }
        };
        let mut originals = Vec::new();
        for name in managed_files(install_key) {
            if regular_file(&data_dir.join(name))?.is_some() {
                originals.push(name.to_owned());
            }
        }
        private_directory(&previous)?;
        let mut applied = Self {
            data_dir: data_dir.to_owned(),
            restore_dir,
            journal: Journal {
                version: 1,
                phase: Phase::Applying,
                metadata,
                install_key,
                originals,
                backed_up: false,
                error: None,
            },
        };
        // 只有日志完整落盘后，才允许移动第一个原文件。
        if let Err(error) = applied.save().and_then(|()| applied.install()) {
            tracing::warn!(error = %error, "应用恢复计划失败，将还原原数据");
            applied.rollback("恢复计划应用失败，已还原原数据")?;
            return Ok(None);
        }
        Ok(Some(applied))
    }

    pub(crate) fn commit(&mut self) -> Result<()> {
        ensure!(
            self.journal.phase == Phase::Installed,
            "恢复事务尚未完成安装"
        );
        record_result(&self.restore_dir, Some(&self.journal.metadata), None)?;
        self.journal.phase = Phase::Committed;
        if let Err(error) = self.save() {
            self.journal.phase = Phase::Installed;
            return Err(error);
        }
        // 提交日志已持久化，清理失败不能再把成功恢复误报为可回滚状态。
        if let Err(error) = self.finish_committed() {
            tracing::warn!(error = %error, "恢复已经提交，残留文件将在下次启动清理");
        }
        Ok(())
    }

    pub(crate) fn rollback(&mut self, error: &str) -> Result<()> {
        ensure!(
            self.journal.phase != Phase::Committed,
            "已提交的恢复不能回滚"
        );
        if self.journal.phase == Phase::RolledBack {
            return self.finish_rollback();
        }
        self.journal.error = Some(error.to_owned());
        self.journal.phase = Phase::RollingBack;
        self.save()?;
        let previous = self.restore_dir.join("previous");
        // 在删除或覆盖任何目标前，先检查所有仍需保留的原文件。
        for name in &self.journal.originals {
            if regular_file(&previous.join(name))?.is_none() {
                ensure!(!self.journal.backed_up, "回滚原文件 {name} 丢失，保留现场");
                regular_file(&self.data_dir.join(name))?
                    .with_context(|| format!("回滚原文件 {name} 在两处均不存在"))?;
            }
        }
        for name in managed_files(self.journal.install_key) {
            let saved = previous.join(name);
            let target = self.data_dir.join(name);
            if regular_file(&saved)?.is_some() {
                copy_original(&saved, &target)?;
            } else if self.journal.backed_up
                && !self
                    .journal
                    .originals
                    .iter()
                    .any(|original| original == name)
            {
                remove_regular(&target)?;
            }
        }
        sync_directory(&self.data_dir)?;
        self.journal.phase = Phase::RolledBack;
        self.save()?;
        self.finish_rollback()
    }

    fn install(&mut self) -> Result<()> {
        let previous = self.restore_dir.join("previous");
        for name in &self.journal.originals {
            rename_private(&self.data_dir.join(name), &previous.join(name))?;
        }
        self.journal.backed_up = true;
        self.journal.phase = Phase::Installing;
        self.save()?;
        let pending = self.restore_dir.join("pending");
        rename_private(&pending.join("lxsc.db"), &self.data_dir.join("lxsc.db"))?;
        if self.journal.install_key {
            rename_private(
                &pending.join("secret.key"),
                &self.data_dir.join("secret.key"),
            )?;
        }
        sync_directory(&self.data_dir)?;
        // 只有 Db::open（含迁移）成功后宿主才会提交；若此状态后、COMMITTED 前断电，
        // 下次启动会保守地回滚到 previous，而不是猜测本次恢复是否可用。
        self.journal.phase = Phase::Installed;
        self.save()
    }

    fn save(&self) -> Result<()> {
        atomic_json(
            &self.restore_dir.join("previous").join(JOURNAL),
            &self.journal,
        )
    }

    fn finish_committed(&self) -> Result<()> {
        record_result(&self.restore_dir, Some(&self.journal.metadata), None)?;
        self.cleanup()
    }

    fn finish_rollback(&self) -> Result<()> {
        record_result(
            &self.restore_dir,
            Some(&self.journal.metadata),
            Some("恢复失败，已还原原数据"),
        )?;
        self.cleanup()
    }

    fn cleanup(&self) -> Result<()> {
        remove_tree(&self.restore_dir.join("pending"))?;
        sync_directory(&self.restore_dir)?;
        let previous = self.restore_dir.join("previous");
        // 日志最后删除；若清理期间断电，下次启动仍能辨认已完成的事务。
        for entry in fs::read_dir(&previous)? {
            let entry = entry?;
            if entry.file_name() != JOURNAL {
                remove_tree(&entry.path())?;
            }
        }
        sync_directory(&previous)?;
        fs::remove_file(previous.join(JOURNAL))?;
        sync_directory(&previous)?;
        fs::remove_dir(&previous)?;
        sync_directory(&self.restore_dir)
    }
}

fn managed_files(install_key: bool) -> impl Iterator<Item = &'static str> {
    DATABASE_FILES
        .iter()
        .chain(CACHE_FILES.iter())
        .copied()
        .chain(install_key.then_some("secret.key"))
}

fn manual_recovery_error(
    data_dir: &Path,
    previous: &Path,
    pending: &Path,
    reason: &str,
) -> anyhow::Error {
    anyhow::anyhow!(
        "恢复事务日志缺失或损坏，宿主无法判断应使用哪套数据：{reason}。\n\
         相关路径：原数据回滚目录 {previous}；待恢复备份目录 {pending}；数据目录根目录 {data_dir}。\n\
         {previous} 保存恢复前的原数据库、数据库 WAL/SHM、缓存数据库及可能存在的 secret.key；{pending} 保存待应用的备份计划，可能尚未完整安装。这两套数据内容不同，请不要直接删除任何一套。\n\
         操作前先停止宿主，并将整个数据目录 {data_dir}（包括根目录与 restore/）复制到其他位置作为整体备份。\n\
         若要保留原数据：从 {previous} 将其中存在的 lxsc.db、lxsc.db-wal、lxsc.db-shm、cache.db、cache.db-wal、cache.db-shm、cache.db-journal 以及（如存在）secret.key 移回数据目录根目录 {data_dir}；覆盖前先确认整体备份可用。核对原数据文件已移回后，删除 {previous}，然后启动宿主；不再需要恢复计划时再删除 {pending}。\n\
         若要采用恢复数据：先备份当前根目录文件，再将 {pending}/lxsc.db 复制到 {data_dir}/lxsc.db；仅当计划使用文件密钥且 {pending}/secret.key 存在时，才将该密钥复制到 {data_dir}/secret.key，外部密钥模式应保留原 secret.key。确认已选定并复制恢复数据后，删除 {previous} 与 {pending}，再启动宿主。\n\
         若任一目录或文件是符号链接、不是普通文件或内容不完整，请先人工核查，不要跟随链接或清理现场。",
        reason = reason,
        previous = previous.display(),
        pending = pending.display(),
        data_dir = data_dir.display()
    )
}

fn validate_journal(journal: &Journal) -> Result<()> {
    ensure!(journal.version == 1, "恢复日志版本不受支持");
    ensure!(
        journal
            .originals
            .iter()
            .all(|name| managed_files(journal.install_key).any(|allowed| name == allowed)),
        "恢复日志含有非法原文件路径"
    );
    for (index, name) in journal.originals.iter().enumerate() {
        ensure!(
            !journal.originals[..index].contains(name),
            "恢复日志包含重复文件"
        );
    }
    ensure!(
        journal.backed_up
            || matches!(
                journal.phase,
                Phase::Applying | Phase::RollingBack | Phase::RolledBack
            ),
        "恢复日志状态不一致"
    );
    Ok(())
}

fn validate_pending(pending: &Path) -> Result<(RestoreMetadata, bool)> {
    ensure!(directory_exists(pending)?, "待恢复目录不存在");
    private_directory(pending)?;
    for entry in fs::read_dir(pending)? {
        let entry = entry?;
        let name = entry.file_name();
        ensure!(
            [
                "READY",
                "manifest.json",
                "metadata.json",
                "lxsc.db",
                "secret.key"
            ]
            .iter()
            .any(|allowed| name == *allowed),
            "待恢复目录含有意外文件"
        );
        regular_file(&entry.path())?.context("待恢复文件丢失")?;
        open_regular(&entry.path())?.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    for name in ["READY", "manifest.json", "metadata.json", "lxsc.db"] {
        regular_file(&pending.join(name))?.with_context(|| format!("待恢复文件 {name} 缺失"))?;
    }
    let metadata: RestoreMetadata = read_json(&pending.join("metadata.json"))?;
    ensure!(
        !metadata.source.is_empty() && metadata.source.len() <= 4096,
        "恢复来源无效"
    );
    let manifest: ManifestHeader = read_json(&pending.join("manifest.json"))?;
    ensure!(manifest.format == 1, "备份格式不受支持");
    let install_key = match manifest.key_mode.as_str() {
        "file" => true,
        "external" => false,
        _ => bail!("备份密钥模式无效"),
    };
    ensure!(
        regular_file(&pending.join("secret.key"))?.is_some() == install_key,
        "备份密钥文件与密钥模式不一致"
    );
    Ok((metadata, install_key))
}

fn record_result(
    restore_dir: &Path,
    metadata: Option<&RestoreMetadata>,
    error: Option<&str>,
) -> Result<()> {
    atomic_json(
        &restore_dir.join("last.json"),
        &serde_json::json!({
            "at": now_ms(),
            "source": metadata.map(|metadata| metadata.source.as_str()).unwrap_or("未知备份"),
            "backupCreatedAt": metadata.map(|metadata| metadata.backup_created_at),
            "ok": error.is_none(),
            "error": error,
        }),
    )
}

fn directory_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "{} 必须是目录，不能是符号链接",
                path.display()
            );
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("检查目录 {}", path.display())),
    }
}

fn private_directory(path: &Path) -> Result<()> {
    if !directory_exists(path)? {
        DirBuilder::new().mode(0o700).create(path)?;
        sync_directory(path.parent().context("目录缺少父路径")?)?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn regular_file(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "{} 必须是普通文件，不能是符号链接",
                path.display()
            );
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("检查文件 {}", path.display())),
    }
}

fn open_regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "{} 必须是普通文件",
        path.display()
    );
    Ok(file)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = open_regular(path)?;
    ensure!(file.metadata()?.len() <= MAX_JSON_BYTES, "恢复元数据过大");
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_JSON_BYTES, "恢复元数据过大");
    serde_json::from_slice(&bytes).with_context(|| format!("解析恢复元数据 {}", path.display()))
}

fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    regular_file(path)?;
    let parent = path.parent().context("恢复文件缺少父目录")?;
    let mut temporary = tempfile::Builder::new()
        .prefix("journal-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer(&mut temporary, value)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    sync_directory(parent)
}

fn rename_private(source: &Path, target: &Path) -> Result<()> {
    ensure!(
        regular_file(target)?.is_none(),
        "恢复目标 {} 已存在",
        target.display()
    );
    let file = open_regular(source)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.sync_all()?;
    fs::rename(source, target)?;
    sync_directory(target.parent().context("恢复目标缺少父目录")?)?;
    sync_directory(source.parent().context("恢复来源缺少父目录")?)
}

fn copy_original(source: &Path, target: &Path) -> Result<()> {
    regular_file(target)?;
    let mut original = open_regular(source)?;
    let parent = target.parent().context("回滚目标缺少父目录")?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".restore-")
        .tempfile_in(parent)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    io::copy(&mut original, &mut temporary)?;
    temporary.as_file().sync_all()?;
    temporary.persist(target).map_err(|error| error.error)?;
    sync_directory(parent)
}

fn remove_regular(path: &Path) -> Result<()> {
    if regular_file(path)?.is_some() {
        fs::remove_file(path)?;
    }
    Ok(())
}

// 只删除目录项本身；非法 pending 的符号链接绝不跟随到目录外。
fn remove_tree(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?
        .sync_all()
        .with_context(|| format!("同步恢复目录 {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn 原数据(root: &Path) -> Result<()> {
        for name in managed_files(true) {
            fs::write(root.join(name), format!("原文件-{name}"))?;
        }
        Ok(())
    }

    fn 待恢复计划(root: &Path, file_key: bool) -> Result<()> {
        let restore = root.join("restore");
        private_directory(&restore)?;
        let pending = restore.join("pending");
        private_directory(&pending)?;
        atomic_json(
            &pending.join("manifest.json"),
            &serde_json::json!({"format": 1, "keyMode": if file_key { "file" } else { "external" }}),
        )?;
        atomic_json(
            &pending.join("metadata.json"),
            &RestoreMetadata {
                source: "测试恢复包.lxscbak".into(),
                backup_created_at: 1234,
            },
        )?;
        fs::write(pending.join("lxsc.db"), "恢复的数据库")?;
        if file_key {
            fs::write(pending.join("secret.key"), "恢复的密钥")?;
        }
        fs::write(pending.join("READY"), "1")?;
        Ok(())
    }

    fn 检查原数据(root: &Path) -> Result<()> {
        for name in managed_files(true) {
            assert_eq!(
                fs::read_to_string(root.join(name))?,
                format!("原文件-{name}")
            );
        }
        Ok(())
    }

    fn 结果(root: &Path) -> Result<serde_json::Value> {
        read_json(&root.join("restore/last.json"))
    }

    fn 中断的移动(root: &Path) -> Result<AppliedRestore> {
        原数据(root)?;
        待恢复计划(root, true)?;
        private_directory(&root.join("restore/previous"))?;
        let applied = AppliedRestore {
            data_dir: root.to_owned(),
            restore_dir: root.join("restore"),
            journal: Journal {
                version: 1,
                phase: Phase::Applying,
                metadata: RestoreMetadata {
                    source: "测试恢复包.lxscbak".into(),
                    backup_created_at: 1234,
                },
                install_key: true,
                originals: managed_files(true).map(str::to_owned).collect(),
                backed_up: false,
                error: None,
            },
        };
        applied.save()?;
        Ok(applied)
    }

    #[test]
    fn 成功应用并提交后清理原文件和缓存但保留其他数据() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        for name in [
            "cache.db",
            "cache.db-wal",
            "cache.db-shm",
            "cache.db-journal",
            "保留的文件",
        ] {
            fs::write(root.path().join(name), "数据")?;
        }
        let mut applied = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        assert_eq!(
            fs::read_to_string(root.path().join("lxsc.db"))?,
            "恢复的数据库"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("secret.key"))?,
            "恢复的密钥"
        );
        for name in [
            "lxsc.db-wal",
            "lxsc.db-shm",
            "cache.db",
            "cache.db-wal",
            "cache.db-shm",
            "cache.db-journal",
        ] {
            assert!(!root.path().join(name).exists());
        }
        assert_eq!(
            fs::read_to_string(root.path().join("restore/previous/lxsc.db"))?,
            "原文件-lxsc.db"
        );
        for &name in CACHE_FILES {
            assert_eq!(
                fs::read_to_string(root.path().join("restore/previous").join(name))?,
                "数据"
            );
        }
        for name in ["lxsc.db", "secret.key", "restore/previous/journal.json"] {
            assert_eq!(
                fs::metadata(root.path().join(name))?.permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            fs::metadata(root.path().join("restore/previous"))?
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        applied.commit()?;
        assert!(!root.path().join("restore/previous").exists());
        assert!(!root.path().join("restore/pending").exists());
        assert!(root.path().join("保留的文件").exists());
        let last = 结果(root.path())?;
        assert_eq!(last["ok"], true);
        assert_eq!(last["source"], "测试恢复包.lxscbak");
        assert_eq!(last["backupCreatedAt"], 1234);
        assert!(last["error"].is_null());
        assert!(AppliedRestore::begin(root.path())?.is_none());
        Ok(())
    }

    #[test]
    fn 后续初始化失败会还原数据库边车和密钥() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        let mut applied = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        for name in managed_files(true) {
            fs::write(root.path().join(name), "失败的初始化写入")?;
        }
        applied.rollback("模拟迁移失败")?;
        检查原数据(root.path())?;
        let last = 结果(root.path())?;
        assert_eq!(last["ok"], false);
        assert_eq!(last["error"], "恢复失败，已还原原数据");
        assert!(AppliedRestore::begin(root.path())?.is_none());
        检查原数据(root.path())
    }

    #[test]
    fn 缓存库及边车文件在提交前保留并可完整回滚() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        let mut applied = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        for &name in CACHE_FILES {
            assert!(!root.path().join(name).exists());
            assert_eq!(
                fs::read_to_string(root.path().join("restore/previous").join(name))?,
                format!("原文件-{name}")
            );
        }
        applied.rollback("模拟数据库迁移失败")?;
        for &name in CACHE_FILES {
            assert_eq!(
                fs::read_to_string(root.path().join(name))?,
                format!("原文件-{name}")
            );
        }
        assert!(!root.path().join("restore/previous").exists());
        Ok(())
    }

    #[test]
    fn 移动任意数量原文件后断电均可恢复() -> Result<()> {
        for moved in 0..=managed_files(true).count() {
            let root = tempfile::tempdir()?;
            let interrupted = 中断的移动(root.path())?;
            for name in interrupted.journal.originals.iter().take(moved) {
                rename_private(
                    &root.path().join(name),
                    &root.path().join("restore/previous").join(name),
                )?;
            }
            drop(interrupted);
            assert!(AppliedRestore::begin(root.path())?.is_none());
            检查原数据(root.path())?;
            assert_eq!(结果(root.path())?["ok"], false);
            assert!(AppliedRestore::begin(root.path())?.is_none());
        }
        Ok(())
    }

    #[test]
    fn 安装任意数量恢复文件后断电均可恢复() -> Result<()> {
        for installed in 0..=2 {
            let root = tempfile::tempdir()?;
            let mut interrupted = 中断的移动(root.path())?;
            for name in &interrupted.journal.originals {
                rename_private(
                    &root.path().join(name),
                    &root.path().join("restore/previous").join(name),
                )?;
            }
            interrupted.journal.backed_up = true;
            interrupted.journal.phase = Phase::Installing;
            interrupted.save()?;
            for name in ["lxsc.db", "secret.key"].into_iter().take(installed) {
                rename_private(
                    &root.path().join("restore/pending").join(name),
                    &root.path().join(name),
                )?;
            }
            drop(interrupted);
            assert!(AppliedRestore::begin(root.path())?.is_none());
            检查原数据(root.path())?;
            assert_eq!(结果(root.path())?["ok"], false);
        }
        Ok(())
    }

    #[test]
    fn 安装完成尚未提交时下次启动恢复原数据() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        drop(AppliedRestore::begin(root.path())?);
        // 即使 pending 已丢失，也不能跳过 previous 中尚未提交的恢复事务。
        fs::remove_dir_all(root.path().join("restore/pending"))?;
        assert!(AppliedRestore::begin(root.path())?.is_none());
        检查原数据(root.path())?;
        assert_eq!(结果(root.path())?["ok"], false);
        Ok(())
    }

    #[test]
    fn 回滚途中断电可以重复复制原文件() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        let mut interrupted = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        interrupted.journal.phase = Phase::RollingBack;
        interrupted.journal.error = Some("初始化失败".into());
        interrupted.save()?;
        copy_original(
            &root.path().join("restore/previous/lxsc.db"),
            &root.path().join("lxsc.db"),
        )?;
        copy_original(
            &root.path().join("restore/previous/lxsc.db-wal"),
            &root.path().join("lxsc.db-wal"),
        )?;
        drop(interrupted);
        assert!(AppliedRestore::begin(root.path())?.is_none());
        检查原数据(root.path())?;
        assert_eq!(结果(root.path())?["error"], "恢复失败，已还原原数据");
        Ok(())
    }

    #[test]
    fn 提交完成但清理中断时不会回滚成功数据() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        let mut interrupted = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        interrupted.journal.phase = Phase::Committed;
        interrupted.save()?;
        fs::remove_file(root.path().join("restore/previous/lxsc.db"))?;
        drop(interrupted);
        assert!(AppliedRestore::begin(root.path())?.is_none());
        assert_eq!(
            fs::read_to_string(root.path().join("lxsc.db"))?,
            "恢复的数据库"
        );
        assert_eq!(结果(root.path())?["ok"], true);
        assert!(!root.path().join("restore/previous").exists());
        Ok(())
    }

    #[test]
    fn 回滚完成但清理中断时不会重复删除原文件() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        let mut interrupted = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        for name in managed_files(true) {
            copy_original(
                &root.path().join("restore/previous").join(name),
                &root.path().join(name),
            )?;
        }
        interrupted.journal.phase = Phase::RolledBack;
        interrupted.journal.error = Some("回滚已完成".into());
        interrupted.save()?;
        fs::remove_file(root.path().join("restore/previous/lxsc.db"))?;
        drop(interrupted);
        assert!(AppliedRestore::begin(root.path())?.is_none());
        检查原数据(root.path())?;
        assert_eq!(结果(root.path())?["ok"], false);
        Ok(())
    }

    #[test]
    fn 计划缺少任意必要文件只记录失败不改原数据() -> Result<()> {
        for name in [
            "READY",
            "manifest.json",
            "metadata.json",
            "lxsc.db",
            "secret.key",
        ] {
            let root = tempfile::tempdir()?;
            原数据(root.path())?;
            待恢复计划(root.path(), true)?;
            fs::remove_file(root.path().join("restore/pending").join(name))?;
            assert!(AppliedRestore::begin(root.path())?.is_none());
            检查原数据(root.path())?;
            assert_eq!(结果(root.path())?["ok"], false);
            assert!(!root.path().join("restore/pending").exists());
            assert!(!root.path().join("restore/previous").exists());
        }
        Ok(())
    }

    #[test]
    fn 原数据没有边车时回滚删除新生成的边车() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("lxsc.db"), "原库")?;
        fs::write(root.path().join("secret.key"), "原密钥")?;
        待恢复计划(root.path(), true)?;
        let mut applied = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        for name in ["lxsc.db-wal", "lxsc.db-shm"] {
            fs::write(root.path().join(name), "新边车")?;
        }
        applied.rollback("初始化失败")?;
        assert_eq!(fs::read_to_string(root.path().join("lxsc.db"))?, "原库");
        assert_eq!(
            fs::read_to_string(root.path().join("secret.key"))?,
            "原密钥"
        );
        assert!(!root.path().join("lxsc.db-wal").exists());
        assert!(!root.path().join("lxsc.db-shm").exists());
        Ok(())
    }

    #[test]
    fn 外部密钥计划不会移动本机旧密钥文件() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), false)?;
        let mut applied = AppliedRestore::begin(root.path())?.context("应应用待恢复计划")?;
        assert_eq!(
            fs::read_to_string(root.path().join("secret.key"))?,
            "原文件-secret.key"
        );
        assert!(!root.path().join("restore/previous/secret.key").exists());
        applied.commit()?;
        assert_eq!(
            fs::read_to_string(root.path().join("secret.key"))?,
            "原文件-secret.key"
        );
        Ok(())
    }

    #[test]
    fn 拒绝待恢复文件符号链接且不触碰链接目标() -> Result<()> {
        let root = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        let target = outside.path().join("机密");
        fs::write(&target, "不能修改")?;
        let candidate = root.path().join("restore/pending/lxsc.db");
        fs::remove_file(&candidate)?;
        std::os::unix::fs::symlink(&target, candidate)?;
        assert!(AppliedRestore::begin(root.path())?.is_none());
        检查原数据(root.path())?;
        assert_eq!(fs::read_to_string(target)?, "不能修改");
        assert_eq!(结果(root.path())?["ok"], false);
        Ok(())
    }

    #[test]
    fn 拒绝待恢复目录符号链接且不删除链接目标() -> Result<()> {
        let root = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        原数据(root.path())?;
        private_directory(&root.path().join("restore"))?;
        fs::write(outside.path().join("机密"), "不能修改")?;
        std::os::unix::fs::symlink(outside.path(), root.path().join("restore/pending"))?;
        assert!(AppliedRestore::begin(root.path())?.is_none());
        检查原数据(root.path())?;
        assert_eq!(fs::read_to_string(outside.path().join("机密"))?, "不能修改");
        assert_eq!(结果(root.path())?["ok"], false);
        Ok(())
    }

    fn assert_manual_recovery_instructions(error: &str, root: &Path) {
        for expected in [
            "restore/previous",
            "restore/pending",
            "整体备份",
            "保留原数据",
            "采用恢复数据",
            "移回数据目录根目录",
            "删除",
        ] {
            assert!(
                error.contains(expected),
                "人工恢复说明缺少 {expected}：{error}"
            );
        }
        let root_path = root.display().to_string();
        assert!(error.contains(root_path.as_str()));
    }

    #[test]
    fn 旧回滚目录缺失日志时保留现场并提示人工恢复() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        private_directory(&root.path().join("restore/previous"))?;
        fs::write(
            root.path().join("restore/previous/lxsc.db"),
            "必须保留的原库",
        )?;
        let error = AppliedRestore::begin(root.path())
            .err()
            .context("缺少日志的现场必须拒绝自动处理")?
            .to_string();
        assert_manual_recovery_instructions(&error, root.path());
        检查原数据(root.path())?;
        assert_eq!(
            fs::read_to_string(root.path().join("restore/previous/lxsc.db"))?,
            "必须保留的原库"
        );
        assert!(root.path().join("restore/pending/lxsc.db").exists());
        Ok(())
    }

    #[test]
    fn 回滚日志损坏时保留两套数据并提示人工恢复() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        private_directory(&root.path().join("restore/previous"))?;
        fs::write(
            root.path().join("restore/previous/lxsc.db"),
            "必须保留的原库",
        )?;
        fs::write(
            root.path().join("restore/previous/journal.json"),
            b"{broken",
        )?;
        let error = AppliedRestore::begin(root.path())
            .err()
            .context("损坏日志的现场必须拒绝自动处理")?
            .to_string();
        assert_manual_recovery_instructions(&error, root.path());
        assert_eq!(
            fs::read_to_string(root.path().join("restore/previous/lxsc.db"))?,
            "必须保留的原库"
        );
        assert_eq!(
            fs::read(root.path().join("restore/previous/journal.json"))?.as_slice(),
            b"{broken"
        );
        assert!(root.path().join("restore/pending/lxsc.db").exists());
        Ok(())
    }

    #[test]
    fn 原库在回滚目录丢失时拒绝删除现场() -> Result<()> {
        let root = tempfile::tempdir()?;
        原数据(root.path())?;
        待恢复计划(root.path(), true)?;
        drop(AppliedRestore::begin(root.path())?);
        fs::remove_file(root.path().join("restore/previous/lxsc.db"))?;
        assert!(AppliedRestore::begin(root.path()).is_err());
        assert_eq!(
            fs::read_to_string(root.path().join("lxsc.db"))?,
            "恢复的数据库"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("restore/previous/secret.key"))?,
            "原文件-secret.key"
        );
        Ok(())
    }
}
