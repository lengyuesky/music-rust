//! 在线快照、恢复预检与生命周期管理；密钥和数据库只在宿主启动时装配一次。

pub(crate) mod apply;
mod archive;
mod crypto;
mod models;
#[allow(dead_code)]
mod remote;
mod schedule;
mod service;
mod types;

pub(crate) use models::{
    BackupsView, CreateBackupResult, ExportView, PrepareRequest, RestorePlan, SettingsPatch,
    TestRemoteRequest, TestRemoteResponse, UploadView,
};
pub(crate) use remote::RemoteTarget;
pub(crate) use service::{BackupService, UPLOAD_MAX_BYTES};
pub(crate) use types::BackupError;

#[cfg(test)]
mod plugins_tests;
#[cfg(test)]
mod tests;
