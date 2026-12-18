use std::io;

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub(crate) enum BackupError {
    #[error("{0}")]
    BadRequest(String),
    #[error("备份口令缺失、口令错误或加密文件已损坏")]
    BadPassphrase,
    #[error("备份格式或数据库版本比当前宿主更新，无法恢复")]
    UnsupportedVersion,
    #[error("{0}")]
    KeyMismatch(String),
    #[error("{0}")]
    Invalid(String),
    #[error("另一个备份或恢复操作正在进行")]
    Busy,
    #[error("备份、上传文件或恢复计划不存在或已过期")]
    NotFound,
    #[error("备份操作失败：{0}")]
    Internal(#[source] anyhow::Error),
}

impl From<anyhow::Error> for BackupError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Internal(error.into())
    }
}

pub(crate) type Result<T> = std::result::Result<T, BackupError>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Manifest {
    pub format: u32,
    pub kind: String,
    pub created_at: i64,
    pub host_version: String,
    pub schema_version: u32,
    pub server_id: String,
    pub key_mode: String,
    pub key_fingerprint: String,
    pub files: Vec<ManifestFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackupEntry {
    pub name: String,
    pub kind: String,
    pub created_at: i64,
    pub size: u64,
    pub host_version: String,
    pub schema_version: u32,
    pub key_included: bool,
    pub target: String,
    pub encrypted: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SummaryPlugin {
    pub id: String,
    pub kind: String,
    pub version: String,
    pub installed_here: bool,
}
