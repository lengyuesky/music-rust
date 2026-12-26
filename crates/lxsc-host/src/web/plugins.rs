//! 插件管理 Web 边界：Cookie 权限、秘密脱敏与统一错误，包/进程逻辑交给共享服务。

use std::collections::BTreeMap;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Path, Request, State},
    http::{StatusCode, request::Parts},
    routing::{delete, get, post, put},
};
use lxsc_proto::{
    ErrorCode, FieldSpec, FieldType, Manifest, PlatformManifest, PluginKind, ServiceManifest,
    Settings, SourceManifest, validate_plugin_id, validate_segment,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AdminUser, LoggedInUser, WebError,
    extract::{WebJson, WebQuery},
};
use crate::{
    AppState,
    db::PluginRecord,
    outbound::OutboundError,
    plugins::{
        client::CallError,
        store::{IndexInstall, StoreError, UPLOAD_MAX_BYTES, deserialize_if_present},
        supervisor::PluginState,
    },
    router::{RESERVED_PREFIXES, matches_prefix},
    secret::redact_fields,
};

#[cfg(test)]
#[path = "plugins_tests.rs"]
mod tests;

pub(super) const UPLOAD_PATH: &str = "/plugins/install/upload/preview";

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/plugins", get(list))
        .route("/plugins/services", get(services))
        .route("/plugins/index", get(index))
        .route("/plugins/install/index", post(install_index))
        .route("/plugins/install/url/preview", post(preview_url))
        .route(
            UPLOAD_PATH,
            post(preview_upload).layer(DefaultBodyLimit::max(UPLOAD_MAX_BYTES)),
        )
        .route("/plugins/install/confirm", post(confirm))
        .route("/plugins/install/staging/{token}", delete(cancel))
        .route("/plugins/{id}", get(detail).delete(uninstall))
        // index/services 也是合法插件 id；显式别名避免被同名静态路由遮蔽。
        .route("/plugins/installed/{id}", get(detail).delete(uninstall))
        .route("/plugins/{id}/enable", post(enable))
        .route("/plugins/{id}/disable", post(disable))
        .route("/plugins/{id}/restart", post(restart))
        .route("/plugins/{id}/mount", put(mount))
        .route("/plugins/{id}/settings", put(settings))
}

/// 仅此已登记上传路径允许非 JSON 二进制正文；同源检查仍由总路由先完成。
pub(super) fn accepts_upload(parts: &Parts, media_type: &str) -> bool {
    parts.method == http::Method::POST
        && matches!(
            parts.uri.path(),
            UPLOAD_PATH | "/web/api/plugins/install/upload/preview"
        )
        && matches!(media_type, "application/octet-stream" | "application/gzip")
}

pub(crate) struct PluginId(pub(crate) String);
impl FromRequestParts<AppState> for PluginId {
    type Rejection = WebError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, WebError> {
        let Path(id) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| WebError::new(ErrorCode::BadRequest, "插件 id 格式无效"))?;
        if !validate_plugin_id(&id) {
            return Err(WebError::new(
                ErrorCode::BadRequest,
                "插件 id 格式无效或为保留字",
            ));
        }
        Ok(Self(id))
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PluginView {
    id: String,
    name: String,
    version: String,
    kind: PluginKind,
    protocol: Option<u32>,
    description: String,
    homepage: Option<String>,
    entry: BTreeMap<String, String>,
    settings_schema: Vec<FieldSpec>,
    settings: Settings,
    source: Option<SourceManifest>,
    platform: Option<PlatformManifest>,
    service: Option<ServiceManifest>,
    enabled: bool,
    segment: Option<String>,
    root_mount: bool,
    state: &'static str,
    pid: Option<u32>,
    last_error: Option<&'static str>,
    fault: bool,
    manifest_missing: bool,
    origin: String,
    origin_url: Option<String>,
    installed_at: i64,
    updated_at: i64,
}

fn state_name(state: PluginState) -> &'static str {
    match state {
        PluginState::Disabled => "disabled",
        PluginState::Starting => "starting",
        PluginState::Ready => "ready",
        PluginState::Backoff => "backoff",
        PluginState::Fault => "fault",
        PluginState::Stopping => "stopping",
        PluginState::Removed => "removed",
    }
}

fn redact_schema(fields: &mut [FieldSpec]) {
    for field in fields {
        if field.field_type == FieldType::Secret {
            field.default = Value::Null;
        }
    }
}

fn public_manifest(mut manifest: Manifest) -> Manifest {
    redact_schema(&mut manifest.settings);
    if let Some(source) = &mut manifest.source {
        redact_schema(&mut source.instance.fields);
    }
    manifest
}

async fn view(state: &AppState, record: PluginRecord) -> Result<PluginView, WebError> {
    let manifest = match state.supervisor.manifest(&record.id) {
        Some(manifest) => Some(manifest),
        None => state.plugin_store.disk_manifest(&record).await?,
    };
    let settings = match &manifest {
        Some(manifest) => {
            redact_fields(&manifest.settings, &record.settings).map_err(WebError::database)?
        }
        None => Settings::new(),
    };
    let manifest = manifest.map(public_manifest);
    let status = state.supervisor.status(&record.id);
    let fault = state
        .db
        .plugin_fault(&record.id)
        .await
        .map_err(WebError::database)?
        .is_some();
    let plugin_state = if fault {
        PluginState::Fault
    } else {
        status.as_ref().map_or(
            if record.enabled {
                PluginState::Fault
            } else {
                PluginState::Disabled
            },
            |status| status.state,
        )
    };
    // 插件返回的自由文本可能带密钥/签名 URL，不向浏览器反射；细节留在宿主日志。
    let last_error = if plugin_state == PluginState::Fault {
        Some("插件故障或清单不可加载，请查看宿主日志；手动重启或重装可解除故障")
    } else if status
        .as_ref()
        .is_some_and(|status| status.last_error.is_some())
    {
        Some("插件暂时未就绪，可能发生进程退出或挂载/平台冲突，请查看宿主日志")
    } else {
        None
    };
    Ok(PluginView {
        name: manifest
            .as_ref()
            .map_or_else(|| record.id.clone(), |manifest| manifest.name.clone()),
        protocol: manifest.as_ref().map(|manifest| manifest.protocol),
        description: manifest
            .as_ref()
            .map_or_else(String::new, |manifest| manifest.description.clone()),
        homepage: manifest
            .as_ref()
            .and_then(|manifest| manifest.homepage.clone()),
        entry: manifest
            .as_ref()
            .map_or_else(BTreeMap::new, |manifest| manifest.entry.clone()),
        settings_schema: manifest
            .as_ref()
            .map_or_else(Vec::new, |manifest| manifest.settings.clone()),
        settings,
        source: manifest
            .as_ref()
            .and_then(|manifest| manifest.source.clone()),
        platform: manifest
            .as_ref()
            .and_then(|manifest| manifest.platform.clone()),
        service: manifest
            .as_ref()
            .and_then(|manifest| manifest.service.clone()),
        manifest_missing: manifest.is_none(),
        id: record.id,
        version: record.version,
        kind: record.kind,
        enabled: record.enabled,
        segment: record.segment,
        root_mount: record.root_mount,
        state: state_name(plugin_state),
        pid: status.and_then(|status| status.pid),
        last_error,
        fault: plugin_state == PluginState::Fault,
        origin: record.origin,
        origin_url: record.origin_url,
        installed_at: record.installed_at,
        updated_at: record.updated_at,
    })
}

async fn current_view(state: &AppState, id: &str) -> Result<PluginView, WebError> {
    let record = state
        .db
        .plugin(id)
        .await
        .map_err(WebError::database)?
        .ok_or_else(|| WebError::new(ErrorCode::NotFound, "插件未安装"))?;
    view(state, record).await
}

pub(crate) async fn list(
    State(state): State<AppState>,
    _: AdminUser,
) -> Result<Json<Value>, WebError> {
    let records = state.db.plugins().await.map_err(WebError::database)?;
    let mut items = Vec::with_capacity(records.len());
    for record in records {
        let _guard = state.plugin_store.lock_plugin(&record.id).await?;
        if let Some(record) = state
            .db
            .plugin(&record.id)
            .await
            .map_err(WebError::database)?
        {
            items.push(view(&state, record).await?);
        }
    }
    Ok(Json(
        serde_json::json!({"installedCount": items.len(), "items": items}),
    ))
}

pub(crate) async fn detail(
    State(state): State<AppState>,
    _: AdminUser,
    PluginId(id): PluginId,
) -> Result<Json<Value>, WebError> {
    let _guard = state.plugin_store.lock_plugin(&id).await?;
    Ok(Json(
        serde_json::json!({"plugin": current_view(&state, &id).await?}),
    ))
}

async fn services(State(state): State<AppState>, _: LoggedInUser) -> Result<Json<Value>, WebError> {
    let installed_count = state.db.plugins().await.map_err(WebError::database)?.len();
    let items: Vec<_> = state.supervisor.list().into_iter().filter(|status| status.enabled && status.kind == PluginKind::Service)
        .filter_map(|status| {
            let manifest = state.supervisor.manifest(&status.id)?;
            let service = manifest.service?;
            Some(serde_json::json!({
                "id": status.id, "name": manifest.name, "label": service.label,
                "segment": status.segment, "rootMount": status.root_mount, "rootPaths": service.root_paths,
                "state": state_name(status.state),
            }))
        }).collect();
    Ok(Json(
        serde_json::json!({"installedCount": installed_count, "items": items}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyRequest {}

pub(crate) async fn control(
    state: &AppState,
    id: &str,
    operation: &str,
) -> Result<Json<Value>, WebError> {
    let _guard = state.plugin_store.lock_plugin(id).await?;
    state.plugin_store.ensure_open()?;
    let status = state
        .supervisor
        .status(id)
        .ok_or_else(|| WebError::new(ErrorCode::NotFound, "插件未加载，请检查清单或重新安装"))?;
    let result = match operation {
        "enable" => state.supervisor.enable(id).await,
        "disable" => state.supervisor.disable(id).await,
        _ => {
            if !status.enabled {
                return Err(WebError::new(
                    ErrorCode::BadRequest,
                    "停用的插件不能重启，请先启用",
                ));
            }
            state.supervisor.restart(id).await
        }
    };
    result.map_err(|error| {
        tracing::warn!(plugin = id, %error, "插件管理操作失败");
        if error.downcast_ref::<rusqlite::Error>().is_some() {
            WebError::database(error)
        } else {
            WebError::new(
                ErrorCode::Conflict,
                "插件启停失败，可能存在挂载/平台冲突或宿主正在退出",
            )
        }
    })?;
    Ok(Json(
        serde_json::json!({"plugin": current_view(state, id).await?}),
    ))
}
async fn enable(
    State(state): State<AppState>,
    _: AdminUser,
    PluginId(id): PluginId,
    WebJson(_): WebJson<EmptyRequest>,
) -> Result<Json<Value>, WebError> {
    control(&state, &id, "enable").await
}
async fn disable(
    State(state): State<AppState>,
    _: AdminUser,
    PluginId(id): PluginId,
    WebJson(_): WebJson<EmptyRequest>,
) -> Result<Json<Value>, WebError> {
    control(&state, &id, "disable").await
}
async fn restart(
    State(state): State<AppState>,
    _: AdminUser,
    PluginId(id): PluginId,
    WebJson(_): WebJson<EmptyRequest>,
) -> Result<Json<Value>, WebError> {
    control(&state, &id, "restart").await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MountRequest {
    segment: String,
    root_mount: bool,
}
async fn mount(
    State(state): State<AppState>,
    _: AdminUser,
    PluginId(id): PluginId,
    WebJson(request): WebJson<MountRequest>,
) -> Result<Json<Value>, WebError> {
    let _guard = state.plugin_store.lock_plugin(&id).await?;
    state.plugin_store.ensure_open()?;
    let manifest = state
        .supervisor
        .manifest(&id)
        .ok_or_else(|| WebError::new(ErrorCode::NotFound, "插件未加载"))?;
    let service = manifest
        .service
        .ok_or_else(|| WebError::new(ErrorCode::BadRequest, "只有服务插件可以设置挂载"))?;
    if !validate_segment(&request.segment) {
        return Err(WebError::new(ErrorCode::BadRequest, "路径段格式无效"));
    }
    let mut paths = vec![format!("/{}", request.segment)];
    if request.root_mount {
        paths.extend(service.root_paths);
    }
    if paths.iter().any(|path| {
        RESERVED_PREFIXES
            .iter()
            .any(|reserved| matches_prefix(path, reserved) || matches_prefix(reserved, path))
    }) {
        return Err(WebError::new(
            ErrorCode::Conflict,
            "插件挂载与宿主保留前缀冲突",
        ));
    }
    state
        .supervisor
        .set_mount(&id, &request.segment, request.root_mount)
        .await
        .map_err(|error| {
            tracing::warn!(plugin = id, %error, "修改插件挂载失败");
            if error.downcast_ref::<rusqlite::Error>().is_some() {
                WebError::database(error)
            } else {
                WebError::new(ErrorCode::Conflict, "挂载与已启用插件冲突或未能保存")
            }
        })?;
    Ok(Json(
        serde_json::json!({"plugin": current_view(&state, &id).await?}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingsRequest {
    settings: Settings,
}
pub(crate) async fn settings(
    State(state): State<AppState>,
    _: AdminUser,
    PluginId(id): PluginId,
    WebJson(request): WebJson<SettingsRequest>,
) -> Result<Json<Value>, WebError> {
    let _guard = state.plugin_store.lock_plugin(&id).await?;
    state.plugin_store.ensure_open()?;
    if state.supervisor.manifest(&id).is_none() {
        return Err(WebError::new(ErrorCode::NotFound, "插件未加载"));
    }
    state
        .supervisor
        .set_settings(&id, request.settings)
        .await
        .map_err(|error| {
            tracing::warn!(plugin = id, %error, "修改插件设置失败");
            if error.downcast_ref::<CallError>().is_some() {
                WebError::new(
                    ErrorCode::Unavailable,
                    "设置已保存，但插件配置下发失败；重启插件后会应用新值",
                )
            } else if error.downcast_ref::<rusqlite::Error>().is_some() {
                WebError::database(error)
            } else {
                WebError::new(
                    ErrorCode::BadRequest,
                    "设置补丁包含未声明字段或不符合字段类型/范围的值",
                )
            }
        })?;
    Ok(Json(
        serde_json::json!({"plugin": current_view(&state, &id).await?}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexQuery {
    url: Option<String>,
    mirror: Option<bool>,
}
pub(crate) async fn index(
    State(state): State<AppState>,
    _: AdminUser,
    WebQuery(query): WebQuery<IndexQuery>,
) -> Result<Json<crate::plugins::store::IndexView>, WebError> {
    Ok(Json(
        state
            .plugin_store
            .index(query.url.as_deref(), query.mirror)
            .await?,
    ))
}
async fn install_index(
    State(state): State<AppState>,
    _: AdminUser,
    WebJson(request): WebJson<IndexInstall>,
) -> Result<(StatusCode, Json<Value>), WebError> {
    let upgrade = request.upgrade;
    let record = state.plugin_store.install_index(request).await?;
    let _guard = state.plugin_store.lock_plugin(&record.id).await?;
    Ok((
        if upgrade {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(serde_json::json!({"plugin": current_view(&state, &record.id).await?})),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UrlRequest {
    url: String,
    #[serde(default)]
    upgrade: bool,
    #[serde(default, deserialize_with = "deserialize_if_present")]
    mirror: Option<bool>,
}
async fn preview_url(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    WebJson(request): WebJson<UrlRequest>,
) -> Result<Json<crate::plugins::store::Preview>, WebError> {
    Ok(Json(
        state
            .plugin_store
            .preview_url(user.id, &request.url, request.upgrade, request.mirror)
            .await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadQuery {
    #[serde(default)]
    upgrade: bool,
}
async fn preview_upload(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    WebQuery(query): WebQuery<UploadQuery>,
    request: Request,
) -> Result<Json<crate::plugins::store::Preview>, WebError> {
    let media_type =
        crate::router::single_header(request.headers(), http::header::CONTENT_TYPE.as_str())
            .ok()
            .flatten()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
    if !media_type.is_some_and(|value| {
        value.eq_ignore_ascii_case("application/octet-stream")
            || value.eq_ignore_ascii_case("application/gzip")
    }) {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "插件上传仅接受 application/octet-stream 或 application/gzip",
        ));
    }
    Ok(Json(
        state
            .plugin_store
            .preview_upload(user.id, query.upgrade, request.into_body())
            .await?,
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfirmRequest {
    confirm_token: String,
}
async fn confirm(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    WebJson(request): WebJson<ConfirmRequest>,
) -> Result<Json<Value>, WebError> {
    let record = state
        .plugin_store
        .confirm(user.id, &request.confirm_token)
        .await?;
    let _guard = state.plugin_store.lock_plugin(&record.id).await?;
    Ok(Json(
        serde_json::json!({"plugin": current_view(&state, &record.id).await?}),
    ))
}
async fn cancel(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    token: Result<Path<String>, axum::extract::rejection::PathRejection>,
) -> Result<StatusCode, WebError> {
    let Path(token) =
        token.map_err(|_| WebError::new(ErrorCode::BadRequest, "暂存令牌格式无效"))?;
    state.plugin_store.cancel(user.id, &token).await?;
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UninstallQuery {
    #[serde(default)]
    clear_storage: bool,
}
async fn uninstall(
    State(state): State<AppState>,
    _: AdminUser,
    PluginId(id): PluginId,
    WebQuery(query): WebQuery<UninstallQuery>,
) -> Result<StatusCode, WebError> {
    state
        .plugin_store
        .uninstall(&id, query.clear_storage)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

impl From<StoreError> for WebError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Invalid(message) => Self::new(ErrorCode::BadRequest, message),
            StoreError::Conflict(message) => Self::new(ErrorCode::Conflict, message),
            StoreError::NotFound(message) => Self::new(ErrorCode::NotFound, message),
            StoreError::Limit(message) => Self::with_status(
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::LimitExceeded,
                message,
            ),
            StoreError::UploadLimit => Self::with_status(
                StatusCode::PAYLOAD_TOO_LARGE,
                ErrorCode::LimitExceeded,
                "插件包上传超过 128 MiB 上限",
            ),
            StoreError::Upstream(message) => Self::new(ErrorCode::Upstream, message),
            StoreError::Timeout => Self::new(ErrorCode::Timeout, "插件下载或上传超过时限"),
            StoreError::Busy => {
                Self::new(ErrorCode::Busy, "插件暂存容量已满，请确认或取消已有暂存包")
            }
            StoreError::Closed => Self::new(ErrorCode::Unavailable, "宿主正在退出"),
            StoreError::Internal(error) => Self::database(error),
            StoreError::RolledBack(message) => Self::new(ErrorCode::Unavailable, message),
            StoreError::Recovery => Self::new(
                ErrorCode::Unavailable,
                "插件操作失败且自动回滚未完成；插件已停止，恢复目录已保留，请查看宿主日志",
            ),
            StoreError::Network(OutboundError::Network(error)) => match error {
                lxsc_outbound::Error::Timeout(_) => {
                    Self::new(ErrorCode::Timeout, "插件安全下载超时")
                }
                lxsc_outbound::Error::BodyTooLarge(_) => Self::with_status(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    ErrorCode::LimitExceeded,
                    "插件安全下载响应体超过上限",
                ),
                lxsc_outbound::Error::PrivateAddress | lxsc_outbound::Error::InvalidRequest(_) => {
                    Self::new(
                        ErrorCode::BadRequest,
                        "插件下载目标未获出站策略许可或 URL 不合法",
                    )
                }
                _ => Self::new(ErrorCode::Upstream, "插件安全下载失败"),
            },
        }
    }
}
