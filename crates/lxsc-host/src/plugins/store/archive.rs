//! 只解开普通文件/目录，不委托 tar::unpack 的路径或权限处理。

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use flate2::read::MultiGzDecoder;
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest, PACKAGE_UNPACKED_MAX_BYTES};
use tempfile::TempDir;

use super::{StoreError, StoreResult};

const MAX_ENTRIES: usize = 32_768;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

pub(super) struct Package {
    pub(super) directory: TempDir,
    pub(super) manifest: Manifest,
    pub(super) unpacked_bytes: u64,
}

pub(super) fn target() -> StoreResult<&'static str> {
    if !cfg!(target_os = "linux") {
        return Err(StoreError::Invalid("宿主平台未在协议 v1 启用".into()));
    }
    if cfg!(target_arch = "aarch64") {
        Ok(LINUX_ARM64)
    } else if cfg!(target_arch = "x86_64") {
        Ok(LINUX_AMD64)
    } else {
        Err(StoreError::Invalid("宿主架构未在协议 v1 启用".into()))
    }
}

pub(super) fn unpack(archive: &Path, staging: &Path) -> StoreResult<Package> {
    unpack_for_target(archive, staging, target()?, PACKAGE_UNPACKED_MAX_BYTES)
}

/// 测试可指定目标与更小限额；生产只使用编译期平台和协议 256 MiB 上限。
pub(super) fn unpack_for_target(
    archive: &Path,
    staging: &Path,
    target: &str,
    limit: u64,
) -> StoreResult<Package> {
    let directory = tempfile::Builder::new()
        .prefix("package-")
        .tempdir_in(staging)?;
    let decoder = MultiGzDecoder::new(File::open(archive)?);
    // 限制所有已解压字节（也含 tar 头、填充及尾部），不能让扩展头或尾随 gzip 绕过。
    let reader = BoundedRead {
        reader: decoder,
        read: 0,
        limit,
    };
    let mut archive = tar::Archive::new(reader);
    let mut seen = HashSet::new();
    let mut directories = HashSet::new();
    let mut files = HashSet::new();
    let mut payload_bytes = 0_u64;
    for entry in archive.entries().map_err(archive_error)?.raw(true) {
        let mut entry = entry.map_err(archive_error)?;
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(StoreError::Invalid(
                "插件包仅允许普通文件与目录，拒绝链接、设备及扩展条目".into(),
            ));
        }
        let path = safe_path(&entry.path_bytes(), kind.is_dir())?;
        if seen.len() >= MAX_ENTRIES {
            return Err(StoreError::Limit("插件包条目数量超出上限"));
        }
        if !seen.insert(path.clone()) {
            return Err(StoreError::Invalid("插件包包含重复路径，不允许覆盖".into()));
        }
        if (kind.is_file() && directories.contains(&path))
            || files.contains(&path)
            || path
                .ancestors()
                .skip(1)
                .any(|parent| files.contains(parent))
        {
            return Err(StoreError::Invalid(
                "插件包文件与目录路径冲突，不允许覆盖".into(),
            ));
        }
        // 隐式父目录也占用目录名；后来的普通文件不能覆盖它。
        for parent in path
            .ancestors()
            .skip(1)
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            directories.insert(parent.to_path_buf());
        }
        if kind.is_dir() {
            directories.insert(path.clone());
        } else {
            files.insert(path.clone());
        }
        let size = entry.size();
        if size > limit
            || payload_bytes
                .checked_add(size)
                .is_none_or(|bytes| bytes > limit)
        {
            return Err(StoreError::Limit("插件包解压大小超出上限"));
        }
        payload_bytes += size;
        let destination = directory.path().join(&path);
        if kind.is_dir() {
            if size != 0 {
                return Err(StoreError::Invalid("目录条目不能包含文件数据".into()));
            }
            create_directories(directory.path(), &destination)?;
        } else {
            if let Some(parent) = destination.parent() {
                create_directories(directory.path(), parent)?;
            }
            // 暂存目录由宿主独占；逐条拒绝链接，并且绝不打开已存在文件进行覆盖。
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&destination)?;
            let copied = io::copy(&mut entry, &mut output).map_err(archive_error)?;
            if copied != size {
                return Err(StoreError::Invalid("插件包文件数据被截断".into()));
            }
            output.flush()?;
        }
    }
    // tar 的终止块后只接受零填充；仍读到 gzip EOF，以核验 CRC 并截断尾随解压炸弹。
    let mut reader = archive.into_inner();
    let mut buffer = [0_u8; 8192];
    loop {
        let length = reader.read(&mut buffer).map_err(archive_error)?;
        if length == 0 {
            break;
        }
        if buffer[..length].iter().any(|byte| *byte != 0) {
            return Err(StoreError::Invalid("插件包终止块后存在非零数据".into()));
        }
    }
    let manifest_file = directory.path().join("plugin.json");
    let metadata = fs::symlink_metadata(&manifest_file)
        .map_err(|_| StoreError::Invalid("插件包根下缺少普通文件 plugin.json".into()))?;
    if !metadata.is_file() {
        return Err(StoreError::Invalid("plugin.json 必须是普通文件".into()));
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(StoreError::Limit("plugin.json 超出 1 MiB 上限"));
    }
    let manifest: Manifest = serde_json::from_slice(&fs::read(manifest_file)?)
        .map_err(|_| StoreError::Invalid("plugin.json 不是有效清单 JSON".into()))?;
    manifest
        .validate()
        .map_err(|error| StoreError::Invalid(error.to_string()))?;
    let entry = manifest
        .entry
        .get(target)
        .ok_or_else(|| StoreError::Invalid(format!("清单缺少目标平台 {target} 的入口")))?;
    let executable = directory.path().join(safe_path(entry.as_bytes(), false)?);
    if !fs::symlink_metadata(&executable).is_ok_and(|metadata| metadata.is_file()) {
        return Err(StoreError::Invalid(
            "本机 entry 必须指向包内普通文件".into(),
        ));
    }
    if !executable
        .canonicalize()?
        .starts_with(directory.path().canonicalize()?)
    {
        return Err(StoreError::Invalid("插件入口越过解包目录".into()));
    }
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    // 清单与资源永不沿用包里的 setuid、setgid 或任意可写权限。
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o755))?;
    Ok(Package {
        directory,
        manifest,
        unpacked_bytes: reader.read,
    })
}

fn create_directories(root: &Path, directory: &Path) -> StoreResult<()> {
    fs::create_dir_all(directory)?;
    // 文件可先于显式目录条目出现；隐式父目录同样不能依赖可能宽松的宿主 umask。
    for parent in directory.ancestors().take_while(|path| *path != root) {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn safe_path(bytes: &[u8], directory: bool) -> StoreResult<PathBuf> {
    let path = std::str::from_utf8(bytes)
        .map_err(|_| StoreError::Invalid("插件包路径必须为 UTF-8".into()))?;
    let path = if directory {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    if path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', '\0'])
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | "..") || part.contains(':'))
        || path.len() > 4096
    {
        return Err(StoreError::Invalid(
            "插件包路径不是安全的包内相对路径".into(),
        ));
    }
    Ok(PathBuf::from(path))
}

#[derive(Debug)]
struct ExpansionLimit;
impl std::fmt::Display for ExpansionLimit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("插件包解压大小超出上限")
    }
}
impl std::error::Error for ExpansionLimit {}

struct BoundedRead<R> {
    reader: R,
    read: u64,
    limit: u64,
}
impl<R: Read> Read for BoundedRead<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // 多读最多一个字节用来区分恰好到上限的 EOF；超限时不再交给 tar 或磁盘。
        let size = buffer
            .len()
            .min(self.limit.saturating_sub(self.read).saturating_add(1) as usize);
        let length = self.reader.read(&mut buffer[..size])?;
        self.read += length as u64;
        if self.read > self.limit {
            return Err(io::Error::other(ExpansionLimit));
        }
        Ok(length)
    }
}

fn archive_error(error: io::Error) -> StoreError {
    if error
        .get_ref()
        .is_some_and(|error| error.is::<ExpansionLimit>())
    {
        StoreError::Limit("插件包解压大小超出上限")
    } else {
        StoreError::Invalid("插件包不是完整、有效的安全 tar.gz 归档".into())
    }
}
