//! 备份 Web 边界只接受管理员，文件路径与令牌由备份服务再次校验。

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use lxsc_proto::ErrorCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AdminUser, WebError, extract::WebJson};
use crate::{
    AppState,
    backup::{
        BackupError, BackupsView, CreateBackupResult, ExportView, PrepareRequest, RemoteTarget,
        RestorePlan, SettingsPatch, TestRemoteRequest, TestRemoteResponse, UPLOAD_MAX_BYTES,
        UploadView,
    },
};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/backups", get(list).post(create))
        .route("/backups/export", post(export_live))
        .route("/backups/settings", put(settings))
        .route("/backups/{target}/{name}", delete(remove))
        .route("/backups/{target}/{name}/export", post(export))
        .route("/backups/test", post(test_remote))
        .route("/backups/downloads/{token}", get(download))
        .route(
            "/backups/restore/upload",
            post(upload).layer(DefaultBodyLimit::max(UPLOAD_MAX_BYTES)),
        )
        .route("/backups/restore/prepare", post(prepare))
        .route("/backups/restore/plans/{token}", delete(cancel))
        .route("/backups/restore/confirm", post(confirm))
}

pub(super) fn accepts_upload(parts: &Parts, media_type: &str) -> bool {
    parts.method == http::Method::POST
        && matches!(
            parts.uri.path(),
            "/backups/restore/upload" | "/web/api/backups/restore/upload"
        )
        && media_type == "application/octet-stream"
}

async fn list(State(state): State<AppState>, _: AdminUser) -> Result<Json<BackupsView>, WebError> {
    Ok(Json(state.backups.view().await?))
}

async fn settings(
    State(state): State<AppState>,
    _: AdminUser,
    WebJson(patch): WebJson<SettingsPatch>,
) -> Result<Json<BackupsView>, WebError> {
    Ok(Json(state.backups.update_settings(patch).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    target: Option<RemoteTarget>,
}

async fn create(
    State(state): State<AppState>,
    _: AdminUser,
    request: Request,
) -> Result<Json<CreateBackupResult>, WebError> {
    let bytes = axum::body::to_bytes(request.into_body(), 1024)
        .await
        .map_err(|_| WebError::new(ErrorCode::BadRequest, "请求体无效"))?;
    let target = if bytes.is_empty() {
        None
    } else {
        serde_json::from_slice::<CreateRequest>(&bytes)
            .map_err(|error| WebError::new(ErrorCode::BadRequest, error.to_string()))?
            .target
    };
    Ok(Json(state.backups.create_target(target).await?))
}

async fn remove(
    State(state): State<AppState>,
    _: AdminUser,
    Path((target, name)): Path<(RemoteTarget, String)>,
) -> Result<StatusCode, WebError> {
    state.backups.delete(target, name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExportRequest {
    passphrase: Option<String>,
}

async fn export_live(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    request: Request,
) -> Result<Json<ExportView>, WebError> {
    let bytes = axum::body::to_bytes(request.into_body(), 4096)
        .await
        .map_err(|_| WebError::new(ErrorCode::BadRequest, "请求体无效"))?;
    let passphrase = if bytes.is_empty() {
        None
    } else {
        serde_json::from_slice::<ExportRequest>(&bytes)
            .map_err(|error| WebError::new(ErrorCode::BadRequest, error.to_string()))?
            .passphrase
    };
    Ok(Json(state.backups.export_live(user.id, passphrase).await?))
}

async fn export(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Path((target, name)): Path<(RemoteTarget, String)>,
    WebJson(request): WebJson<ExportRequest>,
) -> Result<Json<ExportView>, WebError> {
    Ok(Json(
        state
            .backups
            .export_remote(user.id, target, name, request.passphrase)
            .await?,
    ))
}

async fn test_remote(
    State(state): State<AppState>,
    _: AdminUser,
    WebJson(request): WebJson<TestRemoteRequest>,
) -> Result<Json<TestRemoteResponse>, WebError> {
    Ok(Json(state.backups.test_remote(request).await?))
}

async fn download(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Path(token): Path<String>,
) -> Result<Response, WebError> {
    let (filename, body) = state.backups.download(user.id, &token).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        body,
    )
        .into_response())
}

async fn upload(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    request: Request,
) -> Result<Json<UploadView>, WebError> {
    let content_type =
        crate::router::single_header(request.headers(), header::CONTENT_TYPE.as_str())
            .ok()
            .flatten()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/octet-stream")) {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "备份上传仅接受 application/octet-stream",
        ));
    }
    Ok(Json(
        state.backups.upload(user.id, request.into_body()).await?,
    ))
}

async fn prepare(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    WebJson(request): WebJson<PrepareRequest>,
) -> Result<Json<RestorePlan>, WebError> {
    Ok(Json(state.backups.prepare(user.id, request).await?))
}

async fn cancel(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Path(token): Path<String>,
) -> Result<StatusCode, WebError> {
    state.backups.cancel(user.id, token).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmRequest {
    token: String,
}

async fn confirm(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    WebJson(request): WebJson<ConfirmRequest>,
) -> Result<(StatusCode, Json<Value>), WebError> {
    state.backups.confirm(user.id, request.token).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"restarting": true}))))
}

impl From<BackupError> for WebError {
    fn from(error: BackupError) -> Self {
        match error {
            BackupError::BadRequest(message) => Self::new(ErrorCode::BadRequest, message),
            BackupError::BadPassphrase => Self::with_status(
                StatusCode::BAD_REQUEST,
                ErrorCode::from("bad_passphrase"),
                "备份需要正确的下载口令，或文件已被篡改或截断",
            ),
            BackupError::UnsupportedVersion => Self::with_status(
                StatusCode::BAD_REQUEST,
                ErrorCode::from("unsupported_version"),
                "备份的数据结构版本高于当前宿主，请先升级宿主",
            ),
            BackupError::KeyMismatch(message) => {
                tracing::warn!(reason = %message, "备份密钥校验失败");
                Self::with_status(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::from("key_mismatch"),
                    message,
                )
            }
            BackupError::Invalid(message) => {
                tracing::warn!(reason = %message, "备份内容校验失败");
                Self::with_status(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::from("invalid_backup"),
                    message,
                )
            }
            BackupError::Busy => Self::with_status(
                StatusCode::CONFLICT,
                ErrorCode::Busy,
                "已有备份或恢复操作正在进行，请稍后重试",
            ),
            BackupError::NotFound => {
                Self::new(ErrorCode::NotFound, "备份文件或临时令牌不存在或已过期")
            }
            BackupError::Internal(error) => {
                tracing::error!(error = %error, "备份操作内部失败");
                Self::with_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    "备份操作失败，请检查宿主日志",
                )
            }
        }
    }
}
