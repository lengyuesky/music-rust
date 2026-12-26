# 管理员 API：AI 排查与运维

管理员 API 基址为 **`/api/admin`**，API 版本为 `1`。它与浏览器的 [`/web/api`](web-api/README.md) 完全独立：供可信 AI 工具、curl 和自动化脚本读取诊断事实并执行有限的运维操作，不是公开访问接口，也不提供任意命令执行、SQL 执行、文件读取或备份下载/恢复能力。

## 接入与安全边界

1. 管理员在网页「账户 → 个人 API key」中为工具单独创建一个有合理有效期的 API key，只显示一次；管理员 API 卡片可复制完整入口和 AI 接入提示词。
2. 所有端点仅接受唯一的标准头 `Authorization: Bearer <API_KEY>`；`Bearer` 大小写不敏感，空 token、错误格式、重复 Authorization 均拒绝。不能把密钥放进查询串，不接受 Cookie 会话或插件内部凭据。
3. 密钥使用现有 SHA-256 核验、账户/IP 双维度认证失败限频、过期/撤销检查与最近使用时间更新。**有效密钥的所属用户还必须实时具有管理员权限**；降级后的密钥立即无权访问。普通用户密钥返回 `403 forbidden`，消息为「仅管理员可访问」。
4. 未提供认证为 `401 unauthorized`；错误、过期或撤销的密钥为 `401 wrong_credentials`。所有 401 均附带 `WWW-Authenticate: Bearer`。限频为 `429 rate_limited`，带 `Retry-After` 秒数和 `error.retryAfterMs`。重试须遵循该期限。
5. `/web/api` **仍然只接受 Cookie 会话**，管理员 API key 也不能替代网页登录；管理员 API 不依赖 Cookie，因此不使用浏览器同源 CSRF 机制，也不授予跨源 CORS 权限。
6. 所有成功和失败响应带 `Cache-Control: no-store`、`Pragma: no-cache`、`Referrer-Policy: no-referrer`、`X-Content-Type-Options: nosniff`。字段名为 camelCase，时间为 Unix 毫秒。需 JSON 的写操作用 `Content-Type: application/json`，默认正文上限 **2 MiB**。
7. 无参数的启用/停用/重启、重置调度、检查更新 POST 接受**无请求体或 `{}`**，不要求为无正文补 Content-Type。错误 JSON 或非空参数对象会被拒绝，不能静默忽略拼写错误。DELETE 不需要正文。
8. 写操作在 `tracing::info!` 中审计操作者 ID、用户名、方法和路径；不记录查询串、认证头或正文。响应不输出用户密码、API key 明文/哈希、secret 明文或 secret schema 默认值；secret 字段只保留 `{ "isSet": true }` 等状态。URL 的用户名、密码、查询串和片段额外移除，S3 access key ID 也仅显示配置状态。播放错误只返回机器类别，未知自由文本映射为 `upstream_error`。
9. `/api/admin` 是宿主保留前缀；服务插件不能占用它、子路径或与之重叠的祖先路径。有效管理员认证下，未知路径返回 JSON `404 not_found`，不匹配的方法返回 JSON `405 bad_request`；未认证请求优先返回认证错误。

**密钥等同于这组管理员运维权限**，没有额外的只读 scope。只把它交给可信工具，通过 HTTPS 或受控本机连接访问；不要写入提示词模板、源码、日志、公共聊天或版本库。可先只让工具执行 GET，对停用、配置修改、删除等操作要求人工确认。排障不应默认放开私网出站或盲目重启全部插件。

## 能力自发现

`GET /api/admin` 与 `GET /api/admin/capabilities` 返回相同内容：

```json
{
  "apiVersion": "1",
  "basePath": "/api/admin",
  "hostVersion": "0.1.1",
  "authentication": {
    "scheme": "Bearer",
    "header": "Authorization: Bearer <API_KEY>",
    "adminOnly": true,
    "description": "使用管理员本人创建的用户 API key；不接受 Cookie、查询串密钥或插件凭据；权限实时校验",
    "parameterlessPost": "允许无正文或空 JSON 对象 {}；其余写接口需要 application/json",
    "bodyLimitBytes": 2097152
  },
  "admin": { "id": 1, "name": "admin", "isAdmin": true },
  "endpoints": [
    {
      "method": "GET",
      "path": "/api/admin/diagnostics",
      "category": "diagnostics",
      "summary": "综合诊断快照、问题与近期日志事件",
      "query": { "logLimit": "1–100，默认 20", "onlyFailed": "默认 true；failed/interrupted" },
      "body": null
    }
  ]
}
```

上例仅摘录一个 endpoint；实际响应包含全部 28 个方法/路径组合。`category` 为 `diagnostics` 或 `operations`，`query` 给出参数说明，`body` 给出示例。宿主版本取当前构建版本，不应硬编码上例版本。

## 接口清单

下表路径均相对于 `/api/admin`。

| 方法 | 路径 | 用途 / 参数 |
|---|---|---|
| GET | 空路径、`/capabilities` | API 版本、认证、当前管理员与结构化能力清单 |
| GET | `/diagnostics` | 综合诊断；`logLimit=20`，范围 1–100；`onlyFailed=true`，默认仅 failed/interrupted 日志 |
| GET | `/plugins` | `installedCount` 与插件 `items`，含状态、fault、manifestMissing、脱敏设置/schema |
| GET | `/plugins/{id}` | `{ "plugin": ... }` 单插件详情 |
| POST | `/plugins/{id}/enable` | 启用插件；无正文或 `{}` |
| POST | `/plugins/{id}/disable` | 停用插件；无正文或 `{}` |
| POST | `/plugins/{id}/restart` | 重启已启用插件；停用的插件应先启用；无正文或 `{}` |
| PATCH | `/plugins/{id}/settings` | `{ "settings": { "字段名": "值" } }`；省略保留，null 清除覆盖；返回脱敏插件 |
| GET | `/plugins/index` | 索引与升级状态，可选 `url`。省略 `mirror` 使用系统插件镜像设置，显式布尔值覆盖本次开关 |
| GET | `/sources` | 音源插件 `items` 及各自 `instances` |
| POST | `/sources/instances` | 创建实例，复用 CreateInstance：pluginId 必填，支持 name、enabled、fields、role、dispatch、autoUpdate、url、payloadB64；role 省略为主力；返回脱敏视图，限制与网页一致 |
| GET | `/sources/instances/{id}` | 实例字段加 `schedule` 数组 |
| GET | `/sources/instances/{id}/statistics` | 调用统计与最近明细；`hours=1` 或 `24`，默认 1 |
| PATCH | `/sources/instances/{id}` | 复用 InstancePatch：name、enabled、fields、role、dispatch、autoUpdate、url、payloadB64；省略字段不改，限制与网页一致 |
| POST | `/sources/instances/{id}/test` | `{ "trackId": "真实宿主曲目 ID", "quality": "320k" }`；quality 可省略，复用指定实例实测取链 |
| POST | `/sources/instances/{id}/reset-schedule` | 清除实例冷却与惩罚；无正文或 `{}` |
| POST | `/sources/instances/{id}/check-update` | 检查 URL 导入脚本更新；无正文或 `{}`，无远程地址的实例返回 bad_request |
| DELETE | `/sources/instances/{id}` | 删除实例，成功返回 `{}` |
| GET | `/playback/logs` | 全站分页；`page=1&limit=50`，可选 outcome、trackId、instanceId |
| GET | `/playback/logs/{id}` | `{ "log": ..., "events": [...] }`，一步返回完整事件 |
| GET | `/catalog/search` | `q` 必填，`platform` 可选单个平台，`limit=20` 范围 1–100；曲目 ID 用于实测 |
| GET | `/settings` | 运行时设置、configured、platforms、searchPlatforms、boardPlatforms |
| PATCH | `/settings` | 设置对象，例如 `{ "streamMode": "proxy", "sourceConcurrency": 3 }`；校验、持久化、下发逻辑与网页相同 |
| GET | `/stats/db` | SQLite main 与 cache 的操作、等待、执行与慢查询指标 |
| GET | `/stats/now-playing` | 全站正在播放列表，支持分页 |
| GET | `/users` | 用户资料分页，不包含 credentialVersion、密码或 API key |
| GET | `/backups` | 备份清单、远端健康、设置状态、最近自动备份/恢复错误；不提供下载或恢复 |

用户、播放日志和正在播放分页均使用 `{ "items": [], "total": 0, "hasMore": false }`，page 从 1 开始，limit 范围 1–200。播放日志保留最近 30 天，每条最多最近 100 个事件。outcome 可为 preparing、prepared、success、failed、interrupted；trackId 同时匹配原始/解析后的曲目，instanceId 同时匹配最终实例和 events 涉及的候选实例。统计属于运行期有界数据，宿主重启后不保证保留。

`plugins/index` 是静态索引路由；若插件自身恰好叫 `index`，它的列表、启停和设置仍可用，但该 GET 路径用于索引查询。

设置项与音源补丁的详细约束见 [运行时设置](web-api/settings.md)、[插件管理](web-api/plugins.md) 与 [音源实例](web-api/sources.md)。保存成功但插件配置下发失败时可能返回 `503 unavailable`，应先重新读取状态，避免重复写入；错误消息会说明设置已保存。

## 综合诊断快照

`GET /api/admin/diagnostics` 返回：

- `host`：version、nowMs、db(main/cache)、nowPlayingCount。
- `summary.plugins`：total、ready、disabled、fault。
- `summary.sources`：plugins、totalInstances、readyInstances、abnormalInstances、coolingSchedules。
- `issues.plugins`：故障或清单缺失插件，含 id/name/kind/state/fault/manifestMissing/lastError。
- `issues.instances`：非 ready 或有 error/updateError 的实例；包括停用、等待插件和未配置实例，**不代表所有异常都应重启**。清单缺失的实例也保留在此摘要中。
- `issues.schedules`：连续失败、评分冷却或取链暂停条目，含 instanceId/pluginId/name、platform/action、consecutiveFailures、coolingUntil、retryUntil、评分与延迟分位数。
- `settings`：非敏感运行摘要（流模式、选源、并发、音质、缓存、搜索/榜单源与出站限制），不包含代理凭据或自定义接口 URL。
- `recentPlaybackLogs`：日志字段与同条 `events` 数组，默认最多 20 条失败/中断记录；`onlyFailed=false` 可检查全部近期结果。

多个领域各自提供实时快照，不是跨领域的全局事务；并发操作时可再次读取确认。实例问题的错误文字是固定安全摘要，详细自由文本应由管理员在受控宿主日志中核对。

## 常见 AI 排查工作流

以下地址和密钥都是占位值。真实密钥应由工具的安全凭据配置或环境注入，不要让模型打印密钥。

```sh
export ADMIN_BASE='https://music.example/api/admin'
# 通过受控终端/工具秘密存储注入，不将真实值提交到脚本中。
export ADMIN_API_KEY='<你的管理员 API Key>'

# 1. 先发现能力，再看综合诊断。
curl --fail-with-body -sS -H "Authorization: Bearer $ADMIN_API_KEY" "$ADMIN_BASE"
curl --fail-with-body -sS -H "Authorization: Bearer $ADMIN_API_KEY" \
  "$ADMIN_BASE/diagnostics?logLimit=20&onlyFailed=true"

# 2. 针对失败曲目/实例查日志，一次读取完整事件。
curl --fail-with-body -sS -G -H "Authorization: Bearer $ADMIN_API_KEY" \
  --data-urlencode 'outcome=failed' --data-urlencode 'instanceId=src-example' \
  "$ADMIN_BASE/playback/logs"
curl --fail-with-body -sS -H "Authorization: Bearer $ADMIN_API_KEY" \
  "$ADMIN_BASE/playback/logs/123"

# 3. 搜索真实歌曲，使用响应 items 中的 id，不猜造 trackId。
curl --fail-with-body -sS -G -H "Authorization: Bearer $ADMIN_API_KEY" \
  --data-urlencode 'q=测试歌曲' --data-urlencode 'platform=wy' --data-urlencode 'limit=5' \
  "$ADMIN_BASE/catalog/search"
curl --fail-with-body -sS -X POST -H "Authorization: Bearer $ADMIN_API_KEY" \
  -H 'Content-Type: application/json' \
  --data '{"trackId":"tr-wy-真实ID","quality":"320k"}' \
  "$ADMIN_BASE/sources/instances/src-example/test"

# 4. 有明确证据且获得批准后，执行最小范围操作，再复查。
curl --fail-with-body -sS -X POST -H "Authorization: Bearer $ADMIN_API_KEY" \
  "$ADMIN_BASE/sources/instances/src-example/reset-schedule"
curl --fail-with-body -sS -X POST -H "Authorization: Bearer $ADMIN_API_KEY" \
  "$ADMIN_BASE/plugins/lx/restart"
curl --fail-with-body -sS -X PATCH -H "Authorization: Bearer $ADMIN_API_KEY" \
  -H 'Content-Type: application/json' --data '{"sourceConcurrency":3}' "$ADMIN_BASE/settings"
curl --fail-with-body -sS -H "Authorization: Bearer $ADMIN_API_KEY" "$ADMIN_BASE/diagnostics"
```

播放日志详情响应示例（字段节选）：

```json
{
  "log": { "id": 123, "trackId": "tr-wy-example", "instanceId": "src-example", "outcome": "failed" },
  "events": [
    { "id": 456, "at": 1700000000000, "stage": "music_url", "instanceId": "src-example", "error": "auth", "cached": false }
  ]
}
```

错误示例：

```json
{ "error": { "code": "forbidden", "message": "仅管理员可访问" } }
```

推荐排查顺序：确认凭据与能力 → 综合诊断 → 对照插件/实例状态、事件阶段与错误类别 → 查询统计、设置和 DB 指标 → 使用真实歌曲实测 → 提出最小修复并取得批准 → 单点操作 → 再取诊断确认。`auth` 先检查实例授权；`rate_limited` 先等待/核对额度；清单缺失应重装可信插件包；`private_address` 先检查 DNS/代理 fake-ip，不能自动全局放开私网；调度冷却必须先解决持续失败原因，不能靠不断 reset 掩盖故障。
