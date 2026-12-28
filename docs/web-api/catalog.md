# 曲库 Web API

本文件是网页播放器、搜索页和在线歌单预览/导入的只读接口契约。前缀统一为 `/web/api`。除列出的 `GET` 外均为 `POST`，使用 UTF-8 JSON 请求体，设置 `Content-Type: application/json`。所有接口必须有已登录的宿主 Cookie 会话；未登录返回 `401`。接口不会创建歌单、收藏或订阅，也不取音频直链、不抓取封面图片。

单个请求体最多 **8 MiB**。字段使用小驼峰；时间是 Unix 毫秒，时长是毫秒。未知字段忽略。分页 `page` 从 `1` 开始。名称、介绍和歌词都是不受信任的普通文本，前端不要直接以 HTML 插入；图片交付接入封面领域接口，不在这些接口里抓图。

## 公共对象

### 曲目 `Track`

```json
{
  "id": "tr-fa-song-1",
  "platform": "fa",
  "key": "song-1",
  "name": "测试歌曲",
  "artists": [{ "name": "测试歌手", "id": "artist-1" }],
  "album": { "name": "测试专辑", "id": "album-1" },
  "durationMs": 120000,
  "cover": null,
  "qualities": []
}
```

- 宿主曲目 ID 恒为 `tr-<platform>-<key>`；`key` 是平台内原始键，可含连字符。
- `artists` 至少一项；歌手 `id` 和专辑 `id` 可以缺省；`album`、`cover` 可以为 `null`。
- `durationMs: 0` 表示未知；`qualities: []` 表示未知，不表示不可播放。
- **所有 Web 响应中的曲目均不带 `extra`**。不要尝试在前端构造平台私有数据。
- 宿主返回过的曲目，其 ID 在之后 **1 小时**内可交给资料库写接口；写接口会落库。再次返回会重新签发一小时窗口。已落库的曲目永久可读取。普通搜索/浏览只进入临时缓存；完整榜单快照所含曲目会与快照一起保存。

### 歌手引用 `ArtistRef`

```json
{ "platform": "fa", "id": "artist-1", "name": "测试歌手", "avatar": null, "albumCount": null }
```

`id` 可以缺省，其余未知的可选信息为 `null`。宿主不发行歌手 ID；再次访问歌手时传回整个引用，不把姓名编码成曲目 ID。

### 专辑引用 `AlbumRef`

```json
{
  "platform": "fa", "id": "album-1", "name": "测试专辑",
  "artist": "测试歌手", "artistId": null, "cover": null,
  "publishTime": null, "trackCount": null
}
```

`id` 可以缺省。`publishTime` 是 Unix 毫秒或 `null`。宿主不发行专辑 ID，再次访问时传回整个引用。

### 分页

```json
{ "items": [], "total": null, "hasMore": false }
```

`total` 为 `null` 表示未知。**是否继续读取必须看 `hasMore`，不能仅从去重后的条数猜测**。多平台歌手/专辑搜索另有 `failed` 字段，见下。

### 歌词 `Lyrics`

```json
{ "lyric": "[00:01.00]原文", "tlyric": null, "rlyric": null, "lxlyric": null }
```

`lyric` 是 LRC 原文，`tlyric` 是翻译，`rlyric` 是罗马音，`lxlyric` 是逐字歌词。可能只有 `lxlyric` 非空，此时 `lyric` 是空串。宿主拒绝仅空白、仅元信息或仅时间标签的歌词；保持原文与偏移标签，不返回解析后的行数组。

## 接口总表

表中路径包含 `/web/api` 前缀；每个 `POST` 的请求/响应细节见后续章节。

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/web/api/catalog/platforms` | 当前启用的搜索平台与顺序 |
| POST | `/web/api/catalog/track` | 一首曲目，可选只读本地 |
| POST | `/web/api/catalog/tracks` | 本地批量曲目，保序、缺失跳过 |
| POST | `/web/api/catalog/search/tracks` | 曲目聚合搜索，支持 NDJSON |
| POST | `/web/api/catalog/search/artists` | 歌手聚合搜索，支持 NDJSON |
| POST | `/web/api/catalog/search/albums` | 专辑聚合搜索，支持 NDJSON |
| POST | `/web/api/catalog/artist` | 歌手详情 |
| POST | `/web/api/catalog/artist/albums` | 歌手专辑，每页 50 |
| POST | `/web/api/catalog/artist/tracks` | 歌手曲目 |
| POST | `/web/api/catalog/album` | 专辑与曲目 |
| POST | `/web/api/catalog/boards` | 管理员设为可见的榜单 |
| POST | `/web/api/catalog/board` | 整个榜单 |
| POST | `/web/api/catalog/songlists` | 歌单广场 |
| POST | `/web/api/catalog/songlist` | 在线歌单分页详情 |
| POST | `/web/api/catalog/lyric` | 按曲目 ID 取歌词，可选只读缓存 |
| POST | `/web/api/catalog/lyric/find` | 按歌手和歌名找歌词 |

## 平台与曲目读取

### `GET /catalog/platforms`

没有请求体。响应：

```json
{ "items": [{ "id": "fa", "name": "完整能力平台" }, { "id": "fb", "name": "仅曲目能力平台" }] }
```

只包含当前就绪、管理员启用的搜索平台，顺序就是默认搜索顺序。平台标识符合 `^[a-z][a-z0-9]{1,7}$`。不要在前端写死五个平台。

### `POST /catalog/track`

请求：`{ "id": "tr-fa-song-1", "localOnly": true }`。

- `id` 必填；`localOnly` 可省略，默认 `false`。
- `localOnly: true` 只读临时缓存和永久曲目，不访问任何平台。
- `false` 在本地缺失时调用该曲目的平台详情。

响应：`{ "track": Track }`。本地缺失且只读本地时为 `404 not_found`。

### `POST /catalog/tracks`

请求：`{ "ids": ["tr-fa-song-2", "tr-fa-missing", "tr-fa-song-1"] }`。

响应：`{ "items": [Track, …] }`。最多一万项；保留输入顺序及重复 ID，缺失项跳过，**绝不访问平台**。空数组返回空数组；格式错误的曲目 ID 为 `400 bad_request`。

## 多平台搜索

三个搜索接口共用请求：

```json
{ "query": "测试歌手", "platforms": ["fa", "fb"], "page": 1, "limit": 20, "stream": false }
```

- `query`、`page`、`limit` 必填；搜索词去掉两端空白，最多 1024 UTF-8 字节。空白搜索词返回空结果，不打平台。
- `platforms` 可省略，使用管理员的搜索平台与顺序。显式列表按输入顺序去重，最多 64 项。没有可搜索的平台且查询非空时为 `503 unavailable`。
- `limit: 0` 使用运行时 `searchLimit`，缺省为 20；正数最大 100。曲目每个平台最多这个页长；歌手/专辑每个平台最多 50。
- `stream` 可省略，默认 `false`。它对三种 Web 搜索均有效。
- 各平台并发调用，结果按平台顺序交错：平台一第 1 项、平台二第 1 项、平台一第 2 项、平台二第 2 项……。歌手按规范化姓名跨平台去重；专辑按平台及原始 ID（缺 ID 时按名称和歌手）去重。
- 平台没有歌手/专辑搜索能力时，宿主只调用其曲目搜索并聚合引用；不要求前端自行回落。

### 非流式曲目搜索

`POST /catalog/search/tracks` 响应：

```json
{ "items": [], "failed": ["fc"], "hasMore": false }
```

实际 `items` 为 `Track[]`。只要至少一个平台成功，即使它的成功页为空，整体仍返回 `200`。只有全部平台失败才返回错误。`failed` 顺序与请求平台顺序一致。`hasMore` 表示至少一个成功平台还有下一页。

三种非流式搜索都从首个返回非空结果的平台开始等待 **2.5 秒**宽限期；空成功页和失败不启动计时。到期用已完成结果返回，未完成平台同样列入 `failed`。这些平台在后台继续完成并写入原搜索缓存，再次请求同一查询与页码可命中迟到结果。后台最多保留 16 批、每批移交后最多 15 秒，不占前台准入许可；名额已满或宿主退出时取消剩余等待者。客户端在宽限到期前主动取消仍按原规则中断调用，不转入后台。没有非空结果时仍等待所有平台完成或达到原截止时间。

### 非流式歌手/专辑搜索

`POST /catalog/search/artists` / `POST /catalog/search/albums` 响应：

```json
{ "items": [], "total": null, "hasMore": true, "failed": ["fc"] }
```

实际 `items` 分别为 `ArtistRef[]`、`AlbumRef[]`。`hasMore` 是已成功平台的分页继续标志的并集；宽限到期的未完成平台不代表还有下一页，应根据 `failed` 重试当前页，而不是跳页。部分失败（包括宽限到期）、聚合回落或去重导致总数无法可靠相加时，`total` 为 `null`。全部平台失败时返回错误，不伪装成正常空结果。

### 流式搜索

当 `stream: true`，响应类型为 `application/x-ndjson`，且 `Cache-Control: no-store`。**每个平台完成即一行**，不是单个 JSON 数组，也不保证行的顺序与平台配置相同：

```ndjson
{"platform":"fb","items":[],"error":null}
{"platform":"fc","items":[],"error":{"code":"rate_limited","message":"平台未能返回请求的元数据","retryAfterMs":1000}}
{"platform":"fa","items":[],"error":null}
```

实际成功行的 `items` 是对应搜索类型的对象数组。失败行必有空 `items` 和错误对象；成功空页的 `error` 是 `null`。流式请求在进入工作前拒绝的错误使用普通 JSON 非 2xx；进入流之后的平台失败通过行内 `error` 表示，HTTP 状态保持 `200`，包括全部平台都失败的情况。

前端按换行缓冲解码，不要假定一个网络 chunk 恰好是一整行。用户离开搜索页应取消读取；宿主会在最后一个等待者取消后中断相应平台调用。已完成平台的曲目已经进入一小时写入窗口。

## 歌手与专辑

### `POST /catalog/artist`

请求：`{ "artist": ArtistRef }`。

响应：`{ "artist": ArtistRef, "description": null, "trackCount": null }`。可选信息未知时为 `null`。缺少详情能力的平台由曲目搜索补全可确定的信息，不提前扫描全部专辑。

### `POST /catalog/artist/albums`

请求：`{ "artist": ArtistRef, "page": 1 }`。页码为 `1..1000`。

响应：分页 `AlbumRef`，固定每页最多 50 张。缺少此能力时宿主从该歌手的曲目搜索页聚合，不把搜索返回的其他歌手专辑混入。未知总数为 `null`。

### `POST /catalog/artist/tracks`

请求：`{ "artist": ArtistRef, "limit": 100 }`。`limit` 必填，范围 `1..1000`。

响应：`{ "items": [Track, …] }`。优先已经见过的匹配曲目，不足时搜索相同平台，只保留该歌手匹配的曲目。此接口不代表歌手全部作品目录。

### `POST /catalog/album`

请求：`{ "album": AlbumRef }`。

响应：`{ "album": AlbumRef, "items": [Track, …] }`。平台有专辑能力时直接取完整结果；否则按引用在曲目搜索中精确匹配。没有可用曲目为 `503 unavailable`。该接口没有分页参数，前端不可从它推测平台内部页长。

## 榜单

### `POST /catalog/boards`

请求：`{ "platform": "fa" }` 或 `{}`；省略平台时列出所有管理员设为可见的榜单。

响应：

```json
{
  "items": [{
    "id": "lb-fa-top-a-b", "platform": "fa", "name": "分页榜单",
    "trackCount": 5, "durationMs": 600000, "updatedAt": 1700000000000
  }]
}
```

- ID 恒为 `lb-<platform>-<原始榜单标识>`，原始标识可能含连字符。
- `updatedAt` 是完整快照的内容/名称版本时间，不因重复刷新同一内容而变化。
- **从未取得完整快照**时，为兼容可打开的榜单入口，返回 `trackCount: 1, durationMs: 0, updatedAt: 0`；这里的 1 是入口占位，**不是实际歌曲数**。前端应通过 `updatedAt === 0` 展示“待加载”，不能当作真实一首歌。
- 列表只使用完整快照计算摘要，不用第一页冒充整榜。未加载的可见榜单会后台预热，不阻塞目录返回。

### `POST /catalog/board`

请求：`{ "id": "lb-fa-top-a-b" }`。

响应：`{ "board": Board, "items": [Track, …] }`，其中 `Board` 的形状与上面的单项一致，`items` 是按页序拼接、去重的**整榜**。

- 宿主按平台 `pageSize` 翻页；`pageSize: 0` 表示一次返回全部。
- 仅完整且非空的结果保存快照。提前空页、重复页、总数变化或某页失败不会部分落库。
- 暂时空榜返回 **`503 unavailable`**，不要缓存成成功空歌单。
- 七天内的旧完整快照可以先返回，同时后台刷新；刷新失败保留旧内容，并冷却一分钟。快照不随资料库中同 ID 的曲目元数据更新而悄悄改变。
- 管理员隐藏的榜单详情为 `404 not_found`，不能绕过列表可见性直接读取。

## 歌单广场与在线歌单

### `POST /catalog/songlists`

请求：`{ "platform": "fa", "sortId": null, "tagId": null, "page": 1 }`。

`platform`、`page` 必填；排序/标签可省略或为 `null`，也保留平台使用的空串/`"0"` 等过滤值。响应：

```json
{
  "items": [{ "id": "list-1", "name": "测试在线歌单", "cover": null, "author": null, "description": null, "playCount": null }],
  "total": 1, "hasMore": false
}
```

不支持歌单广场的平台返回 `404 unsupported`，不会把错误伪装成成功空列表。

### `POST /catalog/songlist`

请求：`{ "platform": "fa", "id": "list-1", "page": 1 }`。ID 是平台原始歌单 ID，不是 `pl-…` 宿主歌单 ID，也不是用户分享 URL。

响应：

```json
{
  "items": [], "total": 3, "hasMore": true, "pageSize": 2,
  "info": { "name": "测试在线歌单", "cover": null, "author": null, "description": null }
}
```

实际 `items` 是 `Track[]`。该接口只返回请求页，不自动导入/保存用户歌单。预览或导入调用方按 `hasMore` 和 `pageSize` 继续读取；`pageSize: 0` 表示平台一次给全。写入用户歌单、总数变化的导入处理和导入数量限制属于资料库接口。

## 歌词

### `POST /catalog/lyric`

请求：`{ "trackId": "tr-fa-song-1", "cachedOnly": false }`。`cachedOnly` 可省略，默认 `false`。

响应：`Lyrics`。

- `cachedOnly: true` 只观察成功歌词缓存，不访问曲目平台、音源或自定义接口；没有缓存为 `404 not_found`。
- 普通读取按“平台歌词 → 音源歌词 → 管理员自定义接口”回落；宿主装配时已注入实际 `Sources` 与共用安全 HTTP 出口，没有音源实例或某级暂时无结果时继续后续级。
- 成功且有正文的歌词缓存 6 小时；自定义接口/音源配置变化隔离旧缓存，不让迟到的旧请求污染新结果。

### `POST /catalog/lyric/find`

请求：`{ "artist": "测试歌手", "title": "测试歌曲" }`。两个字段均为字符串；`artist` 可为空表示不限制歌手，`title` 去掉两端空白后必须非空，二者各最多 1024 UTF-8 字节。

响应：`{ "track": Track, "lyrics": Lyrics }`。

优先定位最近已见曲目，再查本地永久曲目，最后在线搜索。必须核对标题和歌手，**不会把搜索首项的翻唱/伴奏/现场版本当作当前歌曲**；此接口不使用换平台匹配里的版本修饰剥离规则。没有匹配曲目为 `404 not_found`。

## 错误、限流与取消

统一 JSON 错误正文：

```json
{ "error": { "code": "busy", "message": "曲库请求过多，请稍后重试", "retryAfterMs": 2000 } }
```

| HTTP | code | 客户端处理 |
|---|---|---|
| 400 | `bad_request` | 修正 JSON、页码、曲目 ID 或引用 |
| 401 | `unauthorized` | 重新登录 |
| 404 | `not_found` | 对象/本地缓存不存在；需要时重新搜索 |
| 404 | `unsupported` | 平台没有这一可选能力 |
| 422 | `limit_exceeded` | 请求体、批次数量或目录页数超限 |
| 429 | `rate_limited` | 上游平台限频，使用可选 `retryAfterMs` |
| 502 | `upstream` | 平台出错、响应不合格或分页不完整 |
| 503 | `busy` | 全局准入队列满或等待超时，稍后重试 |
| 503 | `unavailable` | 没有启用平台、暂时空榜/空专辑等 |
| 504 | `timeout` | 上游超过截止时间 |
| 500 | `internal` | 宿主内部错误 |

重请求跨 Web 和服务插件共享全局 16 并发 / 32 排队，最多等待 2 秒；实际上游工作另有 32 并发 / 64 排队。没有用户身份的服务插件曲库协议不会被错误地按插件等同为某个用户。平台请求按搜索 15 秒、歌词 8 秒、其他 45 秒下发截止时间；有自定义回落时会给后续级保留更短的等待预算。

相同请求的非取消、非超时平台失败缓存 30 秒，命中不续期；反复点击不能强制刷新它。普通请求/流取消只撤销自己的等待；所有等待者退出后才取消共享平台工作。已经开始的完整榜单在 45 秒预算内继续完成，宿主退出则统一取消并回收。
