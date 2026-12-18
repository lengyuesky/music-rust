//! 备份设置与网页摘要独立于运行时设置，避免将敏感文件操作混入插件配置广播。

use serde::{Deserialize, Serialize};

use super::types::{BackupEntry, SummaryPlugin};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BackupSettings {
    pub auto: bool,
    pub time: String,
    pub keep: u32,
    #[serde(default)]
    pub has_passphrase: bool,
    #[serde(default)]
    pub webdav: WebDavSettingsView,
    #[serde(default)]
    pub s3: S3SettingsView,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebDavSettingsView {
    pub enabled: bool,
    pub url: String,
    pub username: String,
    pub has_password: bool,
    pub path: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct S3SettingsView {
    pub enabled: bool,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub has_secret_access_key: bool,
    pub prefix: String,
    pub force_path_style: bool,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            auto: true,
            time: "04:00".into(),
            keep: 7,
            has_passphrase: false,
            webdav: WebDavSettingsView::default(),
            s3: S3SettingsView::default(),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SettingsPatch {
    pub auto: Option<bool>,
    pub time: Option<String>,
    pub keep: Option<u32>,
    pub passphrase: Option<String>,
    pub webdav: Option<WebDavPatch>,
    pub s3: Option<S3Patch>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WebDavPatch {
    pub enabled: Option<bool>,
    pub url: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub clear_password: Option<bool>,
    pub path: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct S3Patch {
    pub enabled: Option<bool>,
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub bucket: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub clear_secret_access_key: Option<bool>,
    pub prefix: Option<String>,
    pub force_path_style: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteTargetStatus {
    pub target: String,
    pub enabled: bool,
    pub ok: bool,
    pub count: usize,
    pub usage_bytes: u64,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TargetPushResult {
    pub target: String,
    pub ok: bool,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateBackupResult {
    pub name: String,
    pub size: u64,
    pub encrypted: bool,
    pub results: Vec<TargetPushResult>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TestRemoteRequest {
    pub target: super::remote::RemoteTarget,
    pub webdav: Option<WebDavPatch>,
    pub s3: Option<S3Patch>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestRemoteResponse {
    pub ok: bool,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LastAuto {
    pub at: i64,
    pub ok: bool,
    pub error: Option<String>,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LastRestore {
    pub at: i64,
    pub source: String,
    pub backup_created_at: Option<i64>,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackupsView {
    pub items: Vec<BackupEntry>,
    pub targets: Vec<RemoteTargetStatus>,
    pub settings: BackupSettings,
    pub next_auto_at: Option<i64>,
    pub last_auto: Option<LastAuto>,
    pub running: bool,
    pub key_mode: String,
    pub usage_bytes: u64,
    pub last_restore: Option<LastRestore>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RestoreSummary {
    pub name: String,
    pub kind: Option<String>,
    pub created_at: i64,
    pub host_version: String,
    pub schema_version: u32,
    pub current_schema_version: u32,
    pub key_mode: String,
    pub users: u64,
    pub playlists: u64,
    pub source_instances: u64,
    pub plugins: Vec<SummaryPlugin>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RestorePlan {
    pub token: String,
    pub expires_at: i64,
    pub summary: RestoreSummary,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportView {
    pub url: String,
    pub expires_at: i64,
    pub encrypted: bool,
    pub filename: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UploadView {
    pub upload_id: String,
    pub encrypted: bool,
    pub size: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PrepareRequest {
    pub target: Option<super::remote::RemoteTarget>,
    pub backup: Option<String>,
    pub upload_id: Option<String>,
    pub passphrase: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlanMetadata {
    pub user_id: i64,
    pub expires_at: i64,
    pub source: String,
    pub backup_created_at: i64,
}
