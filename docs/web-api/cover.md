# 网页封面 API

## `GET /web/api/cover`（同时支持 `HEAD`）

使用网页会话 Cookie 的 `LoggedInUser` 提取器，每次请求校验当前用户和凭据版本；不能以查询参数指定其他用户，不使用服务插件票据。

### 查询参数

| 参数 | 类型 | 说明 |
|---|---|---|
| `target` | URL 编码的 JSON 对象 | 下述六种目标恰选一种，未知字段忽略 |
| `size` | 非负整数，可选 | 图片的最大边长；缺省或 `0` 表示原图，不放大；超过 `4096` 按 `4096` 处理 |

目标与插件协议 8.7 相同：

- `{"trackId":"tr-wy-186016"}`
- `{"album":{"platform":"wy","id":"18905","name":"叶惠美","artist":"周杰伦","artistId":null,"cover":null,"publishTime":null,"trackCount":null}}`
- `{"artist":{"platform":"wy","id":"6452","name":"周杰伦","avatar":null,"albumCount":null}}`
- `{"playlistId":"pl-example"}`
- `{"coverId":"上传接口返回的不透明标识"}`
- `{"boardId":"lb-wy-example"}`

示例：

```text
/web/api/cover?target=%7B%22trackId%22%3A%22tr-wy-186016%22%7D&size=300
```

前端可用 `new URLSearchParams({ target: JSON.stringify(target), size: "300" })` 生成查询串。

### 响应

- `200`：JPEG、PNG、GIF、WebP、BMP 或 ICO 图片；缩略图中 JPEG 保持 JPEG，其余格式输出 PNG。找不到图片、上游失败或图片校验失败时输出本地 PNG 占位图。
- `302`：管理员的 `coverMode` 为 `redirect`，且目标只有可用的首选远端地址时，返回该地址；存在自定义回落地址时，为保证校验及回落，仍由宿主交付。跳转前按管理员的 `networkAllowPrivate` 设置校验目标：默认仅允许公网，显式开启后允许私网。
- `304`：真实图片的 `If-None-Match` 弱比较命中，或者没有 `If-None-Match` 时 `If-Modified-Since` 命中。响应没有正文及 `Content-Length`。按 `playlistId` 请求时，歌单可能换回更早上传的图，宿主只用 ETag 校验，省略 `Last-Modified`。
- `HEAD`：与 GET 同样的状态和缓存头，图片交付时带实际 `Content-Length`，没有正文。

真实远端图：`Cache-Control: private, max-age=900`；上传图：`private, no-cache`；内置榜单图：`private, max-age=86400`；上游故障时的旧图：`private, no-cache, max-age=0`。

占位图始终 `private, no-store, max-age=0`，并带 `Pragma: no-cache`、`Expires: 0`，不带 ETag 或 Last-Modified，不能返回 304。图片响应带 `X-Content-Type-Options: nosniff`、`Content-Security-Policy: default-src 'none'; sandbox` 和 `Referrer-Policy: no-referrer`。

所有远端抓取、重定向及自定义回落的 URL 引用都受管理员的 `networkAllowPrivate` 设置控制：默认 `false` 时仅允许公网，显式开启后允许私网；图片内容校验、资源上限及响应安全头不变。宿主不透传网页客户端的认证头、Cookie 或条件头到图床。

### 权限与错误

每次读取重新确认当前用户与资源权限，不因磁盘缓存命中或 ETag 命中省略鉴权：

- 歌单：所有者、管理员或公开歌单的登录读者可读。
- 上传封面：上传者可读；关联到可读歌单时，该歌单的读者也可读。未使用的上传图不对其他用户开放。
- 榜单：返回不含歌曲或用户信息的稳定本地图，不扫描整榜找封面。
- 曲目、专辑和歌手：缺少可用图片地址时返回占位图；平台回落由 H3 的解析接缝提供。

错误使用统一形状 `{"error":{"code":"…","message":"…"}}`：未登录 `unauthorized`（401）、目标或参数格式错误 `bad_request`（400）、私有歌单无权读取 `forbidden`（403）、用户/歌单/上传封面不存在或不可读取 `not_found`（404）、数据库错误 `internal`（500）。不向客户端回显数据库或上游错误细节。
