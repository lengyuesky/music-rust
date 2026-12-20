//! 可机器读取的完整接口能力清单，作为 AI 的第一入口。

use axum::Json;
use serde::Serialize;
use serde_json::{Value, json};

use super::AdminApiUser;

#[derive(Serialize)]
struct Endpoint {
    method: &'static str,
    path: String,
    category: &'static str,
    summary: &'static str,
    query: Value,
    body: Value,
}

fn endpoints() -> Vec<Endpoint> {
    let definitions = [
        ("GET", "", "能力自发现与当前管理员", json!({}), Value::Null),
        (
            "GET",
            "/capabilities",
            "能力清单别名",
            json!({}),
            Value::Null,
        ),
        (
            "GET",
            "/diagnostics",
            "综合诊断快照、问题与近期日志事件",
            json!({"logLimit": "1–100，默认 20", "onlyFailed": "默认 true；failed/interrupted"}),
            Value::Null,
        ),
        (
            "GET",
            "/plugins",
            "已安装插件与脱敏配置",
            json!({}),
            Value::Null,
        ),
        ("GET", "/plugins/{id}", "插件详情", json!({}), Value::Null),
        (
            "GET",
            "/plugins/index",
            "插件索引与升级状态",
            json!({"url": "可选索引 HTTP(S) 地址", "mirror": "默认 false"}),
            Value::Null,
        ),
        (
            "POST",
            "/plugins/{id}/enable",
            "启用插件",
            json!({}),
            json!({}),
        ),
        (
            "POST",
            "/plugins/{id}/disable",
            "停用插件",
            json!({}),
            json!({}),
        ),
        (
            "POST",
            "/plugins/{id}/restart",
            "重启已启用的插件",
            json!({}),
            json!({}),
        ),
        (
            "PATCH",
            "/plugins/{id}/settings",
            "校验并保存插件设置，返回脱敏视图",
            json!({}),
            json!({"settings": {"<清单字段名>": "<值；null 清除覆盖>"}}),
        ),
        (
            "GET",
            "/sources",
            "音源插件及其实例",
            json!({}),
            Value::Null,
        ),
        (
            "POST",
            "/sources/instances",
            "创建音源实例，遵循 CreateInstance；返回脱敏视图",
            json!({}),
            json!({"pluginId": "meting", "name": "示例音源", "enabled": true, "fields": {}, "role": "normal", "tier": 1, "autoUpdate": false}),
        ),
        (
            "GET",
            "/sources/instances/{id}",
            "实例详情与调度状态",
            json!({}),
            Value::Null,
        ),
        (
            "GET",
            "/sources/instances/{id}/statistics",
            "调用统计与最近调用",
            json!({"hours": "1 或 24，默认 1"}),
            Value::Null,
        ),
        (
            "PATCH",
            "/sources/instances/{id}",
            "修改实例，遵循 InstancePatch；省略字段不改",
            json!({}),
            json!({"name": "测试音源", "enabled": true, "fields": {}, "role": "normal", "tier": 1, "autoUpdate": false}),
        ),
        (
            "POST",
            "/sources/instances/{id}/test",
            "使用真实 trackId 实测指定实例取链",
            json!({}),
            json!({"trackId": "<搜索返回的 trackId>", "quality": "320k"}),
        ),
        (
            "POST",
            "/sources/instances/{id}/reset-schedule",
            "清除调度冷却与惩罚",
            json!({}),
            json!({}),
        ),
        (
            "POST",
            "/sources/instances/{id}/check-update",
            "检查远程脚本更新",
            json!({}),
            json!({}),
        ),
        (
            "DELETE",
            "/sources/instances/{id}",
            "删除音源实例",
            json!({}),
            Value::Null,
        ),
        (
            "GET",
            "/playback/logs",
            "分页查询全站播放日志",
            json!({"page": "默认 1", "limit": "1–200，默认 50", "outcome": "可选：preparing/prepared/success/failed/interrupted", "trackId": "可选：原始或解析后的曲目 ID", "instanceId": "可选：最终实例或事件涉及的实例"}),
            Value::Null,
        ),
        (
            "GET",
            "/playback/logs/{id}",
            "单条日志及完整 events",
            json!({}),
            Value::Null,
        ),
        (
            "GET",
            "/catalog/search",
            "搜索真实曲目以便测试音源",
            json!({"q": "必填关键词", "platform": "可选单个平台", "limit": "1–100，默认 20"}),
            Value::Null,
        ),
        (
            "GET",
            "/settings",
            "运行时设置与可用平台",
            json!({}),
            Value::Null,
        ),
        (
            "PATCH",
            "/settings",
            "全量校验后持久化设置并下发",
            json!({}),
            json!({"streamMode": "proxy", "sourceConcurrency": 3}),
        ),
        (
            "GET",
            "/stats/db",
            "SQLite 主库与缓存库指标",
            json!({}),
            Value::Null,
        ),
        (
            "GET",
            "/stats/now-playing",
            "分页查询全站正在播放列表",
            json!({"page": "默认 1", "limit": "1–200，默认 50"}),
            Value::Null,
        ),
        (
            "GET",
            "/users",
            "分页查询用户，不含凭据或口令",
            json!({"page": "默认 1", "limit": "1–200，默认 50"}),
            Value::Null,
        ),
        (
            "GET",
            "/backups",
            "备份概览、远端健康与自动备份/恢复错误",
            json!({}),
            Value::Null,
        ),
    ];
    definitions
        .into_iter()
        .map(|(method, suffix, summary, query, body)| Endpoint {
            method,
            path: format!("/api/admin{suffix}"),
            category: if method == "GET" {
                "diagnostics"
            } else {
                "operations"
            },
            summary,
            query,
            body,
        })
        .collect()
}

pub(super) async fn read(AdminApiUser(user): AdminApiUser) -> Json<Value> {
    Json(json!({
        "apiVersion": "1", "basePath": "/api/admin", "hostVersion": env!("CARGO_PKG_VERSION"),
        "authentication": {
            "scheme": "Bearer", "header": "Authorization: Bearer <API_KEY>", "adminOnly": true,
            "description": "使用管理员本人创建的用户 API key；不接受 Cookie、查询串密钥或插件凭据；权限实时校验",
            "parameterlessPost": "允许无正文或空 JSON 对象 {}；其余写接口需要 application/json",
            "bodyLimitBytes": 2 * 1024 * 1024,
        },
        "admin": {"id": user.id, "name": user.name, "isAdmin": user.is_admin},
        "endpoints": endpoints(),
    }))
}
