//! 综合诊断只读取服务事实：一次返回插件、实例、调度、数据库与近期播放事件。

use axum::{Json, extract::State};
use lxsc_proto::ErrorCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AdminApiUser, operations::safe_json, playback};
use crate::{
    AppState,
    db::now_ms,
    web::{self, AdminUser, WebError, extract::WebQuery},
};

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Query {
    log_limit: u32,
    only_failed: bool,
}
impl Default for Query {
    fn default() -> Self {
        Self {
            log_limit: 20,
            only_failed: true,
        }
    }
}

pub(super) async fn read(
    State(state): State<AppState>,
    AdminApiUser(user): AdminApiUser,
    WebQuery(query): WebQuery<Query>,
) -> Result<Json<Value>, WebError> {
    if !(1..=100).contains(&query.log_limit) {
        return Err(WebError::new(ErrorCode::BadRequest, "logLimit 须为 1–100"));
    }
    let now = now_ms();
    let Json(plugins) = web::plugins::list(State(state.clone()), AdminUser(user)).await?;
    let plugins = plugins["items"]
        .as_array()
        .expect("插件列表视图包含 items 数组");
    let plugin_issues: Vec<_> = plugins.iter().filter(|plugin| plugin["fault"] == true || plugin["manifestMissing"] == true)
        .map(|plugin| json!({
            "id": plugin["id"], "name": plugin["name"], "kind": plugin["kind"], "state": plugin["state"],
            "fault": plugin["fault"], "manifestMissing": plugin["manifestMissing"], "lastError": plugin["lastError"],
        })).collect();
    // 从持久化实例事实取摘要，清单缺失/插件未加载的实例也不会从诊断中消失。
    // 绝不序列化 SourceInstance（含加密字段与主体），仅选取非敏感状态字段。
    let instances = state
        .db
        .source_instances()
        .await
        .map_err(WebError::database)?;
    let mut instance_issues = Vec::new();
    let mut schedule_issues = Vec::new();
    let mut cooling = 0usize;
    for instance in &instances {
        if instance.state != "ready" || instance.error.is_some() || instance.update_error.is_some()
        {
            instance_issues.push(json!({
                "id": instance.id, "pluginId": instance.plugin_id, "name": instance.name,
                "enabled": instance.enabled, "state": instance.state,
                "error": instance.error.as_ref().map(|_| "实例异常，请检查配置、插件状态与宿主日志"),
                "updateError": instance.update_error.as_ref().map(|_| "远程更新失败，请检查网络与脚本地址"),
            }));
        }
        let schedule = match state.sources.schedule(&instance.id) {
            Ok(schedule) => schedule,
            // 并发删除或新建时两个只读快照可能有短暂差异，不使整份诊断失败。
            Err(error) if error.0.code == ErrorCode::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for item in schedule {
            if item.cooling_until > now || item.retry_until > now {
                cooling += 1;
            }
            if item.consecutive_failures > 0 || item.cooling_until > now || item.retry_until > now {
                let mut value =
                    serde_json::to_value(item).map_err(|error| WebError::database(error.into()))?;
                value["instanceId"] = json!(instance.id);
                value["pluginId"] = json!(instance.plugin_id);
                value["name"] = json!(instance.name);
                schedule_issues.push(value);
            }
        }
    }
    let settings = state.settings.snapshot();
    safe_json(json!({
        "host": {
            "version": env!("CARGO_PKG_VERSION"), "nowMs": now, "db": state.db.metrics(),
            "nowPlayingCount": state.stats.now_playing().await?.len(),
        },
        "summary": {
            "plugins": {
                "total": plugins.len(),
                "ready": plugins.iter().filter(|plugin| plugin["state"] == "ready").count(),
                "disabled": plugins.iter().filter(|plugin| plugin["state"] == "disabled").count(),
                "fault": plugins.iter().filter(|plugin| plugin["fault"] == true).count(),
            },
            "sources": {
                "plugins": plugins.iter().filter(|plugin| plugin["kind"] == "source").count(),
                "totalInstances": instances.len(),
                "readyInstances": instances.iter().filter(|instance| instance.state == "ready" && instance.error.is_none() && instance.update_error.is_none()).count(),
                "abnormalInstances": instance_issues.len(), "coolingSchedules": cooling,
            },
        },
        "issues": {"plugins": plugin_issues, "instances": instance_issues, "schedules": schedule_issues},
        "settings": {
            "streamMode": settings.stream_mode, "sourceSelection": settings.source_selection,
            "sourceConcurrency": settings.source_concurrency, "defaultQuality": settings.default_quality,
            "urlCacheTTL": settings.url_cache_ttl, "searchCacheTTL": settings.search_cache_ttl,
            "searchSources": settings.search_sources, "boardSources": settings.board_sources,
            "showBoards": settings.show_boards,
            "networkMaxConcurrent": settings.network_max_concurrent, "networkTimeoutMs": settings.network_timeout_ms,
            "networkMaxBodyBytes": settings.network_max_body_bytes, "networkAllowPrivate": settings.network_allow_private,
        },
        "recentPlaybackLogs": playback::recent(&state, query.log_limit, query.only_failed, now).await?,
    }))
}
