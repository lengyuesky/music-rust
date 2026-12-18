# 用户与 API key

所有路径以下省略 `/web/api` 前缀。会话、CSRF、分页和 `User` 结构见 [全局约定](README.md)。写操作必须使用 JSON；用户口令和口令密文永不出现在响应中。用户与 API key 的数字 ID 删除后不复用，避免旧请求误操作同 ID 的新对象。

## 管理员用户接口

以下接口全部要求管理员，普通用户返回 `403 forbidden`。

### GET `/users?page=1&limit=50`

无正文。HTTP 200：

```json
{
  "items": [{ "id": 1, "name": "admin", "isAdmin": true, "quality": "320k", "createdAt": 1700000000000, "credentialVersion": "版本串" }],
  "total": 1,
  "hasMore": false
}
```

按 ID 升序；分页范围见全局约定。

### POST `/users`

```json
{ "name": "alice", "password": "新的用户口令", "isAdmin": false, "quality": "flac" }
```

- `name`、`password` 必填。
- 名称去掉首尾空白，不能为空、不能含控制字符、最长 200 UTF-8 字节；名称区分大小写且唯一。
- 口令为 8–128 个 Unicode 字符、不能全为空白。不支持返回随机口令的旧模式。
- `isAdmin` 缺省为 false。
- `quality` 缺省或 null 取当前运行时 `defaultQuality`。

成功 HTTP **201**，`{ "user": User }`。用户名重复返回 `409 conflict`。

### PUT `/users/{id}`

```json
{ "name": "新的名称", "quality": "320k", "isAdmin": false }
```

每个字段均可省略或传 null，表示不修改；口令不能在此接口修改。成功 HTTP 200，`{ "user": User }`。

管理员不能取消自己的管理员权限（`400 bad_request`）。数据库另外在同一个写事务内保护最后一个管理员，即使并发修改/删除也不能使管理员数量变成零（`409 conflict`）。

### PUT `/users/{id}/password`

```json
{ "password": "重置后的新口令" }
```

正文上限 16 KiB，不接受查询串。口令规则与创建用户相同，不要求目标用户旧口令。

成功 HTTP 200，`{ "ok": true }`。更换目标用户 `credentialVersion` 并撤销其全部网页会话；重置自己时同时清空 Cookie。目标用户原有 API key 继续有效，可由其本人另行删除。

### DELETE `/users/{id}`

无需正文，需 `Content-Type: application/json`；可发送 `{}`。

成功 HTTP 200，`{ "ok": true }`。不能删除自己（`400 bad_request`），不能删除最后一个管理员（`409 conflict`）。删除用户会级联清理其 API key，并撤销网页会话。用户不存在返回 `404 not_found`。

## 每用户 API key 接口

这些接口只要求登录，**只作用于当前会话所属用户**。不接受正文中的 `userId`；即使管理员也不能经这些路径读取或撤销其他人的 API key。

`ApiKey` 元数据结构：

```json
{ "id": 3, "label": "手机", "createdAt": 1700000000000, "expiresAt": null, "lastUsedAt": null }
```

`expiresAt: null` 表示长期有效，`lastUsedAt: null` 表示尚未使用；其余时间是 Unix 毫秒。列表包含已过期的密钥，前端可据此标注并删除。数据库仅保存 SHA-256 摘要；响应元数据不含该摘要。

### GET `/users/me/api-keys?page=1&limit=50`

无正文。HTTP 200：`{ "items": [ApiKey], "total": 1, "hasMore": false }`。按创建时间倒序、ID 倒序，分页范围见全局约定。

### POST `/users/me/api-keys`

```json
{ "label": "手机", "days": 30 }
```

可发送 `{}`。`label` 去掉首尾空白，最多 100 个 Unicode 字符；缺省或空白时为“客户端”。`days` 为 0–3650 的整数，缺省 0，0 表示长期有效。

成功 HTTP **201**：

```json
{
  "key": { "id": 3, "label": "手机", "createdAt": 1700000000000, "expiresAt": 1702592000000, "lastUsedAt": null },
  "apiKey": "lxsc_一次性展示的随机值"
}
```

`apiKey` 明文只在这次响应出现一次。前端应提示立即复制，不可指望列表或详情再次读取。请求和响应不得记录到日志或浏览器持久缓存。

插件使用协议 `/auth/verify` 的 `api-key` 方式校验它；每次实时检查是否撤销/过期，成功更新 `lastUsedAt`，更新写入节流窗口为五分钟。

### DELETE `/users/me/api-keys/{keyId}`

无需正文，需 `Content-Type: application/json`；可发送 `{}`。

成功 HTTP 200，`{ "ok": true }`。密钥不存在或不属于当前用户，统一返回 `404 not_found`。撤销后下一次 API key 认证失败，不影响当前网页会话。

## 音质取值

所有用户/设置音质字段接受协议 4.4 的 `128k`、`192k`、`320k`、`flac`、`flac24bit`、`master`、`atmos`、`atmos_plus`、`dolby`。`hires` 接受后统一存储并返回 `flac24bit`；不接受任意字符串。
