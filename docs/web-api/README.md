# `/web/api` 全局约定

本目录是网页前端十一个领域的接口契约。路径统一以 `/web/api` 开头；字段名为小驼峰，除明确注明的二进制上传/下载外，正文和响应是 UTF-8 JSON。时间戳统一为 Unix 毫秒。

AI / 自动化排查与运维请使用独立的 [管理员 API `/api/admin`](../admin-api.md)：仅接受管理员本人 API key 的 Bearer 认证，不接受 Cookie。它不改变本目录接口的 Cookie-only 与同源 CSRF 约束，管理员 API key 也不能访问 `/web/api`。

- [认证与会话](auth.md)
- [用户与 API key](users.md)
- [运行时设置](settings.md)
- [插件管理与客户端接入信息](plugins.md)
- [音源实例、更新与调用统计](sources.md)
- [网页取流与播放诊断](stream.md)
- [曲库、搜索、榜单与歌词](catalog.md)
- [封面交付](cover.md)
- [用户资料库、导入与订阅](library.md)
- [播放上报与听歌统计](stats.md)
- [数据备份与网页恢复](backups.md)

## 会话与权限

网页只使用 Cookie `lxsc_session`，不接受 API key、Bearer、查询参数或正文中的用户 ID 来冒充登录身份。登录响应设置 `Path=/; HttpOnly; SameSite=Lax; Max-Age=604800`，不设置 Domain。`Secure` 根据本次请求是否经 HTTPS 决定：宿主直接监听 TCP，只有来自已配置可信代理的 `X-Forwarded-Proto: https` 才代表 HTTPS，客户端自行提交转发头不能开启它。

会话保存在宿主内存中，重启即失效；固定有效期七天，不随请求续期。每用户最多十个会话、全局最多 4096 个，超出时淘汰最早的会话。每个请求重新读取用户的角色、音质和 `credentialVersion`；改口令或删除用户使全部既有会话失效，管理员降级在下一次请求即时生效。登出只撤销当前会话。

除登录和幂等登出外，接口至少要求已登录。管理接口额外要求管理员：未登录为 `401 unauthorized`，已登录但不是管理员为 `403 forbidden`。前端请求应携带同源 Cookie，例如 `fetch(url, { credentials: 'same-origin', ... })`。

`User` 的公共形状为：

```json
{
  "id": 1,
  "name": "admin",
  "isAdmin": true,
  "quality": "320k",
  "createdAt": 1700000000000,
  "credentialVersion": "不透明版本串"
}
```

任何响应都不包含用户口令明文、密文或口令摘要。

## CSRF 与正文

所有已注册写接口（除 GET、HEAD、OPTIONS 之外的方法）统一保护，包括登录和登出：

1. `Origin` 存在时只能有一个，必须与本次请求的 `scheme://Host[:port]` 相同；不采信 `X-Forwarded-Host`。
2. `Sec-Fetch-Site` 存在且非空时只能为 `same-origin`；`same-site`、`cross-site`、`none` 均拒绝。
3. 必须带 `Content-Type: application/json`，允许 charset 参数；不接受简单表单提交。DELETE 无需正文，但仍需此请求头。例外仅有 `POST /plugins/install/upload/preview` 的插件包上传（可用 `application/gzip` 或 `application/octet-stream`），以及 `POST /backups/restore/upload` 的备份上传（仅用 `application/octet-stream`）；两者均为原始二进制正文，同源检查仍然执行，不放宽其他接口。
4. 不返回跨源 CORS 授权。不带 Origin/Fetch Metadata 的非浏览器客户端可以使用 JSON 和会话 Cookie 调用。

不使用另一个 CSRF token。禁止跨源请求的机器错误码为 `forbidden`，错误正文/请求头格式为 `bad_request`。

默认正文上限 2 MiB；登录 1 MiB；改自己的口令和管理员重置口令为 16 KiB；插件包上传预检路由为 128 MiB，备份恢复上传路由为 1 GiB。超出返回 HTTP 413、`limit_exceeded`。需要 JSON 的接口必须提交一个完整 JSON 对象，不接受 `null` 或多个连续对象。H1 的用户/认证请求拒绝未知字段；运行时设置补丁拒绝未登记的键。登录、自己改密、管理员重置口令不接受查询串，凭据只能放在 JSON 正文中。

已注册接口响应统一设置 `Cache-Control: no-store`、`Pragma: no-cache`、`Referrer-Policy: no-referrer`、`X-Content-Type-Options: nosniff`。

## 错误

```json
{
  "error": {
    "code": "rate_limited",
    "message": "认证尝试过多，请稍后重试",
    "retryAfterMs": 30000
  }
}
```

`code` 是稳定的机器标识，`message` 只用于展示。`retryAfterMs` 可选，限频时必带，并设置向上取整到秒的 `Retry-After` 响应头。响应不会暴露数据库内部错误或凭据。

| HTTP | code | 含义 |
|---|---|---|
| 400 | `bad_request` | 正文、路径、分页或设置不合法 |
| 401 | `unauthorized` | 未登录、会话失效 |
| 401 | `wrong_credentials` | 登录凭据不正确；改自己口令时可为 400 |
| 403 | `forbidden` | 非管理员或 CSRF 校验失败 |
| 404 | `not_found` | 用户或本人所属 API key 不存在 |
| 409 | `conflict` | 用户名重复、最后管理员保护、并发改密冲突 |
| 409 | `busy` | 已有备份或恢复操作正在进行 |
| 413 | `limit_exceeded` | 正文超出上限 |
| 429 | `rate_limited` | 认证失败预算已耗尽 |
| 500 | `internal` | 数据或内部服务操作失败 |
| 503 | `unavailable` | 宿主正在退出，或设置已保存但部分插件配置下发失败；后者重启插件会应用已保存值 |

备份恢复另有 `bad_passphrase`、`unsupported_version`、`key_mismatch`、`invalid_backup` 等稳定错误码，含义与 HTTP 状态见 [备份领域](backups.md)。

已注册路径的方法不匹配时是 HTTP 405、`bad_request`。未知 `/web/api/*` 返回 HTTP 404、JSON `not_found`，不会回落到 SPA HTML；`/web` 跳转到 `/web/`，后者交付已嵌入宿主的单页应用。无扩展名的网页路由可回落 SPA；不存在的静态资源返回 404。静态资源缓存规则见 [宿主设计](../host-design.md) 的 `/web` 章节。

## 分页

列表使用 `?page=1&limit=50`：`page` 从 1 开始，默认 1；`limit` 默认 50，范围 1–200。非法整数、越界或零页返回 `400 bad_request`，不静默截断。

```json
{ "items": [], "total": 0, "hasMore": false }
```

`total` 是总条数，未知时为 `null`。本包用户和 API key 列表始终提供准确总数；请求超出末页时返回空列表和 `hasMore: false`。用户按 ID 升序，API key 按创建时间倒序、ID 倒序。路径中的用户和密钥 ID 都是正整数。

## 后端领域接入

领域路由返回 `Router<AppState>`、注册相对路径，再合入 `web/mod.rs`。处理函数声明 `LoggedInUser` 或 `AdminUser` 参数即可完成相应权限校验；总路由的 `route_layer` 自动覆盖新增已注册接口的 CSRF 和安全响应头，不能另建状态或绕过它挂载写接口。

JSON 用 `web::extract::WebJson<T>`，正整数路径 ID 用 `PositiveId`，分页用 `PageQuery` 与 `PageQuery::response(items, total)`；错误返回 `WebError`。这些提取器的格式拒绝均是统一 JSON，不使用 axum 默认的纯文本拒绝。管理员接口不要仅依赖 URL 上的“admin”字样判断权限。
