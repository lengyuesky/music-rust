# 认证与会话

所有路径以下省略 `/web/api` 前缀。Cookie、CSRF、安全响应头和错误格式见 [全局约定](README.md)。

## POST `/auth/login`

权限：无需既有会话，但受 CSRF 和认证限频保护。正文上限 1 MiB，不接受查询串。

```json
{ "username": "alice", "password": "用户提交的口令" }
```

用户名去掉首尾空白，口令原样比较。成功 HTTP 200，设置 `lxsc_session` Cookie：

```json
{
  "user": {
    "id": 2, "name": "alice", "isAdmin": false, "quality": "320k",
    "createdAt": 1700000000000, "credentialVersion": "不透明版本串"
  },
  "defaultPublic": false
}
```

`defaultPublic` 是新建歌单默认公开的全站设置。错误凭据统一 `401 wrong_credentials`，不区分账号不存在和口令错误。

登录与插件的四种认证、自己改密的当前口令验证共用失败预算：账号每分钟 20 次、客户端地址每分钟 60 次；并发验证预占额度，成功释放预占且不消耗失败预算。窗口不会随失败重试续期。超过预算返回 `429 rate_limited`，带 `retryAfterMs` 和 `Retry-After`。

## POST `/auth/logout`

权限：无需有效会话；仍受 CSRF 保护。正文：`{}`。

撤销当前 Cookie 对应的会话，并设置同属性的空 Cookie、`Max-Age=0`。即使 Cookie 缺失或已过期也成功 HTTP 200：

```json
{ "ok": true }
```

不撤销用户的其它会话或 API key。

## GET `/auth/me`

权限：已登录。无正文。

成功 HTTP 200，响应与登录相同，包含 `user` 和 `defaultPublic`。会话失效为 `401 unauthorized`。资料来自本次请求的数据库读取，改名、默认音质和管理员标志即时反映。

## PUT `/auth/password`

权限：已登录，只修改当前会话所属用户；不接受用户名、用户 ID 或角色字段。正文上限 16 KiB，不接受查询串。

```json
{ "currentPassword": "当前口令", "newPassword": "新的口令" }
```

新口令为 **8–128 个 Unicode 字符**，不能全为空白；首尾空白不自动删掉。必须提供非空当前口令。当前口令验证与登录共享限频预算。

成功 HTTP 200：`{ "ok": true }`。提交后更换 `credentialVersion`，撤销该用户全部既有网页会话（包括当前会话），清除当前 Cookie；前端应跳回登录页面。API key 不因改密自动撤销。

| 错误 | 说明 |
|---|---|
| `400 bad_request` | 新口令规则、正文或查询串不合法 |
| `400 wrong_credentials` | 当前口令错误 |
| `401 unauthorized` | 当前会话已失效 |
| `409 conflict` | 校验之后口令被另一请求更改，不会覆盖已提交的新口令 |
| `429 rate_limited` | 当前口令验证过于频繁 |

## 首次启动

空用户库必须设置启动配置 `admin_password` 或环境变量 `LXSC_ADMIN_PASSWORD`，至少 12 个字符且不同于用户名；空口令会拒绝启动，并给出配置方法。此口令只在没有任何用户时用于创建管理员，已有用户时不会被启动配置覆盖。普通用户创建、重置及自己改密采用上述 8–128 字符规则。
