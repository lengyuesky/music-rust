//! 管理员诊断/运维的薄适配，所有业务校验、持久化与进程操作进入已有共享服务。

use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Request, State},
};
use http::StatusCode;
use lxsc_proto::{ErrorCode, Quality, Settings, host::CatalogSearchRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AdminApiUser;
use crate::{
    AppState,
    catalog::public_tracks,
    sources::{CreateInstance, InstancePatch},
    web::{
        self, AdminUser, WebError,
        extract::{PageQuery, WebJson, WebQuery},
        plugins::{IndexQuery, PluginId, SettingsRequest},
        sources::SourceId,
    },
};

/// 有界无参数操作允许无正文或 {}，但不能静默忽略错误 JSON/多余参数。
pub(super) struct EmptyBody;
impl FromRequest<AppState> for EmptyBody {
    type Rejection = WebError;
    async fn from_request(request: Request, state: &AppState) -> Result<Self, WebError> {
        let bytes = Bytes::from_request(request, state).await.map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                WebError::with_status(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    ErrorCode::LimitExceeded,
                    "请求体超出上限",
                )
            } else {
                WebError::new(ErrorCode::BadRequest, "请求体无效")
            }
        })?;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct EmptyRequest {}
        if !bytes.is_empty() {
            serde_json::from_slice::<EmptyRequest>(&bytes).map_err(|_| {
                WebError::new(
                    ErrorCode::BadRequest,
                    "无参数操作只接受无正文或空 JSON 对象 {}",
                )
            })?;
        }
        Ok(Self)
    }
}

/// 复用领域脱敏后的视图，并额外移除 URL 的鉴权信息、查询值与片段。
/// 不对秘密字段解密，也不序列化内部 Db/Config/PluginRecord。
pub(super) fn safe_json(value: impl Serialize) -> Result<Json<Value>, WebError> {
    let mut value =
        serde_json::to_value(value).map_err(|error| WebError::database(error.into()))?;
    redact_urls(&mut value);
    Ok(Json(value))
}
fn redact_urls(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(redact_urls),
        Value::Object(object) => object.values_mut().for_each(redact_urls),
        Value::String(text) => {
            if let Ok(mut url) = url::Url::parse(text)
                && matches!(url.scheme(), "http" | "https")
            {
                let _ = url.set_username("");
                let _ = url.set_password(None);
                url.set_query(None);
                url.set_fragment(None);
                *text = url.into();
            }
        }
        _ => {}
    }
}

pub(super) async fn plugins(
    State(state): State<AppState>,
    AdminApiUser(user): AdminApiUser,
) -> Result<Json<Value>, WebError> {
    safe_json(web::plugins::list(State(state), AdminUser(user)).await?.0)
}
pub(super) async fn plugin(
    State(state): State<AppState>,
    AdminApiUser(user): AdminApiUser,
    id: PluginId,
) -> Result<Json<Value>, WebError> {
    safe_json(
        web::plugins::detail(State(state), AdminUser(user), id)
            .await?
            .0,
    )
}
pub(super) async fn plugin_index(
    State(state): State<AppState>,
    AdminApiUser(user): AdminApiUser,
    query: WebQuery<IndexQuery>,
) -> Result<Json<Value>, WebError> {
    safe_json(
        web::plugins::index(State(state), AdminUser(user), query)
            .await?
            .0,
    )
}
pub(super) async fn plugin_settings(
    State(state): State<AppState>,
    AdminApiUser(user): AdminApiUser,
    id: PluginId,
    body: WebJson<SettingsRequest>,
) -> Result<Json<Value>, WebError> {
    safe_json(
        web::plugins::settings(State(state), AdminUser(user), id, body)
            .await?
            .0,
    )
}
pub(super) async fn enable(
    State(state): State<AppState>,
    _: AdminApiUser,
    PluginId(id): PluginId,
    _: EmptyBody,
) -> Result<Json<Value>, WebError> {
    safe_json(web::plugins::control(&state, &id, "enable").await?.0)
}
pub(super) async fn disable(
    State(state): State<AppState>,
    _: AdminApiUser,
    PluginId(id): PluginId,
    _: EmptyBody,
) -> Result<Json<Value>, WebError> {
    safe_json(web::plugins::control(&state, &id, "disable").await?.0)
}
pub(super) async fn restart(
    State(state): State<AppState>,
    _: AdminApiUser,
    PluginId(id): PluginId,
    _: EmptyBody,
) -> Result<Json<Value>, WebError> {
    safe_json(web::plugins::control(&state, &id, "restart").await?.0)
}

pub(super) async fn sources(
    State(state): State<AppState>,
    _: AdminApiUser,
) -> Result<Json<Value>, WebError> {
    safe_json(json!({"items": state.sources.list()?}))
}
pub(super) async fn create_instance(
    State(state): State<AppState>,
    _: AdminApiUser,
    WebJson(input): WebJson<CreateInstance>,
) -> Result<Json<Value>, WebError> {
    safe_json(state.sources.create(input).await?)
}
pub(super) async fn instance(
    State(state): State<AppState>,
    _: AdminApiUser,
    SourceId(id): SourceId,
) -> Result<Json<Value>, WebError> {
    let mut view = serde_json::to_value(state.sources.view(&id)?)
        .map_err(|error| WebError::database(error.into()))?;
    view["schedule"] = json!(state.sources.schedule(&id)?);
    safe_json(view)
}
pub(super) async fn edit_instance(
    State(state): State<AppState>,
    _: AdminApiUser,
    SourceId(id): SourceId,
    WebJson(patch): WebJson<InstancePatch>,
) -> Result<Json<Value>, WebError> {
    safe_json(state.sources.update(&id, patch).await?)
}
pub(super) async fn delete_instance(
    State(state): State<AppState>,
    _: AdminApiUser,
    SourceId(id): SourceId,
) -> Result<Json<Value>, WebError> {
    state.sources.delete(&id).await?;
    Ok(Json(json!({})))
}
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Window {
    hours: u32,
}
impl Default for Window {
    fn default() -> Self {
        Self { hours: 1 }
    }
}
pub(super) async fn statistics(
    State(state): State<AppState>,
    _: AdminApiUser,
    SourceId(id): SourceId,
    WebQuery(window): WebQuery<Window>,
) -> Result<Json<Value>, WebError> {
    if !matches!(window.hours, 1 | 24) {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "统计窗口只能使用 hours=1 或 hours=24",
        ));
    }
    safe_json(state.sources.call_statistics(&id, window.hours)?)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TestRequest {
    track_id: String,
    quality: Option<Quality>,
}
pub(super) async fn test_instance(
    State(state): State<AppState>,
    AdminApiUser(user): AdminApiUser,
    SourceId(id): SourceId,
    WebJson(body): WebJson<TestRequest>,
) -> Result<Json<Value>, WebError> {
    if body.track_id.trim().is_empty() || body.track_id.len() > 256 {
        return Err(WebError::new(ErrorCode::BadRequest, "曲目 ID 格式无效"));
    }
    safe_json(
        state
            .playback
            .test_source(user.id, &id, &body.track_id, body.quality)
            .await?,
    )
}
pub(super) async fn reset(
    State(state): State<AppState>,
    _: AdminApiUser,
    SourceId(id): SourceId,
    _: EmptyBody,
) -> Result<Json<Value>, WebError> {
    state.sources.reset_schedule(&id).await?;
    Ok(Json(json!({})))
}
pub(super) async fn check_update(
    State(state): State<AppState>,
    _: AdminApiUser,
    SourceId(id): SourceId,
    _: EmptyBody,
) -> Result<Json<Value>, WebError> {
    safe_json(state.sources.check_update(&id).await?)
}

pub(super) async fn settings(
    State(state): State<AppState>,
    _: AdminApiUser,
) -> Result<Json<Value>, WebError> {
    safe_json(web::settings::view(&state))
}
pub(super) async fn edit_settings(
    State(state): State<AppState>,
    _: AdminApiUser,
    WebJson(patch): WebJson<Settings>,
) -> Result<Json<Value>, WebError> {
    state.settings.update(patch).await?;
    safe_json(web::settings::view(&state))
}
pub(super) async fn db_metrics(
    State(state): State<AppState>,
    _: AdminApiUser,
) -> Json<crate::db::DbMetricsSnapshot> {
    Json(state.db.metrics())
}
pub(super) async fn now_playing(
    State(state): State<AppState>,
    _: AdminApiUser,
    page: PageQuery,
) -> Result<Json<Value>, WebError> {
    safe_json(web::library::page(state.stats.now_playing().await?, &page))
}
pub(super) async fn users(
    State(state): State<AppState>,
    _: AdminApiUser,
    page: PageQuery,
) -> Result<Json<Value>, WebError> {
    let (items, total) = state
        .db
        .users_page(page.limit, page.offset())
        .await
        .map_err(WebError::database)?;
    // 只公开用户资料，连内部 credentialVersion 也不输出。
    let items = items
        .into_iter()
        .map(|user| {
            json!({
                "id": user.id, "name": user.name, "isAdmin": user.is_admin,
                "quality": user.quality, "createdAt": user.created_at,
            })
        })
        .collect();
    safe_json(page.response(items, total))
}
pub(super) async fn backups(
    State(state): State<AppState>,
    _: AdminApiUser,
) -> Result<Json<Value>, WebError> {
    let mut view = state.backups.view().await?;
    if !view.settings.s3.access_key_id.is_empty() {
        view.settings.s3.access_key_id = "[已配置]".into();
    }
    safe_json(view)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchQuery {
    q: String,
    platform: Option<String>,
    limit: Option<u32>,
}
pub(super) async fn search(
    State(state): State<AppState>,
    _: AdminApiUser,
    WebQuery(query): WebQuery<SearchQuery>,
) -> Result<Json<Value>, WebError> {
    let limit = query.limit.unwrap_or(20);
    if query.q.trim().is_empty() || query.q.len() > 1000 || !(1..=100).contains(&limit) {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "q 不能为空且不能超过 1000 字节，limit 须为 1–100",
        ));
    }
    let mut result = state
        .catalog
        .search_tracks(CatalogSearchRequest {
            query: query.q,
            platforms: query.platform.map(|platform| vec![platform]),
            page: 1,
            limit,
        })
        .await?;
    result.items = public_tracks(result.items);
    safe_json(result)
}
