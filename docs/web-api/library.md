# 用户资料库

以下路径省略 `/web/api`。所有接口要求 Cookie 登录，写接口遵守 [全局 Cookie、CSRF、错误及分页约定](README.md)。网页请求不能通过 `userId`、Bearer 或插件头选择身份；本页写入正文拒绝未知字段。除另有说明外，成功 HTTP 200，空成功响应为 `{}`。

## 权限、曲目及版本

- 歌单所有者和管理员可读写；其他已登录用户只可读取公开歌单。私有歌单越权访问为 `403 forbidden`，不存在为 `404 not_found`。
- 歌单列表为“自己的 + 公开的”，管理员列表也不自动列出其他用户的私有歌单；管理员仍能按 ID 访问及修改这些歌单。
- 资料库曲目集合为本人曲目收藏、所有可读歌单及本人最近 **200 条原始播放记录**的并集，去重后按 ID 升序。管理员的可读歌单集合包含他人私有歌单。评分和播放队列不单独使曲目进入这个集合。
- 收藏、评分和队列始终是当前 Cookie 用户的私有数据，管理员也不能经这些网页接口选择其他用户。
- 曲目 ID 使用 `tr-<platform>-<key>`。写曲目引用先预检长期曲目库或最近一小时内的曲库浏览缓存，再在同一个数据库事务中保存元数据与歌单/收藏/评分/队列引用；存在任何缺失 ID 时整笔返回 `not_found`，不部分保存、不自动联网补曲目。请先通过曲库接口浏览，或使用包含完整元数据的导入。
- 所有网页输出的 `Track` 均去掉平台私有 `extra`。平台、key、名称、歌手、专辑、时长等公共字段仍保留。

### `Playlist`

```json
{
  "id": "pl-不透明随机标识",
  "ownerId": 2,
  "ownerName": "用户甲",
  "name": "我的歌单",
  "comment": "备注",
  "public": false,
  "coverId": null,
  "trackCount": 2,
  "durationMs": 240000,
  "createdAt": 1700000000000,
  "updatedAt": 1700000000001,
  "revision": 123456789
}
```

`trackCount` 与 `durationMs` 按有序曲目位置计算，重复项各算一次。只有 **GET 单个歌单**的 `playlist` 另含完整 `trackIds`；列表、创建、更新、替换、恢复、导入及同步响应都不含该字段。

`revision` 只由有序 ID 列表决定：列表序、重复项和空列表都参与摘要，名称、备注、公开属性、封面和元数据变化不改变它。前端应原样传回，不自行计算或递增。当前不可修改的 Rust 协议类型为 `u64`，宿主取 ID 列表 JSON 的 SHA-256 前 **53 位**作为数值，确保 JavaScript 无损往返；它不是 Go 版的完整十六进制摘要字符串。

实际曲目变更才保存变更前历史并推进 `updatedAt`；完全相同的替换、重复追加或无匹配移除不会制造历史。元数据属性实际变更会推进 `updatedAt`，但不产生曲目历史。

## 资料库集合与搜索

### GET `/library/tracks?page=1&limit=50`

无正文。返回可读资料库曲目的 `Track` 分页：

```json
{ "items": [], "total": 0, "hasMore": false }
```

集合按 ID 升序，`total` 准确。先分页 ID，再读取公共元数据。

### POST `/library/contains`

```json
{ "trackIds": ["tr-wy-123", "tr-tx-abc", "tr-wy-123"] }
```

返回属于当前用户可读集合的 ID，按请求顺序去重：

```json
{ "ids": ["tr-wy-123"] }
```

一次最多 10000 个 ID；格式错误为 `bad_request`，超限为 `limit_exceeded`。

### GET `/library/search?query=歌名&page=1&limit=50`

按名称、歌手、专辑执行宿主本地检索，返回公共 `Track` 分页。只搜索当前用户可读资料库集合；过滤发生在 SQL 分页之前，`total` 和 `hasMore` 都针对这个集合。按曲目元数据更新时间降序、ID 升序分页；关键词最多 1024 UTF-8 字节且不能含 NUL。空关键词列出集合内候选；不联网搜索。

**与服务插件接口的区别**：协议 `POST /v1/host/library/search` 没有 `userId`，搜索全局长期元数据并返回 `{ "items": [Track] }`，不搜索仅临时缓存的浏览结果，也不从关联请求推断用户。网页接口有 Cookie 身份，所以必须按可读资料库过滤。

## 歌单 CRUD

### GET `/library/playlists?page=1&limit=50`

返回 `Playlist` 分页，按 `updatedAt` 降序、ID 升序排列，包含自己的和公开的歌单；不含 `trackIds`。

### GET `/library/playlists/{id}`

返回 `{ "playlist": Playlist }`，其中 `playlist.trackIds` 是完整有序 ID 数组。

### POST `/library/playlists`

```json
{
  "name": "我的歌单",
  "comment": "备注",
  "public": false,
  "trackIds": ["tr-wy-123"],
  "coverId": "已上传的封面 ID"
}
```

- `name` 必填，首尾去空白后 1–100 个 Unicode 字符，不能含控制字符。
- `comment` 可省略或为 null，缺省为空备注；最多 16000 UTF-8 字节，不能含 NUL。
- `public` 可省略或为 null，取运行中 `publicPlaylists` 设置。
- `trackIds` 可省略或为 null，缺省空列表；最多 2000 个位置，可包含重复项。
- `coverId` 可省略、为 null 或空串，表示没有上传封面。非空时封面必须存在，且属于本人或当前操作者是管理员。

返回 `{ "playlist": Playlist }`。

### PATCH `/library/playlists/{id}`

```json
{ "name": "新名称", "comment": "新备注", "public": true, "coverId": "" }
```

四个字段均可省略或为 null，表示不修改。`comment: ""` 清空备注；`coverId: ""` 清空封面关联。名称不能置为空串。验证与创建相同。返回 `{ "playlist": Playlist }`。

### DELETE `/library/playlists/{id}`

无需正文，但仍必须有 `Content-Type: application/json`。所有者/管理员可删除；级联清理曲目位置、歌单历史及订阅。成功 `{}`。

## 曲目变更

### GET `/library/playlists/{id}/tracks?page=1&limit=50`

可读用户访问。返回公共 `Track` 分页，按歌单位置保序、保留重复项，`total` 为歌单位置数。

### PUT `/library/playlists/{id}/tracks`

```json
{ "trackIds": ["tr-wy-123", "tr-wy-456"], "expectedRevision": 123456789 }
```

所有者/管理员访问。`trackIds` 必填，可为空、可重复，最多 2000 个位置。`expectedRevision` 可省略或为 null；指定时在写事务内比较，过期返回 `409 conflict`，不部分落库。返回 `{ "playlist": Playlist }`，其中 `revision` 是当前版本。

### PATCH `/library/playlists/{id}/tracks`

歌单所有者或管理员可以更换指定位置的歌曲。网页默认用原歌名搜索全部已启用的平台，用户可以输入新歌名或按平台筛选。新歌可以来自原平台或其他平台。

```json
{ "position": 2, "expectedRevision": 123456789, "expectedTrackId": "tr-wy-123", "trackId": "tr-tx-456" }
```

四个字段均必填。`position` 从 0 开始，按原始 `trackIds` 数组定位。歌单版本或该位置的原曲 ID 已变化时返回 `409 conflict`，位置越界或新旧曲目 ID 相同时返回 `400 bad_request`。只预检新曲目的元数据，找不到时返回 `404 not_found`。

写事务复核权限和版本，保存原歌单历史并只替换指定位置。其他重复项保留，目标曲目已经在歌单中也允许替换。返回 `{ "playlist": Playlist }` 摘要。下次从歌单播放时使用新的曲目 ID。现有播放队列、收藏和评分仍关联各自原来的曲目 ID。

### POST `/library/playlists/{id}/tracks/add`

```json
{ "trackIds": ["tr-wy-456", "tr-wy-789"], "at": "start" }
```

`at` 必填，只接受 `start` 或 `end`。根据事务内的最新列表排除已有 ID 及本批重复项，保留新增项输入顺序，再置顶或追加。并发增量追加不会覆盖另一笔已提交的新增项。最终不得超过 2000 个位置。

```json
{ "added": 1 }
```

### POST `/library/playlists/{id}/tracks/remove`

```json
{ "trackIds": ["tr-wy-123"] }
```

移除所有匹配位置，包括原列表重复项。一次最多 10000 个 ID，不存在于歌单的有效 ID 忽略，返回实际删除的位置数：`{ "removed": 2 }`。

## 最近十条历史与恢复

### GET `/library/playlists/{id}/history?page=1&limit=50`

仅所有者/管理员，公开歌单的其他可读用户也不能读取历史。按历史 ID 降序，最多保存最近十次实际曲目变更前的快照：

```json
{
  "items": [{ "id": 42, "createdAt": 1700000000000, "count": 2, "revision": 123456789, "trackIds": ["tr-wy-123", "tr-wy-456"] }],
  "total": 1,
  "hasMore": false
}
```

### POST `/library/playlists/{id}/history/{historyId}/restore`

正文 `{}` 或 `{ "expectedRevision": 123456789 }`。`historyId` 必须是正整数，且属于此歌单的尚未裁剪历史。恢复前预检曲目，写事务再次复核权限、版本和历史存在性。恢复本身也是一次实际变更，会保存当前列表并继续保持十条上限。返回 `{ "playlist": Playlist }`；被裁剪历史为 `not_found`。

## 上传封面

### POST `/library/playlists/cover`

```json
{ "contentType": "image/png", "dataB64": "标准 Base64 图片内容" }
```

- 只接受 JPEG/PNG，声明类型大小写不敏感，不接受 data URL 或其它图片类型。
- 解码后必须非空且最多 **5 MiB**；先验证 Base64 长度，再解码。
- 核对魔数与声明类型，并实际解码；不是图片、截断数据、类型不符或超出图像解码预算都拒绝。
- 图像最大宽高各 8192，解码内存预算 64 MiB。
- 此路由 JSON 正文上限 **8 MiB**，覆盖全局默认 2 MiB。

返回 `{ "coverId": "不透明标识" }`。上传不会自动关联歌单，需创建或 PATCH 时提交 `coverId`。非管理员不能关联他人上传图，管理员可关联已存在的任意用户上传图。

H7 读取接口可立即使用该 ID，例如 Cookie 请求 `GET /web/api/cover?target=<经 URL 编码的 {"coverId":"…"}>&size=64`；它返回图片而非 JSON，并重新验证封面读取权限。不要自行拼接未编码的 target JSON。

## 收藏、评分、队列

### GET `/library/stars?kind=track&page=1&limit=50`

`kind` 可省略，或为 `track`、`album`、`artist`。返回收藏分页；按初次收藏时间降序、稳定身份键升序，每项为以下 `StarItem` 加 `createdAt`：

```json
[
  { "kind": "track", "trackId": "tr-wy-123", "createdAt": 1700000000000 },
  { "kind": "album", "album": { "platform": "wy", "id": "10", "name": "专辑", "artist": "歌手" }, "createdAt": 1700000000000 },
  { "kind": "artist", "artist": { "platform": "wy", "id": "20", "name": "歌手" }, "createdAt": 1700000000000 }
]
```

专辑/歌手引用保留完整公共引用字段；同平台同 ID 的专辑和歌手互不冲突。有 ID 时身份按平台 + ID；没有 ID 时按平台 + 首尾及连续空白归一化、转小写的名称。无 ID 与有 ID 的引用不会互相碰撞。

### POST `/library/stars`

```json
{ "starred": true, "items": [{ "kind": "track", "trackId": "tr-wy-123" }] }
```

`starred` 必填，true 收藏、false 取消；不是盲目翻转开关，重试可幂等。一次最多 10000 项。曲目引用也执行完整预检，任一失败整批回滚。重复收藏保留初次 `createdAt`，但更新展示引用。成功 `{}`。

### GET `/library/ratings?page=1&limit=50`

返回按曲目 ID 升序的 `{ "trackId": "tr-wy-123", "rating": 5 }` 分页，只包含非零评分。

### PUT `/library/ratings`

正文 `{ "trackId": "tr-wy-123", "rating": 5 }`。评分为整数 1–5，0 表示清除，其他值为 `bad_request`。只作用于本人，预检与评分保存同事务。成功 `{}`。

### GET `/library/queue`

无正文。未保存时返回 `{ "queue": null }`；已保存时：

```json
{ "queue": { "trackIds": ["tr-wy-123"], "currentId": "tr-wy-123", "positionMs": 1200, "changedAt": 1700000000000, "changedBy": "网页播放器" } }
```

### PUT `/library/queue`

正文形状同 GET 的非空结果，`queue` 必填。完整替换本人队列；最多 2000 个位置，可为空、可重复。`currentId` 为 null 或属于 `trackIds` 的 ID；`positionMs` 为非负且不超过有符号 64 位最大值的整数；`changedBy` 最多 256 字节且无控制字符。字段均按协议队列结构提交。

客户端提交的 `changedAt` 不作为版本使用，宿主保存时覆盖为当前 Unix 毫秒。缺失曲目整笔拒绝，不改旧队列。成功 `{}`。

## 导入

### POST `/library/import`

```json
{ "platform": "wy", "input": "https://music.163.com/#/playlist?id=123", "name": "导入歌单", "public": false }
```

`input`、`text`、`dataB64` **恰好提供一种**：

| 字段 | 内容 |
|---|---|
| `input` | 平台远端 ID，或网易云、QQ、酷我、酷狗、咪咕的官方完整歌单分享链接。直接 ID 必须指定 `platform`；完整链接可推断平台，指定时必须一致。短链接须先在浏览器展开。 |
| `text` | UTF-8 的空白/逗号分隔 `tr-*` ID；`{"name":"…","trackIds":[]}`；完整协议 Track 数组或 `{"name":"…","tracks":[]}`；洛雪备份 JSON。完整 Track 必须含平台 `extra`。 |
| `dataB64` | 标准 Base64 文件内容，支持上面的文本/JSON及 gzip `.lxmc`。 |

可选字段：

- `targetId`：追加到当前用户可写歌单；不指定则新建所选列表。多个列表追加到同一目标时统一去重。
- `expectedRevision`：针对目标歌单的可选乐观锁，在最终事务复核。不选择目标时没有版本比较对象。
- `name`：覆盖每个所选新列表的名称，用户自定义名称仍须满足 1–100 个 Unicode 字符且无控制字符的校验。省略时使用文件/远端名称：控制字符替换为空格、去首尾空白、按 Unicode 字符截断至最多 100 字符并再次去首尾空白，空名称回落为“导入歌单”。追加时忽略来源和自定义名称，不校验或修改目标的既有名称。
- `public`：新列表公开属性，缺省取运行中设置；不改变追加目标属性。
- `indices`：零基、非空、不重复、存在的列表索引，缺省全选；导入仍保持文件中的列表顺序。

支持洛雪 `playList`、`playList_v2`、`allData`、`allData_v2`，以及 `defaultList`、`loveList`、`userList`、`playList`。v2 的 `meta` 转为平台使用的旧扁平附带数据；酷狗 hash 优先作 key 并转大写。本地文件曲目或不能转换的洛雪条目计入 `skipped`。

返回：

```json
{ "playlists": [], "added": 3, "skipped": 1 }
```

`playlists` 是创建/修改后的摘要，`added` 为实际新增位置总数。在线导入的 `skipped` 在平台提供原始 `total` 时，为该总数与去重后有效曲目数的非负差额，包含平台过滤的失效项和重复项；总数未知时仅统计抓取过程中识别的重复项。文件导入的 `skipped` 为不能转换的洛雪条目数。追加目标中已存在的曲目不计入 `skipped`。

新建多列表在一个事务内完成，任一最终写入失败全部回滚。文本 ID 仍受一小时预检窗口限制；包含完整元数据的导入先进入临时窗口，再以同样预检流程落库。

限制与安全：

- JSON 正文上限 **44 MiB**；原始文件/文本最多 **32 MiB**，gzip 展开最多 **128 MiB**。
- 洛雪备份最多 100 个列表；每列表最多 2000 首不同曲目；一次最多 10000 首不同曲目。超限明确拒绝，不静默截断。
- 在线读取总预算 45 秒、最多 1000 页，保序去重并检测总数变化、完全重复分页、仍有下一页时的空页/无新增页，以及提前结束却未覆盖已知总数的结果；总数为正却无有效曲目也拒绝。整包返回，或已覆盖原始总数后正常到达末页时，允许有效曲目数因过滤/去重而少于 `total`，差额计入 `skipped`；失败不修改歌单。
- 用户 URL **仅用来离线解析远端标识**，不直接抓取 URL、不接收 Cookie。完整链接只接受网易云、QQ、酷我、酷狗、咪咕的白名单官方主机及支持的歌单标识格式，必须无凭据/端口；任意网址、私网地址、未知域名及未展开短链拒绝。
- 没有 Go 版的导入预览、`ownerId` 代建或超限截断模式。

## 订阅

### `Subscription`

```json
{
  "playlistId": "pl-…",
  "platform": "wy",
  "remoteId": "123",
  "auto": true,
  "version": "不透明代次",
  "nextAt": 1700086400000,
  "lastAt": null,
  "error": null
}
```

`version` 在配置、成功和失败时更换；前端只原样回传。`nextAt`/`lastAt` 为可空 Unix 毫秒。已见集合和失败次数是内部字段，不交付。

### GET `/library/playlists/{id}/subscription`

所有者/管理员访问，返回 `{ "subscription": Subscription }`，尚未配置或已取消时为 null。

### PUT `/library/playlists/{id}/subscription`

```json
{ "platform": "wy", "input": "123", "auto": true }
```

`platform` 必填，`input` 支持与在线导入相同的远端标识解析；`auto` 缺省 false。保存来源，不立即同步；开启自动后 `nextAt` 为 24 小时后，客户端可另调手动同步。相同来源保留已见集合，改平台/远端 ID 才清空；配置更新清除错误和退避。返回 `{ "subscription": Subscription }`。空平台表示取消，推荐直接 DELETE。

### DELETE `/library/playlists/{id}/subscription`

删除配置、不删除歌单及曲目；无需正文，仍需 JSON Content-Type，成功 `{}`。

### POST `/library/playlists/{id}/subscription/sync`

正文 `{}`，或：

```json
{ "expectedRevision": 123456789, "expectedVersion": "不透明代次" }
```

手动同步可用于 `auto: false`，不等待 `nextAt`。抓取完整远端列表，只追加从未见过且当前未包含的曲目，不删除/重排本地曲目。最终事务始终比较抓取前歌单 revision 和订阅 version；配置或列表在途变化时 `409 conflict`，不覆盖并发写入。

```json
{ "playlist": {}, "subscription": {}, "added": 2 }
```

实际对象分别为上面的 `Playlist` 和 `Subscription`。重复同步不重复加入；用户主动删除已见曲目后，即使它在远端先消失再重现也不自动复活。已见集合是历次成功抓取 ID 的单调并集，最多 100000 项，更换来源才清空（比 Go 的“只记最新远端列表”更严格）。

后台一分钟轮询，启动后先轮询一次；每轮按 `nextAt` 处理最多十个到期订阅，串行抓取，执行前再次复核自动开关和到期时间。成功下次 24 小时；失败从 1 小时开始指数退避至最多 24 小时，持久化失败次数，成功后复位。失败不改歌单，只保存稳定错误码和通用中文提示；迟到失败不能覆盖新配置或成功。宿主退出时取消在途抓取并回收后台任务，再关闭曲库服务。

## 领域错误补充

沿用统一 `{ "error": { "code": "…", "message": "…" } }`，不暴露 SQL、凭据和上游自由文本。

| HTTP | code | 示例 |
|---|---|---|
| 400 | `bad_request` | ID/名称/图片/JSON/导入内容或参数非法 |
| 401 | `unauthorized` | Cookie 缺失或失效 |
| 403 | `forbidden` | 私有歌单、写权限、他人上传封面或 CSRF 拒绝 |
| 404 | `not_found` | 歌单/历史/上传封面不存在、曲目预检缺失 |
| 409 | `conflict` | 歌单 revision 或订阅 version 过期 |
| 413 | `limit_exceeded` | HTTP 正文超过该路由上限 |
| 422 | `limit_exceeded` | 曲目数、解码后封面、导入文件或已见集合超限 |
| 502 | `upstream` | 在线分页变化、重复、缺页或平台失败 |
| 503 | `unavailable` | 宿主退出取消抓取或平台不可用 |
| 504 | `timeout` | 在线抓取超过预算 |

其它曲库/平台稳定错误码继续透传，例如 `rate_limited`、`unsupported`，使用全局错误信封。
