use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};

use super::types::{BackupError, Manifest, ManifestFile, Result};
use crate::secret::SecretBox;

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_KEY_BYTES: u64 = 64 * 1024;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_TAIL_BYTES: u64 = 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = MAX_FILE_BYTES + MAX_MANIFEST_BYTES + MAX_TAIL_BYTES + 4096;

pub(crate) fn file_digest(path: &Path) -> Result<ManifestFile> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| invalid("备份文件名无效"))?
        .to_owned();
    let mut input = open_regular(path)?;
    if input.metadata()?.len() > MAX_FILE_BYTES {
        return Err(invalid("备份文件超过 4 GiB 上限"));
    }
    let mut digest = DigestReader::new(&mut input);
    io::copy(&mut digest, &mut io::sink())?;
    Ok(digest.finish(name))
}

/// 先写入同目录私有暂存文件，同步完整 gzip 后再以不覆盖方式发布。
pub(crate) fn pack(directory: &Path, destination: &Path, manifest: &Manifest) -> Result<()> {
    validate_manifest(manifest)?;
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("备份目标目录无效"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    private_file(temp.as_file())?;
    {
        let gzip = GzEncoder::new(temp.as_file_mut(), Compression::default());
        let mut archive = tar::Builder::new(gzip);
        let json = serde_json::to_vec(manifest).map_err(|error| {
            tracing::warn!(error = %error, "序列化备份清单失败");
            BackupError::Internal(error.into())
        })?;
        if json.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(invalid("备份清单超过大小上限"));
        }
        append(
            &mut archive,
            "manifest.json",
            json.len() as u64,
            json.as_slice(),
        )?;
        for expected in &manifest.files {
            let mut input = open_regular(&directory.join(&expected.path))?;
            if input.metadata()?.len() != expected.size {
                return Err(invalid(format!("{} 大小与清单不一致", expected.path)));
            }
            let mut digest = DigestReader::new(&mut input);
            append(&mut archive, &expected.path, expected.size, &mut digest)?;
            // append 只读取声明长度，额外探测一次可拒绝打包期间增长的文件。
            let mut extra = [0u8; 1];
            if digest.read(&mut extra)? != 0 {
                return Err(invalid(format!("{} 在打包期间发生变化", expected.path)));
            }
            compare_digest(expected, &digest.finish(expected.path.clone()))?;
        }
        archive.into_inner()?.finish()?;
    }
    temp.as_file().sync_all()?;
    temp.persist_noclobber(destination)
        .map_err(|error| BackupError::from(error.error))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// 列表仅允许读取首条清单，避免列出大备份时扫描整个数据库。
#[cfg(test)]
pub(crate) fn inspect(path: &Path) -> Result<Manifest> {
    let input = open_regular(path)?;
    let decoder = GzDecoder::new(BufReader::new(input));
    let mut archive = tar::Archive::new(decoder);
    let mut entries = archive
        .entries()
        .map_err(|error| archive_error("读取备份归档条目", error))?
        .raw(true);
    let mut entry = entries
        .next()
        .ok_or_else(|| invalid("备份清单缺失或格式不正确"))?
        .map_err(|error| archive_error("读取备份首条清单", error))?;
    if !entry.header().entry_type().is_file() || entry.path_bytes().as_ref() != b"manifest.json" {
        return Err(invalid("备份首条必须是普通文件 manifest.json"));
    }
    read_manifest(&mut entry)
}

/// 不调用 tar::unpack，只从白名单普通条目写入空的私有计划目录。
/// 出错时不会发布有效计划，调用者应删除整个目录。
pub(crate) fn unpack(path: &Path, directory: &Path) -> Result<Manifest> {
    ensure_empty_directory(directory)?;
    let decoder = GzDecoder::new(BufReader::new(open_regular(path)?));
    let mut archive = tar::Archive::new(BoundedReader {
        inner: decoder,
        remaining: MAX_EXPANDED_BYTES,
    });
    let mut seen = HashSet::new();
    let mut actual = HashMap::new();
    let mut manifest = None;
    let mut total = 0u64;
    for item in archive
        .entries()
        .map_err(|error| archive_error("读取备份归档条目", error))?
        .raw(true)
    {
        let mut entry = item.map_err(|error| archive_error("读取备份归档条目", error))?;
        if !entry.header().entry_type().is_file() {
            return Err(invalid("备份不允许链接、目录、特殊文件或扩展条目"));
        }
        let path = entry.path_bytes();
        let name = match path.as_ref() {
            b"manifest.json" => "manifest.json",
            b"lxsc.db" => "lxsc.db",
            b"secret.key" => "secret.key",
            _ => return Err(invalid("备份包含非白名单路径或路径穿越")),
        };
        if !seen.insert(name.to_owned()) {
            return Err(invalid(format!("备份包含重复条目：{name}")));
        }
        let size = entry.size();
        if name == "manifest.json" {
            let value = read_manifest(&mut entry)?;
            write_private(
                &directory.join(name),
                &serde_json::to_vec(&value).map_err(|error| {
                    tracing::warn!(error = %error, "序列化已校验的备份清单失败");
                    BackupError::Internal(error.into())
                })?,
            )?;
            manifest = Some(value);
            continue;
        }
        if size > MAX_FILE_BYTES || (name == "secret.key" && size > MAX_KEY_BYTES) {
            return Err(invalid("备份文件超过展开大小上限"));
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| invalid("备份大小溢出"))?;
        if total > MAX_FILE_BYTES {
            return Err(invalid("备份展开总量超过 4 GiB 上限"));
        }
        let mut output = create_private(&directory.join(name))?;
        let mut digest = DigestReader::new(&mut entry);
        io::copy(&mut digest, &mut output).map_err(|error| archive_error("展开备份文件", error))?;
        let value = digest.finish(name.to_owned());
        if value.size != size {
            return Err(invalid(format!("备份条目被截断：{name}")));
        }
        output.sync_all()?;
        actual.insert(name.to_owned(), value);
    }
    // tar 在遇到第一个全零结束块时停止；读完其余零填充，强制验证 gzip CRC/长度与完整尾部。
    let mut bounded = archive.into_inner();
    let mut tail_len = 0u64;
    let mut buffer = [0u8; 8192];
    loop {
        let len = bounded
            .read(&mut buffer)
            .map_err(|error| archive_error("读取备份归档尾部", error))?;
        if len == 0 {
            break;
        }
        tail_len += len as u64;
        if tail_len > MAX_TAIL_BYTES || buffer[..len].iter().any(|byte| *byte != 0) {
            return Err(invalid("备份 tar 结束后含额外内容或过量填充"));
        }
    }
    if tail_len < 512 || !tail_len.is_multiple_of(512) {
        return Err(invalid("备份 tar 结束标记不完整"));
    }
    let mut compressed = bounded.inner.into_inner();
    let mut extra = [0u8; 1];
    if compressed
        .read(&mut extra)
        .map_err(|error| archive_error("检查备份 gzip 结束标记", error))?
        != 0
    {
        return Err(invalid("备份 gzip 结束后含额外内容"));
    }
    let manifest = manifest.ok_or_else(|| invalid("备份清单缺失或格式不正确"))?;
    if actual.len() != manifest.files.len() {
        return Err(invalid("备份文件集合与清单不一致"));
    }
    for expected in &manifest.files {
        let value = actual
            .get(&expected.path)
            .ok_or_else(|| invalid(format!("备份缺少 {}", expected.path)))?;
        compare_digest(expected, value)?;
    }
    File::open(directory)?.sync_all()?;
    Ok(manifest)
}

/// 快照文件不再变化；immutable 禁止 SQLite 为 WAL 头快照创建 wal/shm 副文件。
pub(crate) fn open_snapshot(path: &Path) -> Result<Connection> {
    open_snapshot_mode(path, true, true)
}

fn open_snapshot_for_integrity(path: &Path) -> Result<Connection> {
    open_snapshot_mode(path, false, false)
}

fn open_snapshot_mode(path: &Path, immutable: bool, query_only: bool) -> Result<Connection> {
    // 先拒绝非普通文件；不 canonicalize，保留最终分量给 SQLite 的 NOFOLLOW 校验。
    let _file = open_regular(path)?;
    let absolute = std::path::absolute(path)?;
    let mut uri = url::Url::from_file_path(&absolute)
        .map_err(|_| invalid("备份数据库路径无法转换为文件 URI"))?;
    uri.set_query(Some(if immutable {
        "mode=ro&immutable=1"
    } else {
        "mode=rw"
    }));
    let access = if immutable {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let connection = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_URI
            | access
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(database_error)?;
    connection
        .execute_batch(if query_only {
            "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA mmap_size=0;"
        } else {
            "PRAGMA trusted_schema=OFF; PRAGMA mmap_size=0;"
        })
        .map_err(database_error)?;
    Ok(connection)
}

struct SidecarCleanup {
    paths: Vec<PathBuf>,
}

impl SidecarCleanup {
    fn new(database: &Path) -> Result<Self> {
        let paths = ["-wal", "-shm", "-journal"]
            .into_iter()
            .map(|suffix| {
                let mut value = database.as_os_str().to_owned();
                value.push(suffix);
                PathBuf::from(value)
            })
            .collect::<Vec<_>>();
        for path in &paths {
            match fs::symlink_metadata(path) {
                Ok(_) => return Err(invalid("备份数据库包含意外的 SQLite 副文件")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Self { paths })
    }

    fn clean(&mut self) -> Result<()> {
        for path in &self.paths {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_file() => fs::remove_file(path)?,
                Ok(_) => return Err(invalid("SQLite 完整性检查产生了非普通副文件")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

impl Drop for SidecarCleanup {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

pub(crate) fn validate_snapshot(
    directory: &Path,
    manifest: &Manifest,
    current_schema: u32,
    external_key: Option<&str>,
) -> Result<()> {
    validate_manifest(manifest)?;
    for expected in &manifest.files {
        compare_digest(expected, &file_digest(&directory.join(&expected.path))?)?;
    }
    let database_path = directory.join("lxsc.db");
    let mut sidecars = SidecarCleanup::new(&database_path)?;
    let integrity_connection = open_snapshot_for_integrity(&database_path)?;
    integrity_connection
        .set_limit(
            rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
            64 * 1024 * 1024,
        )
        .map_err(database_error)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    integrity_connection
        .progress_handler(1_000, Some(move || std::time::Instant::now() >= deadline))
        .map_err(database_error)?;
    // 实测 immutable=1 即使 trusted_schema=ON 也会把已损坏的 CHECK 行报告为 ok，因此完整性检查改用隔离的 mode=rw 临时校验连接。
    // 该连接未注册自定义函数，SQLite 默认禁用 load_extension；执行 integrity_check 前开启 query_only，结束时还原连接状态。
    integrity_connection
        .pragma_update(None, "trusted_schema", true)
        .map_err(database_error)?;
    integrity_connection
        .pragma_update(None, "query_only", true)
        .map_err(database_error)?;
    let integrity = integrity_connection.query_row("PRAGMA integrity_check", [], |row| row.get(0));
    let remove_progress = integrity_connection.progress_handler(0, None::<fn() -> bool>);
    let restore_query_only = integrity_connection.pragma_update(None, "query_only", false);
    let restore_trust = integrity_connection.pragma_update(None, "trusted_schema", false);
    drop(integrity_connection);
    sidecars.clean().map_err(|error| {
        tracing::warn!(error = %error, "清理备份数据库校验副文件失败");
        invalid("备份内的数据库已损坏")
    })?;
    let expected_database = manifest
        .files
        .iter()
        .find(|file| file.path == "lxsc.db")
        .ok_or_else(|| invalid("备份清单缺少 lxsc.db"))?;
    compare_digest(expected_database, &file_digest(&database_path)?)?;
    validate_snapshot_directory(directory, manifest)?;
    remove_progress.map_err(database_error)?;
    restore_query_only.map_err(database_error)?;
    restore_trust.map_err(database_error)?;
    let integrity: String = integrity.map_err(database_error)?;
    if integrity != "ok" {
        return Err(invalid("备份数据库完整性检查失败"));
    }
    let connection = open_snapshot(&database_path)?;
    let schema: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(database_error)?;
    if schema != manifest.schema_version {
        return Err(invalid("备份数据库版本与清单不一致"));
    }
    if schema > current_schema {
        return Err(BackupError::UnsupportedVersion);
    }
    let external_key = external_key.filter(|key| !key.is_empty());
    let secret = match manifest.key_mode.as_str() {
        "file" => {
            if external_key.is_some() {
                return Err(BackupError::KeyMismatch(
                    "当前配置的外部密钥会覆盖备份文件密钥；请先移除 LXSC_SECRET_KEY 再恢复".into(),
                ));
            }
            let secret = SecretBox::load(directory, None).map_err(|error| {
                tracing::warn!(error = %error, "读取备份文件密钥失败");
                invalid("备份文件密钥无效")
            })?;
            if secret.fingerprint() != manifest.key_fingerprint {
                return Err(invalid("备份文件密钥指纹与清单不一致"));
            }
            secret
        }
        "external" => {
            let configured = external_key.ok_or_else(|| {
                BackupError::KeyMismatch(
                    "此备份依赖外部密钥，请配置相同的 LXSC_SECRET_KEY 后再恢复".into(),
                )
            })?;
            let secret = SecretBox::load(directory, Some(configured)).map_err(|error| {
                tracing::warn!(error = %error, "加载备份外部密钥失败");
                BackupError::KeyMismatch("当前外部密钥无效".into())
            })?;
            if secret.fingerprint() != manifest.key_fingerprint {
                return Err(BackupError::KeyMismatch(
                    "当前外部密钥与备份所用密钥不同".into(),
                ));
            }
            secret
        }
        _ => return Err(invalid("备份密钥模式无效")),
    };
    // 拒绝同名视图，避免将不可信数据库中的查询逻辑作为用户表执行。
    let user_table: Option<String> = connection
        .query_row(
            "SELECT type FROM sqlite_schema WHERE name='users'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(database_error)?;
    if user_table.as_deref() != Some("table") {
        return Err(invalid("备份缺少 users 数据表"));
    }
    let encrypted: Option<Option<String>> = connection.query_row(
        "SELECT CASE WHEN length(password_enc)<=1048576 THEN password_enc ELSE NULL END FROM users ORDER BY id LIMIT 1",
        [], |row| row.get(0),
    ).optional().map_err(database_error)?;
    match encrypted {
        Some(Some(value)) => {
            secret
                .decrypt(&value)
                .map_err(|_| invalid("备份密钥无法解密用户口令"))?;
        }
        Some(None) => return Err(invalid("备份用户口令数据无效或过大")),
        None => {}
    }
    Ok(())
}

fn validate_snapshot_directory(directory: &Path, manifest: &Manifest) -> Result<()> {
    let mut allowed = HashSet::from(["manifest.json".to_owned(), "metadata.json".to_owned()]);
    allowed.extend(manifest.files.iter().map(|file| file.path.clone()));
    let mut found = HashSet::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid("备份计划含有无效路径"))?;
        if !allowed.contains(&name) || !entry.file_type()?.is_file() || !found.insert(name) {
            return Err(invalid("备份计划目录含有白名单外文件或非普通文件"));
        }
    }
    if manifest
        .files
        .iter()
        .any(|file| !found.contains(&file.path))
    {
        return Err(invalid("备份计划目录缺少清单文件"));
    }
    Ok(())
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    if manifest.format != 1 {
        return Err(BackupError::UnsupportedVersion);
    }
    if !matches!(manifest.kind.as_str(), "auto" | "manual" | "pre_restore")
        || manifest.created_at < 0
        || manifest.host_version.is_empty()
        || manifest.server_id.is_empty()
        || !valid_hex(&manifest.key_fingerprint, 32)
    {
        return Err(invalid("备份清单字段无效"));
    }
    let with_key = match manifest.key_mode.as_str() {
        "file" => true,
        "external" => false,
        _ => return Err(invalid("备份密钥模式无效")),
    };
    if manifest.files.len() != if with_key { 2 } else { 1 } {
        return Err(invalid("备份清单文件集合无效"));
    }
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for file in &manifest.files {
        if !matches!(file.path.as_str(), "lxsc.db" | "secret.key")
            || (file.path == "secret.key" && !with_key)
            || !seen.insert(file.path.as_str())
            || !valid_hex(&file.sha256, 64)
            || file.size == 0
            || file.size > MAX_FILE_BYTES
            || (file.path == "secret.key" && file.size > MAX_KEY_BYTES)
        {
            return Err(invalid("备份清单包含无效路径、大小或摘要"));
        }
        total = total
            .checked_add(file.size)
            .ok_or_else(|| invalid("备份清单大小溢出"))?;
    }
    if !seen.contains("lxsc.db")
        || (with_key && !seen.contains("secret.key"))
        || total > MAX_FILE_BYTES
    {
        return Err(invalid("备份清单文件缺失或总量超过 4 GiB"));
    }
    Ok(())
}

fn read_manifest(entry: &mut tar::Entry<'_, impl Read>) -> Result<Manifest> {
    if entry.size() > MAX_MANIFEST_BYTES {
        return Err(invalid("备份清单超过大小上限"));
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut bytes)
        .map_err(|error| archive_error("读取备份清单内容", error))?;
    let manifest = serde_json::from_slice(&bytes).map_err(|error| {
        tracing::warn!(error = %error, "解析备份清单失败");
        invalid("备份清单缺失或格式不正确")
    })?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn compare_digest(expected: &ManifestFile, actual: &ManifestFile) -> Result<()> {
    if expected.path != actual.path
        || expected.size != actual.size
        || expected.sha256 != actual.sha256
    {
        return Err(invalid("备份内容与清单校验值不一致"));
    }
    Ok(())
}

fn append(
    archive: &mut tar::Builder<impl Write>,
    name: &str,
    size: u64,
    input: impl Read,
) -> Result<()> {
    let mut header = tar::Header::new_ustar();
    header.set_mode(0o600);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(size);
    header.set_cksum();
    archive.append_data(&mut header, name, input.take(size))?;
    Ok(())
}

fn open_regular(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("备份只能读取普通文件"));
    }
    Ok(file)
}

fn create_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    Ok(options.open(path)?)
}

fn private_file(file: &File) -> Result<()> {
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut output = create_private(path)?;
    output.write_all(bytes)?;
    output.sync_all()?;
    Ok(())
}

fn ensure_empty_directory(path: &Path) -> Result<()> {
    if !path.exists() {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path)?;
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || fs::read_dir(path)?.next().is_some()
    {
        return Err(invalid("恢复目标必须是空的普通目录"));
    }
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn invalid(message: impl Into<String>) -> BackupError {
    BackupError::Invalid(message.into())
}
fn archive_error(context: &'static str, error: io::Error) -> BackupError {
    tracing::warn!(error = %error, operation = context, "读取备份归档失败");
    invalid("备份文件不是有效的 lxsc 备份或已损坏")
}
fn database_error(error: rusqlite::Error) -> BackupError {
    tracing::warn!(error = %error, "读取或校验备份内数据库失败");
    invalid("备份内的数据库已损坏")
}

struct DigestReader<R> {
    inner: R,
    hasher: Sha256,
    size: u64,
}
impl<R: Read> DigestReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            size: 0,
        }
    }
    fn finish(self, path: String) -> ManifestFile {
        ManifestFile {
            path,
            size: self.size,
            sha256: hex::encode(self.hasher.finalize()),
        }
    }
}
impl<R: Read> Read for DigestReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = self.inner.read(buffer)?;
        self.size += len as u64;
        if self.size > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "备份文件超过大小上限",
            ));
        }
        self.hasher.update(&buffer[..len]);
        Ok(len)
    }
}

struct BoundedReader<R> {
    inner: R,
    remaining: u64,
}
impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            return if self.inner.read(&mut probe)? == 0 {
                Ok(0)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "备份展开量超过上限",
                ))
            };
        }
        let limit = buffer
            .len()
            .min(self.remaining.min(usize::MAX as u64) as usize);
        let len = self.inner.read(&mut buffer[..limit])?;
        self.remaining -= len as u64;
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(external: Option<&str>) -> (tempfile::TempDir, Manifest) {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("snapshot");
        fs::create_dir(&directory).unwrap();
        let secret = SecretBox::load(&directory, external).unwrap();
        let database = Connection::open(directory.join("lxsc.db")).unwrap();
        database.execute_batch("CREATE TABLE users(id INTEGER PRIMARY KEY, password_enc TEXT NOT NULL); PRAGMA user_version=1;").unwrap();
        database
            .execute(
                "INSERT INTO users VALUES (1,?1)",
                [secret.encrypt("用户口令").unwrap()],
            )
            .unwrap();
        drop(database);
        let mut files = vec![file_digest(&directory.join("lxsc.db")).unwrap()];
        if external.is_none() {
            files.push(file_digest(&directory.join("secret.key")).unwrap());
        }
        let manifest = Manifest {
            format: 1,
            kind: "manual".into(),
            created_at: 1_800_000_000_000,
            host_version: "0.1.0".into(),
            schema_version: 1,
            server_id: "测试服务器".into(),
            key_mode: if external.is_some() {
                "external"
            } else {
                "file"
            }
            .into(),
            key_fingerprint: secret.fingerprint(),
            files,
        };
        (root, manifest)
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut output = GzEncoder::new(Vec::new(), Compression::default());
        output.write_all(bytes).unwrap();
        output.finish().unwrap()
    }

    fn raw_tar(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (path, kind, content) in entries {
            let mut header = tar::Header::new_ustar();
            header.set_mode(0o600);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header.set_entry_type(tar::EntryType::new(*kind));
            header.set_size(content.len() as u64);
            // 不使用 set_path，以构造会被 tar 自身路径 API 拒绝的越界样本。
            header.as_mut_bytes()[..100].fill(0);
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            if *kind == b'1' || *kind == b'2' {
                header.set_link_name("elsewhere").unwrap();
            }
            header.set_cksum();
            bytes.extend_from_slice(header.as_bytes());
            bytes.extend_from_slice(content);
            let padding = (512 - content.len() % 512) % 512;
            bytes.resize(bytes.len() + padding, 0);
        }
        bytes.resize(bytes.len() + 1024, 0);
        bytes
    }

    fn custom_archive(directory: &Path, manifest: &Manifest, filename: &str) -> std::path::PathBuf {
        let json = serde_json::to_vec(manifest).unwrap();
        let database = fs::read(directory.join("snapshot/lxsc.db")).unwrap();
        let key = fs::read(directory.join("snapshot/secret.key")).unwrap_or_default();
        let mut entries = vec![
            ("manifest.json", b'0', json.as_slice()),
            ("lxsc.db", b'0', database.as_slice()),
        ];
        if manifest.key_mode == "file" {
            entries.push(("secret.key", b'0', key.as_slice()));
        }
        let path = directory.join(filename);
        fs::write(&path, gzip(&raw_tar(&entries))).unwrap();
        path
    }

    #[test]
    fn archive_round_trip_private_permissions_and_snapshot_validation() {
        for external in [None, Some("外部密钥")] {
            let (root, manifest) = snapshot(external);
            let package = root.path().join("backup.lxscbak");
            pack(&root.path().join("snapshot"), &package, &manifest).unwrap();
            let inspected = inspect(&package).unwrap();
            assert_eq!(inspected.key_fingerprint, manifest.key_fingerprint);
            let restored = root.path().join("restored");
            let unpacked = unpack(&package, &restored).unwrap();
            validate_snapshot(&restored, &unpacked, 2, external).unwrap();
            for file in &manifest.files {
                assert_eq!(
                    fs::read(root.path().join("snapshot").join(&file.path)).unwrap(),
                    fs::read(restored.join(&file.path)).unwrap()
                );
            }
            #[cfg(unix)]
            {
                assert_eq!(
                    fs::metadata(&package).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                assert_eq!(
                    fs::metadata(&restored).unwrap().permissions().mode() & 0o777,
                    0o700
                );
                for name in ["manifest.json", "lxsc.db"] {
                    assert_eq!(
                        fs::metadata(restored.join(name))
                            .unwrap()
                            .permissions()
                            .mode()
                            & 0o777,
                        0o600
                    );
                }
            }
            assert!(pack(&root.path().join("snapshot"), &package, &manifest).is_err());
            assert!(unpack(&package, &restored).is_err());
        }
    }

    #[test]
    fn rejects_traversal_absolute_noncanonical_unknown_and_duplicate_entries() {
        let root = tempfile::tempdir().unwrap();
        for (index, path) in [
            "../escape",
            "/escape",
            "./lxsc.db",
            "sub/lxsc.db",
            "lxsc.db/../escape",
            "sub\\lxsc.db",
            "config.yaml",
        ]
        .into_iter()
        .enumerate()
        {
            let package = root.path().join(format!("bad-{index}"));
            fs::write(&package, gzip(&raw_tar(&[(path, b'0', b"x")]))).unwrap();
            assert!(matches!(
                unpack(&package, &root.path().join(format!("plan-{index}"))),
                Err(BackupError::Invalid(_))
            ));
        }
        let (root, manifest) = snapshot(None);
        let json = serde_json::to_vec(&manifest).unwrap();
        let package = root.path().join("duplicate");
        fs::write(
            &package,
            gzip(&raw_tar(&[
                ("manifest.json", b'0', &json),
                ("manifest.json", b'0', &json),
            ])),
        )
        .unwrap();
        assert!(matches!(
            unpack(&package, &root.path().join("plan")),
            Err(BackupError::Invalid(_))
        ));
    }

    #[test]
    fn rejects_links_special_files_and_extension_headers() {
        let root = tempfile::tempdir().unwrap();
        for (index, kind) in (*b"123456LKSxg").into_iter().enumerate() {
            let package = root.path().join(format!("bad-{index}"));
            fs::write(&package, gzip(&raw_tar(&[("lxsc.db", kind, b"")]))).unwrap();
            assert!(matches!(
                unpack(&package, &root.path().join(format!("plan-{index}"))),
                Err(BackupError::Invalid(_))
            ));
        }
    }

    #[test]
    fn rejects_oversized_manifest_file_and_bounded_reader_overflow() {
        let root = tempfile::tempdir().unwrap();
        for (index, (name, size)) in [
            ("manifest.json", MAX_MANIFEST_BYTES + 1),
            ("lxsc.db", MAX_FILE_BYTES + 1),
            ("secret.key", MAX_KEY_BYTES + 1),
        ]
        .into_iter()
        .enumerate()
        {
            let mut header = tar::Header::new_ustar();
            header.set_path(name).unwrap();
            header.set_size(size);
            header.set_mode(0o600);
            header.set_cksum();
            let package = root.path().join(format!("bad-{index}"));
            fs::write(&package, gzip(header.as_bytes())).unwrap();
            assert!(matches!(
                unpack(&package, &root.path().join(format!("plan-{index}"))),
                Err(BackupError::Invalid(_))
            ));
            if name == "manifest.json" {
                assert!(inspect(&package).is_err());
            }
        }
        let mut reader = BoundedReader {
            inner: b"12345".as_slice(),
            remaining: 4,
        };
        assert!(reader.read_to_end(&mut Vec::new()).is_err());
    }

    #[test]
    fn rejects_checksum_size_file_set_and_manifest_version_errors() {
        let (root, manifest) = snapshot(None);
        let mut wrong_hash = manifest.clone();
        wrong_hash.files[0].sha256 = "0".repeat(64);
        let package = custom_archive(root.path(), &wrong_hash, "hash");
        assert!(matches!(
            unpack(&package, &root.path().join("hash-plan")),
            Err(BackupError::Invalid(_))
        ));
        assert!(
            pack(
                &root.path().join("snapshot"),
                &root.path().join("unpublished"),
                &wrong_hash
            )
            .is_err()
        );
        assert!(!root.path().join("unpublished").exists());
        let mut wrong_size = manifest.clone();
        wrong_size.files[0].size += 1;
        let package = custom_archive(root.path(), &wrong_size, "size");
        assert!(unpack(&package, &root.path().join("size-plan")).is_err());
        let json = serde_json::to_vec(&manifest).unwrap();
        let package = root.path().join("missing");
        fs::write(&package, gzip(&raw_tar(&[("manifest.json", b'0', &json)]))).unwrap();
        assert!(unpack(&package, &root.path().join("missing-plan")).is_err());
        let mut future = manifest.clone();
        future.format = 2;
        assert!(matches!(
            validate_manifest(&future),
            Err(BackupError::UnsupportedVersion)
        ));
        let mut duplicate = manifest.clone();
        duplicate.files[1] = duplicate.files[0].clone();
        assert!(validate_manifest(&duplicate).is_err());
        let mut traversal = manifest;
        traversal.files[0].path = "../lxsc.db".into();
        assert!(validate_manifest(&traversal).is_err());
    }

    #[test]
    fn 损坏压缩数据_tar结构无效与清单_json错误均返回中文提示() {
        let root = tempfile::tempdir().unwrap();
        let mut malformed_tar = raw_tar(&[("manifest.json", b'0', b"{}")]);
        malformed_tar[148] ^= 1;
        let cases = [
            (
                "损坏压缩数据",
                vec![0x1f, 0x8b, 0x00, 0x00],
                "备份文件不是有效的 lxsc 备份或已损坏",
            ),
            (
                "tar结构无效",
                gzip(&malformed_tar),
                "备份文件不是有效的 lxsc 备份或已损坏",
            ),
            (
                "清单 JSON 无效",
                gzip(&raw_tar(&[("manifest.json", b'0', b"{invalid")])),
                "备份清单缺失或格式不正确",
            ),
        ];

        for (index, (case, bytes, expected)) in cases.into_iter().enumerate() {
            let package = root.path().join(format!("bad-{index}.lxscbak"));
            let plan = root.path().join(format!("plan-{index}"));
            fs::write(&package, bytes).unwrap();
            fs::create_dir(&plan).unwrap();
            match unpack(&package, &plan) {
                Err(BackupError::Invalid(message)) => assert_eq!(message, expected, "{case}"),
                other => panic!("{case} 应返回中文备份错误，实际为 {other:?}"),
            }
        }
    }

    #[test]
    fn verifies_complete_gzip_crc_tail_and_rejects_appended_content() {
        let (root, manifest) = snapshot(None);
        let package = root.path().join("valid");
        pack(&root.path().join("snapshot"), &package, &manifest).unwrap();
        let valid = fs::read(&package).unwrap();
        let mut cases = Vec::new();
        let mut crc = valid.clone();
        let len = crc.len();
        crc[len - 8] ^= 1;
        cases.push(crc);
        cases.push(valid[..valid.len() - 1].to_vec());
        let mut appended = valid.clone();
        appended.push(0);
        cases.push(appended);
        let mut member = valid.clone();
        member.extend_from_slice(&gzip(b""));
        cases.push(member);
        let mut tar_bytes = Vec::new();
        GzDecoder::new(valid.as_slice())
            .read_to_end(&mut tar_bytes)
            .unwrap();
        let mut hidden_entry = tar_bytes.clone();
        hidden_entry.extend_from_slice(&raw_tar(&[("lxsc.db", b'0', b"hidden")]));
        cases.push(gzip(&hidden_entry));
        tar_bytes.truncate(tar_bytes.len() - 512);
        cases.push(gzip(&tar_bytes));
        for (index, bytes) in cases.into_iter().enumerate() {
            let damaged = root.path().join(format!("damaged-{index}"));
            fs::write(&damaged, bytes).unwrap();
            assert!(
                matches!(
                    unpack(&damaged, &root.path().join(format!("plan-{index}"))),
                    Err(BackupError::Invalid(_))
                ),
                "损坏样本 {index} 不应通过"
            );
        }
    }

    #[test]
    fn snapshot_checks_schema_integrity_key_mode_fingerprint_and_password() {
        let (root, manifest) = snapshot(None);
        let directory = root.path().join("snapshot");
        validate_snapshot(&directory, &manifest, 1, None).unwrap();
        assert!(matches!(
            validate_snapshot(&directory, &manifest, 0, None),
            Err(BackupError::UnsupportedVersion)
        ));
        assert!(matches!(
            validate_snapshot(&directory, &manifest, 1, Some("外部密钥")),
            Err(BackupError::KeyMismatch(_))
        ));
        let mut mismatched = manifest.clone();
        mismatched.schema_version = 2;
        assert!(matches!(
            validate_snapshot(&directory, &mismatched, 2, None),
            Err(BackupError::Invalid(_))
        ));
        let mut wrong_fingerprint = manifest.clone();
        wrong_fingerprint.key_fingerprint = "0".repeat(32);
        assert!(matches!(
            validate_snapshot(&directory, &wrong_fingerprint, 1, None),
            Err(BackupError::Invalid(_))
        ));
        let database = Connection::open(directory.join("lxsc.db")).unwrap();
        database
            .execute("UPDATE users SET password_enc='无效密文'", [])
            .unwrap();
        drop(database);
        let mut wrong_password = manifest;
        wrong_password.files[0] = file_digest(&directory.join("lxsc.db")).unwrap();
        assert!(matches!(
            validate_snapshot(&directory, &wrong_password, 1, None),
            Err(BackupError::Invalid(_))
        ));
        fs::write(directory.join("lxsc.db"), b"not sqlite").unwrap();
        wrong_password.files[0] = file_digest(&directory.join("lxsc.db")).unwrap();
        assert!(matches!(
            validate_snapshot(&directory, &wrong_password, 1, None),
            Err(BackupError::Invalid(_))
        ));
        let (root, external_manifest) = snapshot(Some("相同的外部密钥"));
        let directory = root.path().join("snapshot");
        assert!(matches!(
            validate_snapshot(&directory, &external_manifest, 1, None),
            Err(BackupError::KeyMismatch(_))
        ));
        assert!(matches!(
            validate_snapshot(&directory, &external_manifest, 1, Some("不同的外部密钥")),
            Err(BackupError::KeyMismatch(_))
        ));
        validate_snapshot(&directory, &external_manifest, 1, Some("相同的外部密钥")).unwrap();
        assert!(!directory.join("secret.key").exists());
    }

    #[test]
    fn rejects_integrity_check_failures_even_with_matching_file_hashes() {
        let (root, mut manifest) = snapshot(None);
        let directory = root.path().join("snapshot");
        let database = Connection::open(directory.join("lxsc.db")).unwrap();
        let mode: String = database
            .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        database.execute_batch("CREATE TABLE damaged(value INTEGER CHECK(value>0)); PRAGMA ignore_check_constraints=ON; INSERT INTO damaged VALUES(-1); PRAGMA ignore_check_constraints=OFF;").unwrap();
        let integrity: String = database
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_ne!(integrity, "ok");
        drop(database);
        assert_eq!(
            &fs::read(directory.join("lxsc.db")).unwrap()[18..20],
            &[1, 1]
        );
        assert!(!directory.join("lxsc.db-wal").exists());
        let copy = directory.join("integrity-check-copy.db");
        fs::copy(directory.join("lxsc.db"), &copy).unwrap();
        let reopened = Connection::open(&copy).unwrap();
        let persisted: i64 = reopened
            .query_row("SELECT value FROM damaged", [], |row| row.get(0))
            .unwrap();
        assert_eq!(persisted, -1, "违规值必须已写入主库文件");
        let persisted_integrity: String = reopened
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_ne!(
            persisted_integrity, "ok",
            "复制后用全新普通连接必须仍能检测违规值"
        );
        drop(reopened);
        fs::remove_file(copy).unwrap();
        manifest.files[0] = file_digest(&directory.join("lxsc.db")).unwrap();
        let immutable = open_snapshot(&directory.join("lxsc.db")).unwrap();
        immutable
            .pragma_update(None, "trusted_schema", true)
            .unwrap();
        let immutable_integrity: String = immutable
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            immutable_integrity, "ok",
            "无WAL的CHECK损坏仍被immutable标为ok，验证必须使用普通只读连接"
        );
        immutable
            .pragma_update(None, "trusted_schema", false)
            .unwrap();
        drop(immutable);
        let mut sidecars = SidecarCleanup::new(&directory.join("lxsc.db")).unwrap();
        let readonly = open_snapshot_for_integrity(&directory.join("lxsc.db")).unwrap();
        let trusted_before: bool = readonly
            .query_row("PRAGMA trusted_schema", [], |row| row.get(0))
            .unwrap();
        readonly
            .pragma_update(None, "trusted_schema", true)
            .unwrap();
        let trusted_after: bool = readonly
            .query_row("PRAGMA trusted_schema", [], |row| row.get(0))
            .unwrap();
        let readonly_integrity: String = readonly
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        drop(readonly);
        sidecars.clean().unwrap();
        assert!(!trusted_before && trusted_after);
        assert_ne!(readonly_integrity, "ok", "普通只读连接仍未检查CHECK约束");
        let validation = validate_snapshot(&directory, &manifest, 1, None);
        assert!(
            matches!(validation, Err(BackupError::Invalid(_))),
            "完整性检查错误类型不正确：{validation:?}"
        );
    }

    #[test]
    fn rejects_page_corruption_after_recomputing_manifest_hash() {
        let (root, mut manifest) = snapshot(None);
        let directory = root.path().join("snapshot");
        let path = directory.join("lxsc.db");
        let (root_page, page_size) = {
            let mut database = Connection::open(&path).unwrap();
            database
                .execute_batch("CREATE TABLE damaged(value TEXT); CREATE INDEX damaged_index ON damaged(value);")
                .unwrap();
            let transaction = database.transaction().unwrap();
            for index in 0..10_000 {
                transaction
                    .execute(
                        "INSERT INTO damaged VALUES (?1)",
                        [format!("entry-{index:08}")],
                    )
                    .unwrap();
            }
            transaction.commit().unwrap();
            let root_page: i64 = database
                .query_row(
                    "SELECT rootpage FROM sqlite_schema WHERE name='damaged_index'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let page_size: i64 = database
                .pragma_query_value(None, "page_size", |row| row.get(0))
                .unwrap();
            assert!(root_page > 1);
            (root_page, page_size)
        };
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        std::io::Seek::seek(
            &mut file,
            std::io::SeekFrom::Start(((root_page - 1) * page_size) as u64),
        )
        .unwrap();
        file.write_all(&[0xff]).unwrap();
        file.sync_all().unwrap();
        let direct = Connection::open(&path).and_then(|database| {
            database.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
        });
        let detected = match direct {
            Ok(message) => message != "ok",
            Err(_) => true,
        };
        assert!(detected, "普通连接必须检测索引页损坏");
        manifest.files[0] = file_digest(&path).unwrap();
        assert!(matches!(
            validate_snapshot(&directory, &manifest, 1, None),
            Err(BackupError::Invalid(_))
        ));
    }

    #[test]
    fn immutable_wal_snapshot_validation_does_not_create_sidecars() {
        let (root, mut manifest) = snapshot(None);
        let directory = root.path().join("snapshot");
        let path = directory.join("lxsc.db");
        let database = Connection::open(&path).unwrap();
        let mode: String = database
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        database
            .execute("UPDATE users SET password_enc=password_enc", [])
            .unwrap();
        drop(database);
        // 关闭源连接会完成 checkpoint 并清理副文件，但数据库头仍处于 WAL 模式。
        assert_eq!(&fs::read(&path).unwrap()[18..20], &[2, 2]);
        manifest.files[0] = file_digest(&path).unwrap();
        for suffix in ["-wal", "-shm"] {
            assert!(!directory.join(format!("lxsc.db{suffix}")).exists());
        }
        validate_snapshot(&directory, &manifest, 1, None).unwrap();
        let readonly = open_snapshot(&path).unwrap();
        assert_eq!(
            readonly
                .query_row("SELECT count(*) FROM users", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            1
        );
        assert!(readonly.execute("DELETE FROM users", []).is_err());
        for suffix in ["-wal", "-shm"] {
            assert!(!directory.join(format!("lxsc.db{suffix}")).exists());
        }
        drop(readonly);
        for suffix in ["-wal", "-shm"] {
            assert!(!directory.join(format!("lxsc.db{suffix}")).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn immutable_snapshot_uri_percent_encodes_path_components() {
        let (root, manifest) = snapshot(None);
        let directory = root.path().join("快照 空格#问号?百分号%00");
        fs::rename(root.path().join("snapshot"), &directory).unwrap();
        validate_snapshot(&directory, &manifest, 1, None).unwrap();
        let readonly = open_snapshot(&directory.join("lxsc.db")).unwrap();
        assert_eq!(
            readonly
                .query_row("SELECT count(*) FROM users", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_source_and_destination_symlinks() {
        let (root, manifest) = snapshot(None);
        let target = root.path().join("snapshot/lxsc.db");
        let link = root.path().join("symlink");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(file_digest(&link).is_err());
        let package = root.path().join("valid");
        pack(&root.path().join("snapshot"), &package, &manifest).unwrap();
        let directory_link = root.path().join("directory-link");
        std::os::unix::fs::symlink(root.path().join("snapshot"), &directory_link).unwrap();
        assert!(unpack(&package, &directory_link).is_err());
    }
}
