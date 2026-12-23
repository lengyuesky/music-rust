# lxsc 插件协议规范（协议主版本 1）

本文是宿主与插件之间的唯一契约。宿主、插件开发库、官方插件、第三方插件都以本文为准。

## 1. 总览

- **宿主**（`lxsc`）：纯 Rust 的单个可执行文件。负责 HTTP 入口、用户与曲库数据、音源调度、可播放性检查、音频交付、`/web` 控制台、插件的安装与进程管理。宿主不含 JS 引擎。
- **插件**：独立的原生可执行文件，由宿主作为子进程启动。任何语言都可以写；官方提供 Rust 开发库 `lxsc-plugin-sdk`。
- 插件分三类，一个插件只属于一类：

| 类型 `kind` | 谁调谁 | 职责 |
|---|---|---|
| `source` 音源 | 宿主 → 插件 | 对「一首曲目 + 一个音质」给出播放地址；可选提供歌词、封面 |
| `platform` 平台 | 宿主 → 插件 | 音乐平台的元数据：搜索、榜单、歌单、专辑、歌手、曲目信息、歌词、封面 |
| `service` 服务 | 客户端 → 宿主 → 插件；插件 → 宿主 | 把一种对外协议翻译成宿主能力调用 |

- 宿主永远不把音频字节交给插件，也永远不把自己保存的用户口令交给插件。客户端在登录时提交的凭据会经过服务插件，插件应原样转交宿主校验，不得保存。

## 2. 插件包与清单

### 2.1 安装目录

```
<data_dir>/plugins/
  sources/<id>/
  platforms/<id>/
  services/<id>/
```

每个 `<id>/` 目录就是一个解开的插件包：

```
plugin.json                 清单
bin/linux-amd64/<可执行文件>
bin/linux-arm64/<可执行文件>
...                         插件自带的只读资源（可选）
```

插件包是上述目录内容打成的 `.tar.gz`（根下直接是 `plugin.json`）。宿主解包时拒绝绝对路径、`..`、符号链接和设备文件，解包总大小上限 256 MiB。

目录名必须等于清单里的 `id`，所在的类型目录必须与清单里的 `kind` 对应，否则宿主拒绝加载。

宿主启动时扫描这三个目录。第一次见到的插件自动登记并启用；之后的启用状态以管理员在 `/web` 里的设置为准。

### 2.2 清单 `plugin.json`

```jsonc
{
  "id": "lx",                    // ^[a-z][a-z0-9-]{1,31}$，全局唯一；host 与 web 为保留字，不可使用
  "name": "洛雪音源",
  "version": "0.1.0",            // semver
  "kind": "source",              // source | platform | service
  "protocol": 1,                 // 协议主版本；与宿主不一致则拒绝加载
  "description": "运行洛雪音源脚本",
  "homepage": "https://…",       // 可选
  "entry": {                     // 目标平台 → 包内相对路径
    "linux-amd64": "bin/linux-amd64/lxsc-plugin-lx",
    "linux-arm64": "bin/linux-arm64/lxsc-plugin-lx"
  },
  "settings": [ /* 见 2.3，可为空 */ ],

  // 以下三块按 kind 三选一
  "source":   { /* 见 5.1 */ },
  "platform": { /* 见 6.1 */ },
  "service":  { /* 见 7.1 */ }
}
```

目标平台名固定为 `<os>-<arch>`，首版只有 `linux-amd64` 与 `linux-arm64`。清单里没有本机平台的条目时，宿主拒绝安装。

### 2.3 设置项与表单字段

插件的设置项、音源实例的表单字段共用同一种字段描述，由 `/web` 自动渲染：

```jsonc
{
  "key": "apiKey",               // ^[a-zA-Z][a-zA-Z0-9_]{0,63}$
  "label": "API 密钥",
  "type": "secret",              // string | secret | number | boolean | select
  "required": true,
  "default": null,
  "help": "在 chksz.com 申请",   // 可选
  "options": [{ "value": "a", "label": "A" }],  // 仅 select
  "min": 0, "max": 100           // 仅 number，可选
}
```

`secret` 字段只写不读：宿主对 `/web` 只回报「已设置 / 未设置」，但会把真实值下发给插件；宿主落盘时对它加密。

下发给插件的 `settings` 只含清单里声明过的键。管理员没有设置且清单没有给出非空 `default` 的键不会出现，插件应把缺失的键当作「未设置」。

### 2.4 索引文件

仓库里 `plugins/index.json` 是官方索引，第三方索引格式相同：

```jsonc
{
  "index": 1,
  "plugins": [{
    "id": "lx", "kind": "source", "name": "洛雪音源", "description": "…",
    "versions": [{
      "version": "0.1.0", "protocol": 1,
      "url": "https://github.com/…/releases/download/…/lx-0.1.0.tar.gz",
      "sha256": "…", "size": 1234567
    }]
  }]
}
```

一个插件的一个版本（同一协议主版本）只有一个 `url`、一个 `sha256` 和一个 `size`，不按架构拆成多个下载条目。官方发布的 `.tar.gz` 同时包含 `linux-amd64`、`linux-arm64` 两个二进制，并保留这两个 `entry`；宿主按本机架构选择入口。

`versions` 可以是空数组 `[]`。首个 Rust Release 发布前，仓库索引列出六个官方插件的说明但不填版本，避免使用伪造摘要或不存在的下载链接；宿主正常解析空数组，只是没有可安装的兼容版本。发布工作流用 `scripts/package-plugin` 和 `scripts/generate-plugin-index.mjs` 从真实产物生成版本条目，上传 Release 的 `index.json`，稳定发布后直接把新版本合入 `main/plugins/index.json`；需要固定某次发布时可用 `LXSC_PLUGIN_INDEX` 指向该 Release 索引。

从索引安装时强制校验 `sha256` 与压缩包 `size`，并核对包内 `id`、`kind`、`version`。索引要求 `index: 1`、唯一插件 `id`、合法 SemVer、64 位十六进制 SHA-256，版本与协议组合不能重复，下载地址只能是无凭据、无片段的 HTTP/HTTPS URL。经任意 URL 或手动上传安装时不校验哈希，但宿主在落盘前向管理员展示 `id`、`name`、`version`、`kind`、来源地址，管理员确认后才安装。

## 3. 进程生命周期

### 3.1 启动

宿主在插件目录为工作目录启动 `entry` 指向的可执行文件，不带参数，环境变量只有以下几项（其余全部清空）：

| 变量 | 含义 |
|---|---|
| `LXSC_PLUGIN_ID` | 插件 `id` |
| `LXSC_PLUGIN_SOCKET` | 插件必须监听的 Unix 套接字路径（文件尚不存在，由插件创建） |
| `LXSC_HOST_SOCKET` | 宿主能力接口所在的 Unix 套接字路径 |
| `LXSC_PLUGIN_TOKEN` | 本次启动的一次性令牌，双向鉴权都用它 |
| `LXSC_PROTOCOL` | 宿主的协议主版本，当前为 `1` |
| `LXSC_LOG_LEVEL` | `error` `warn` `info` `debug` |

- 插件的标准输入是一条由宿主持有的管道。**插件读到标准输入结束（EOF）必须立刻退出**，以保证宿主意外死亡时不留孤儿进程。
- 插件的标准输出与标准错误按行并入宿主日志。每行若是 `{"level":"…","msg":"…",…}` 形式的 JSON 则按结构化日志处理，否则整行当作 `info`。

### 3.2 就绪与握手

插件监听好套接字后，宿主调用 `GET /v1/handshake`（最多等 10 秒，期间每 100 毫秒重试连接）。响应：

```jsonc
{
  "protocol": 1,
  "id": "lx", "version": "0.1.0", "kind": "source"
}
```

`id`、`version`、`kind` 与清单不一致，或 `protocol` 与宿主不一致，宿主终止该插件并标记为故障。

握手成功后宿主调用 `POST /v1/configure` 下发运行配置，插件返回 `204` 后才算就绪：

```jsonc
{
  "settings": { "apiKey": "…" },      // 按清单 settings 的 key
  "network": {
    "proxy": "socks5h://127.0.0.1:1080", // 上游代理，可为 null
    "allowPrivate": false,               // 是否允许请求内网与本机地址
    "maxConcurrent": 8,                  // 对外请求并发上限
    "timeoutMs": 60000,                  // 单次请求上限
    "maxBodyBytes": 67108864             // 响应体上限
  }
}
```

`network` 的可调项为一个布尔值 `allowPrivate`（默认 `false`）和三个数值项：`maxConcurrent`（默认 `8`）、`timeoutMs`（默认 `60000`）、`maxBodyBytes`（默认 `67108864`）。这四项由宿主运行时设置 `networkAllowPrivate`、`networkMaxConcurrent`、`networkTimeoutMs`、`networkMaxBodyBytes` 调整；`proxy` 仍来自启动配置 `proxy` / `LXSC_PROXY`，不是运行时设置。`allowPrivate` 为 `false` 时，对外请求的目标主机名由插件在本地解析并逐跳校验（含每次重定向），只把校验过的地址交给上游代理；因此这种模式下 `socks5h` 的远端解析不生效，HTTP 代理须支持 `CONNECT`。这项限制只约束经开发库的 HTTP 客户端发出的请求，不是进程级沙箱。

设置或网络配置变更时宿主会再次调用 `POST /v1/configure`，插件应即时生效。

### 3.3 运行期

- 宿主每 15 秒调用一次 `GET /v1/health`，期望 `204`。连续 3 次失败或进程退出视为崩溃。
- 崩溃后宿主按 1 秒、5 秒、30 秒、2 分钟的间隔重启；10 分钟内第 5 次崩溃则标记为「故障」并停止重试，直到管理员在 `/web` 手动重启或重装。
- 「故障」状态会落库，宿主自身重启后仍然保持；崩溃计数只在内存里，宿主重启即清零。
- 重启后宿主会重新握手、重新下发配置；对音源插件还会重新装载全部已启用的实例。插件不得假设进程内状态能跨重启保留。

### 3.4 停止

宿主调用 `POST /v1/shutdown`（插件回 `204` 后应在 3 秒内退出），超时后关闭其标准输入并发 `SIGTERM`，再过 2 秒发 `SIGKILL`。停用、卸载、升级都先走这一流程。

## 4. 传输与通用约定

### 4.1 传输

- 双向都是 Unix 套接字上的 HTTP/1.1，请求体与响应体为 UTF-8 JSON（服务插件的客户端流量除外，见第 7 节）。
- 宿主调插件：连 `LXSC_PLUGIN_SOCKET`。插件调宿主：连 `LXSC_HOST_SOCKET`。
- 双向的每个请求都带 `Authorization: Bearer <LXSC_PLUGIN_TOKEN>`，收到不带或不匹配令牌的请求一律回 `401`。宿主据令牌识别调用方是哪个插件。
- 套接字文件权限为 `0600`。
- 所有路径以 `/v1/` 开头；宿主侧能力接口以 `/v1/host/` 开头。
- 二进制数据在 JSON 里一律用标准 base64 字符串，字段名以 `B64` 结尾。
- 时间一律是 Unix 毫秒时间戳（整数）；时长一律是毫秒（整数）。字段名用小驼峰。
- 接收方必须忽略不认识的字段。主版本内只允许新增可选字段、新增接口、新增错误码。

### 4.2 截止时间与取消

宿主调插件时可带请求头 `X-Lxsc-Deadline-Ms: <剩余毫秒>`。插件应在该时间内返回，超时由宿主直接断开连接；**连接断开即表示取消**，插件应尽快中止该请求对应的工作（含 JS 执行与进行中的对外请求）。

### 4.3 错误

非 2xx 响应的正文：

```jsonc
{ "error": { "code": "rate_limited", "message": "给人看的说明", "retryAfterMs": 30000 } }
```

`code` 是稳定的机器可读标识，判断错误种类一律以它为准，HTTP 状态码只是辅助（同一个 `code` 在个别接口上的状态码可能不同，以该接口的表格为准）；`message` 只用于日志与界面；`retryAfterMs` 可选。通用错误码：

| `code` | HTTP | 含义 |
|---|---|---|
| `bad_request` | 400 | 请求格式错误 |
| `unauthorized` | 401 | 令牌错误 |
| `not_found` | 404 | 对象不存在 |
| `unsupported` | 404 | 该插件不提供这个接口或这个能力 |
| `timeout` | 504 | 超过截止时间 |
| `busy` | 503 | 过载，稍后再试 |
| `internal` | 500 | 其它错误 |

各类插件的专用错误码见对应章节。接收方遇到不认识的 `code` 按 `internal` 处理。

### 4.4 公共数据类型

**平台标识** `platform`：`^[a-z][a-z0-9]{1,7}$`，由平台插件在清单里声明（如 `wy`、`tx`、`kw`、`kg`、`mg`）。两个已启用的平台插件声明同一个标识时，后启用者被拒绝。

**音质** `quality`，从低到高：

| 取值 | 档次 | 说明 |
|---|---|---|
| `128k` | 1 | |
| `192k` | 2 | |
| `320k` | 3 | |
| `flac` | 4 | |
| `flac24bit` | 5 | `hires` 是它的别名，接收方一律归一成 `flac24bit` |
| `master` `atmos` `atmos_plus` `dolby` | 6 | 平台特有档，彼此不分高低 |

**曲目** `Track`：

```jsonc
{
  "id": "tr-wy-186016",            // 宿主的曲目标识，恒为 tr-<platform>-<key>
  "platform": "wy",
  "key": "186016",                 // 平台内的曲目键，^[A-Za-z0-9_-]{1,128}$
  "name": "晴天",
  "artists": [{ "name": "周杰伦", "id": "6452" }],   // 至少一项；id 可缺
  "album": { "name": "叶惠美", "id": "18905" },       // 可为 null；id 可缺
  "durationMs": 269000,            // 0 表示未知
  "cover": "https://…",            // 可为 null
  "qualities": ["128k", "320k", "flac"],             // 空数组表示未知
  "extra": { }                     // 平台附带数据，见下
}
```

- 各方向上的必填性：

  | 方向 | `id` | `extra` |
  |---|---|---|
  | 平台插件 → 宿主 | 不填，宿主据 `platform` 与 `key` 生成 | 必填 |
  | 宿主 → 音源插件、平台插件 | 有 | 有 |
  | 宿主 → 服务插件 | 有 | 不带 |

- `extra` 是平台插件产生、音源插件消费的数据，宿主原样保存和转交，不解读。它的格式约定为**洛雪扁平 `musicInfo`**：即洛雪 musicSdk 搜索结果里的一项（`source`、`name`、`singer`、`songmid`、`albumName`、`albumId`、`interval`、`img`、`types`、`_types`，以及各平台私有的 `hash`、`strMediaMid`、`albumMid`、`songId`、`copyrightId`、`lrcUrl`、`mrcUrl`、`trcUrl` 等）。不产生这种格式的平台插件可以给出别的内容，但只有理解它的音源插件能为这个平台取链。

**歌手引用** `ArtistRef`：`{ "platform": "wy", "id": "6452", "name": "周杰伦", "avatar": null, "albumCount": null }`，`id` 可缺（有的平台只有名字）。

**专辑引用** `AlbumRef`：`{ "platform": "wy", "id": "18905", "name": "叶惠美", "artist": "周杰伦", "artistId": null, "cover": null, "publishTime": null, "trackCount": null }`，`id` 可缺。

宿主不为歌手和专辑发放标识。服务插件需要把它们放进自己协议的 ID 里时，自行编码这两个引用对象（或存进 8.8 的私有存储）。

**歌词** `Lyrics`：

```jsonc
{ "lyric": "[00:00.00]…", "tlyric": null, "rlyric": null, "lxlyric": null }
```

`lyric` 是 LRC 原文；`tlyric` 翻译、`rlyric` 罗马音、`lxlyric` 逐字歌词，均可为 `null`。`lyric` 与 `lxlyric` 至少一个非空。

**分页**：请求带 `page`（从 1 开始）与 `limit`；响应为 `{ "items": […], "total": 123, "hasMore": true }`，`total` 未知时为 `null`。

## 5. 音源插件

音源插件回答一个问题：「这个实例，对这首曲目、这个音质，给出什么播放地址」。排序、评分、冷却、竞速、降档、换平台、兜底的先后顺序全部由宿主决定，插件不做重试、不做降档、不缓存地址。

### 5.1 清单

```jsonc
"source": {
  "role": "normal",              // normal 或 fallback；只是插件自述的建议用途，宿主调度不读取
  "instances": "multiple",       // multiple：管理员可建多个实例；single：启用插件时宿主自动建唯一实例
  "instance": {
    "payload": {                 // 实例的主体内容；不需要则为 null
      "label": "音源脚本",
      "accept": [".js"],         // /web 上传时的扩展名过滤
      "maxBytes": 8388608,
      "urlImport": true          // 允许从 URL 导入并由宿主每日检查更新
    },
    "fields": [ /* 2.3 的字段描述，可为空 */ ]
  }
}
```

洛雪插件：`role=normal`、`instances=multiple`、有 `payload`、无 `fields`。ChKSz 插件：`role=fallback`、`instances=single`、`payload=null`、`fields=[apiKey(secret)]`。

清单里的 `role` 只说明插件的建议用途，不决定调度：新实例一律是主力，是否作为兜底由宿主管理员按实例指定。管理员指定的角色只影响宿主的选源顺序，不会下发给插件，也不改变实例内容指纹。

实例的内容（`payload` 字节与 `fields` 值）、启用状态、来源 URL、更新状态都存在宿主。插件只负责把内容装载成可调用的实例。

### 5.2 装载与卸载

宿主用自己生成的不透明句柄（`handle`，`^[A-Za-z0-9_-]{1,64}$`）标识一次装载。同一实例的内容每变一次，宿主就换一个新句柄。

**装载** `PUT /v1/source/instances/{handle}`

```jsonc
// 请求
{ "payloadB64": "…", "fields": { "apiKey": "…" } }   // 清单里 payload 为 null 时不带 payloadB64

// 响应 200
{
  "meta": {                       // 全部可选；宿主用它在 /web 展示
    "name": "某某音源", "description": "…", "version": "1.2.0",
    "author": "…", "homepage": "https://…"
  },
  "capabilities": [               // 至少一项
    { "platform": "wy", "actions": ["musicUrl", "lyric", "pic"], "qualities": ["128k", "320k", "flac"] }
  ]
}
```

- `actions` 取值：`musicUrl`、`lyric`、`pic`。`qualities` 只对 `musicUrl` 有意义，取值见 4.4。
- 宿主给装载的截止时间是 15 秒。
- 失败返回 `load_failed`（HTTP 422），`message` 说明原因；此时插件不得留下半装载的状态。
- 对已存在的句柄重复装载：用新内容整体替换。

**卸载** `DELETE /v1/source/instances/{handle}`，返回 `204`；句柄不存在也返回 `204`。卸载时该实例进行中的调用应被中止。截止时间 8 秒。

**更新实例（先验证后切换）**由宿主编排：用新句柄装载新内容 → 成功后把后续调用切到新句柄 → 卸载旧句柄。装载失败则旧句柄原样保留。插件不需要为此做任何特殊处理，只需保证不同句柄互不影响。

插件进程重启后没有任何实例，宿主会把全部已启用的实例重新装载一遍。

### 5.3 取链

`POST /v1/source/instances/{handle}/music-url`

```jsonc
// 请求
{
  "track": { /* 曲目对象，见 4.4；含平台附带数据 extra */ },
  "quality": "320k"
}

// 响应 200
{
  "url": "https://…",            // 必须是 http 或 https，长度不超过 2048
  "quality": "320k"              // 可选；插件确知实际音质与请求不同时才填
}
```

- 宿主给的截止时间通常是 4 秒。
- 插件只需返回地址，不要自己探测地址是否可播放；可播放性由宿主检查，结果会计入该实例的评分。
- 返回的地址不得包含实例的密钥类字段值（`fields` 里 `secret` 类型的值）。宿主会检查，命中则当作 `invalid_response` 处理。

### 5.4 歌词与封面（可选）

仅当实例在 `capabilities` 里声明了对应动作时宿主才会调用。截止时间各 8 秒。

`POST /v1/source/instances/{handle}/lyric`，请求 `{ "track": {…} }`，响应：

```jsonc
{ "lyric": "[00:00.00]…", "tlyric": null, "rlyric": null, "lxlyric": null }
```

格式见 4.4 的 `Lyrics`。

`POST /v1/source/instances/{handle}/pic`，请求 `{ "track": {…} }`，响应 `{ "url": "https://…" }`。

### 5.5 错误码

| `code` | HTTP | 含义 | 宿主的处理 |
|---|---|---|---|
| `no_quality` | 404 | 这首曲目没有所请求的音质 | 不算实例失败；该候选作废，继续别的音质或别的实例 |
| `not_found` | 404 | 这个实例找不到这首曲目 | 同上 |
| `auth` | 403 | 实例的凭据失效或被上游拒绝 | 记强失败 |
| `rate_limited` | 429 | 被上游限流；应带 `retryAfterMs` | 按该时长暂停调用此实例，上限 5 分钟 |
| `upstream` | 502 | 上游出错或返回了无法理解的内容 | 记强失败 |
| `invalid_response` | 502 | 实例给出的结果不合格（地址格式不对等） | 记强失败 |
| `timeout` | 504 | 未在截止时间内完成 | 记强失败；连续超时会被暂停 |
| `load_failed` | 422 | 仅装载接口使用 | 实例标记为装载失败 |
| `instance_not_loaded` | 409 | 句柄不存在 | 宿主重新装载后重试一次 |

取链错误可在 `reason` 中附带细分原因，宿主只保留下列取值，其它一律丢弃；调度仍只按 `code` 处理，`reason` 仅用于诊断事件和测试取链提示：

| `reason` | 典型 `code` | 含义 |
|---|---|---|
| `private_address` | `upstream` | 上游域名解析到私网或保留地址，被出站安全策略拦截（常见于代理软件的 fake-ip 模式） |
| `service_unavailable` | `upstream` | 上游服务明确表示暂停、熔断或暂时不可用 |
| `quota_exhausted` | `rate_limited` | 上游账户调用额度已用尽 |

## 6. 平台插件

平台插件提供音乐平台的元数据。它负责把平台接口的返回归一化成 4.4 的类型；缓存、多平台合并、换平台匹配、歌词与封面的多级回落都由宿主做，插件不缓存、不重试。

### 6.1 清单

```jsonc
"platform": {
  "platforms": [
    {
      "id": "wy", "name": "网易云",
      "capabilities": ["search.tracks", "search.artists", "search.albums", "track",
                       "boards", "songlists", "artist", "artist.albums", "album", "lyric", "pic"]
    },
    { "id": "kw", "name": "酷我",
      "capabilities": ["search.tracks", "track", "boards", "songlists", "album", "lyric", "pic"] }
  ]
}
```

一个插件可以提供多个平台。`search.tracks` 与 `track` 是必备能力，其余可选；宿主只调用已声明的能力，缺失的由宿主回落（例如没有 `search.artists` 时，宿主用曲目搜索结果聚合出歌手）。

### 6.2 接口

路径均为 `POST /v1/platform/{platform}/<下表路径>`。

| 能力 | 路径 | 请求 | 响应 |
|---|---|---|---|
| `search.tracks` | `search/tracks` | `{ query, page, limit }` | 分页的 `Track` |
| `search.artists` | `search/artists` | `{ query, page, limit }` | 分页的 `ArtistRef` |
| `search.albums` | `search/albums` | `{ query, page, limit }` | 分页的 `AlbumRef` |
| `track` | `track` | `{ key }` | `Track` |
| `boards` | `boards` | `{}` | `{ items: [{ id, name }] }` |
| `boards` | `board/tracks` | `{ id, page }` | 分页的 `Track`，另带 `pageSize`（本平台每页条数，`0` 表示一次给全） |
| `songlists` | `songlists` | `{ sortId, tagId, page }`，前两项可为 `null` | 分页的 `{ id, name, cover, author, description, playCount }` |
| `songlists` | `songlist` | `{ id, page }` | 分页的 `Track`，另带 `info: { name, cover, author, description }` 与 `pageSize` |
| `artist` | `artist` | `{ artist: ArtistRef }` | `{ artist: ArtistRef, description, trackCount }` |
| `artist.albums` | `artist/albums` | `{ artist: ArtistRef, page, limit }` | 分页的 `AlbumRef` |
| `album` | `album` | `{ album: AlbumRef }` | `{ album: AlbumRef, items: [Track] }` |
| `lyric` | `lyric` | `{ track: Track }` | `Lyrics` |
| `pic` | `pic` | `{ track: Track }` | `{ url }` |

- 所有返回的 `Track` 都要带 `extra`；`lyric` 与 `pic` 的请求里宿主会把 `extra` 原样带回。
- `id` 类字段是平台内的原始标识（字符串），不带平台前缀。
- 宿主给的截止时间：搜索 15 秒、歌词 8 秒、其余 45 秒。

### 6.3 错误码

| `code` | HTTP | 含义 |
|---|---|---|
| `not_found` | 404 | 对象不存在 |
| `unsupported` | 404 | 该平台不提供此能力 |
| `rate_limited` | 429 | 被平台限流，可带 `retryAfterMs` |
| `upstream` | 502 | 平台出错或返回了无法理解的内容 |
| `timeout` | 504 | 未在截止时间内完成 |

宿主把非取消、非超时的失败缓存 30 秒，期间同一请求不再打到插件。

## 7. 服务插件

### 7.1 清单

```jsonc
"service": {
  "segment": "subsonic",           // 默认路径段，^[a-z][a-z0-9-]{0,31}$；管理员可在 /web 改名
  "rootPaths": ["/rest"],          // 无路径段访问时占用的根路径前缀；可为空数组
  "label": "Subsonic / OpenSubsonic"
}
```

### 7.2 挂载与路由

一个启用的服务插件同时挂在两处：

1. `/<segment>/…`：总是存在。
2. `rootPaths` 里的每个前缀：管理员可整体关闭「根路径挂载」。

`rootPaths` 的每一项是以 `/` 开头、不以 `/` 结尾的路径前缀，由一到四个 `^[A-Za-z0-9._~-]+$` 的路径段组成（不得是 `.` 或 `..`），按整段、区分大小写地匹配未解码的请求路径（`/rest` 匹配 `/rest` 与 `/rest/…`，不匹配 `/restful`）。

保留前缀：`/web`、`/healthz`。任何 `segment` 或 `rootPaths` 与保留前缀、或与另一个已启用插件的 `segment` / `rootPaths` 相同或互为前缀时，后启用者被拒绝启用。关闭了根路径挂载的插件不占用它的 `rootPaths`。宿主启动时按「已登记为启用的在先，其余按 `id` 字典序」逐个启用，冲突者保持停用并在 `/web` 提示。访问 `/` 时宿主跳转到 `/web/`。

匹配顺序：保留前缀 → 各插件的 `/<segment>` → 各插件的 `rootPaths` → `404`。

### 7.3 请求转发

宿主把命中的客户端请求原样（方法、查询串、请求头、请求体流）转发到插件套接字，只做三处改动：

- **路径**：经 `/<segment>/…` 进来的请求去掉 `/<segment>`；经根路径进来的不变。所以插件看到的路径永远是它自己声明的根相对路径（例如 `/rest/ping.view`）。
- **删除** 客户端带来的所有 `X-Lxsc-*` 头、`Forwarded`、`X-Forwarded-*`、`X-Real-IP`。
- **添加**：

| 请求头 | 含义 |
|---|---|
| `X-Lxsc-Token` | 插件令牌。客户端自己的 `Authorization` 头原样保留，所以转发的客户端流量用这个头鉴权，不用 4.1 的 `Authorization` |
| `X-Lxsc-Request-Id` | 请求标识，用于日志关联；调用宿主能力时应带回 |
| `X-Lxsc-Mount` | 请求进入时的挂载前缀：`/subsonic` 或空串（根路径） |
| `X-Lxsc-Client-Ip` | 宿主认定的客户端地址（已按可信代理配置处理） |
| `X-Lxsc-Secure` | `1` 表示客户端经 HTTPS 访问，否则 `0` |
| `X-Lxsc-Origin` | 客户端访问用的 `scheme://host[:port]` |

插件在响应里生成指向自己的地址时，必须用 `X-Lxsc-Mount` 作前缀（例如 `<mount>/music/api/v1/track/stream?…`），需要绝对地址时再加 `X-Lxsc-Origin`。

转发细则：

- 逐跳头（`Connection`、`Keep-Alive`、`Transfer-Encoding`、`TE`、`Trailer`、`Upgrade`、`Proxy-*`）不转发；不支持 `CONNECT` 与协议升级（WebSocket）。
- 请求体上限 16 MiB；读写空闲超过 30 秒断开；插件 30 秒内没有给出响应头时宿主回 `504`。
- `X-Lxsc-Origin` 的主机部分取请求的 `Host` 头，不采信 `X-Forwarded-Host`；协议部分在连接来自可信代理时取 `X-Forwarded-Proto`。

### 7.4 响应

插件返回普通 HTTP 响应时，宿主原样回给客户端（流式转发，删除所有 `X-Lxsc-*` 响应头）。

插件要让宿主**交付音频**时，返回：

```
HTTP/1.1 200 OK
X-Lxsc-Deliver: <ticket>
```

正文必须为空。宿主丢弃这条响应，用票据对应的已验证播放结果接管客户端连接：按运行时设置做 `302` 跳转或代理转发，自行处理 `Range`、`If-Range`、`HEAD`，并在传输失败时向调度反馈。票据来自 `POST /v1/host/playback/prepare`（见 8.6），只能使用一次，且只能由申请它的插件使用。

可选的响应头 `X-Lxsc-Deliver-Disposition: attachment; filename*=…` 会被宿主原样作为 `Content-Disposition` 输出（下载场景用）。

同样的机制用于封面：`X-Lxsc-Deliver-Cover: <ticket>`（票据来自 `POST /v1/host/cover/prepare`）。

### 7.5 插件自身的接口

服务插件除 `handshake` / `configure` / `health` / `shutdown` 外不需要实现其它 `/v1/` 接口。`/v1` 前缀在插件套接字上为宿主保留。转发客户端流量时，若根相对路径的第一段是 `v1` 或 `_c`，宿主在前面加一段 `/_c`（`/v1/x` → `/_c/v1/x`，`/_c/x` → `/_c/_c/x`）；插件一侧去掉开头的一段 `/_c` 即得原路径，开发库会自动完成。

## 8. 宿主能力接口

插件经 `LXSC_HOST_SOCKET` 调用。除注明外都是 `POST`，路径前缀 `/v1/host`，请求与响应都是 JSON 对象。

- **音源插件与平台插件**只能调用 8.1 与 8.8。
- **服务插件**可以调用全部。带 `userId` 的接口由宿主做权限判断：插件负责证明「这个请求是谁发的」（经 8.2 认证），宿主负责判断「这个用户能不能做这件事」。
- 处理客户端请求期间发起的调用应带上 `X-Lxsc-Request-Id`，用于日志关联；8.6、8.7 必须带，且必须是宿主转给本插件、尚未结束的那个请求的标识，否则返回 `bad_request`。
- 请求体上限 8 MiB。

专用错误码：

| `code` | HTTP | 含义 |
|---|---|---|
| `wrong_credentials` | 401 | 用户名、口令或密钥不对 |
| `rate_limited` | 429 | 认证尝试过多，带 `retryAfterMs` |
| `forbidden` | 403 | 该用户无权进行此操作 |
| `conflict` | 409 | 版本不一致（对象已被别处修改） |
| `limit_exceeded` | 422 | 超出数量或大小上限 |
| `unavailable` | 503 | 暂时拿不到结果，可带 `retryAfterMs` 与 `reason` |

### 8.1 基本信息

| 路径 | 请求 | 响应 |
|---|---|---|
| `GET /info` | — | `{ version, protocol, serverId, serverName }`；`serverId` 是安装时生成的 32 位十六进制串，永不改变 |
| `GET /settings` | — | `{ defaultQuality, searchLimit, publicPlaylists, platforms: [{ id, name }] }`；`platforms` 是当前启用的搜索平台及其顺序 |

### 8.2 认证与用户

`User`：`{ id, name, isAdmin, quality, createdAt, credentialVersion }`。`credentialVersion` 是不透明字符串，口令一变它就变；插件自己维护会话时应保存它，并在每次请求时用 `users/get` 复核，不一致即视为会话失效。

| 路径 | 请求 | 响应 |
|---|---|---|
| `/auth/verify` | 见下 | `{ user: User }` |
| `/users/get` | `{ userId }` | `{ user: User }` |
| `/users/list` | `{}` | `{ items: [User] }` |

`/auth/verify` 的请求：

```jsonc
{
  "method": "password",          // password | subsonic-token | sha256 | api-key
  "username": "alice",           // api-key 时不带
  "password": "…",               // password：明文
  "token": "…", "salt": "…",     // subsonic-token：token = md5(口令 + salt) 的十六进制
  "digest": "…",                 // sha256：口令的 SHA-256 十六进制
  "apiKey": "…"                  // api-key
}
```

宿主完成比对与限频（按账号和 `X-Lxsc-Request-Id` 对应的客户端地址）。

### 8.3 曲库（元数据）

宿主在这里做多平台合并、缓存与回落。**凡宿主返回过的曲目，其 `id` 在之后 1 小时内可直接用于任何写接口**，宿主会在写入时把元数据落库；已落库的曲目永久可用。

| 路径 | 请求 | 响应 |
|---|---|---|
| `/catalog/track` | `{ id, localOnly? }` | `{ track }`；`localOnly` 为真时不访问平台 |
| `/catalog/tracks` | `{ ids }` | `{ items: [Track] }`，保序，查不到的跳过，不访问平台 |
| `/catalog/search/tracks` | `{ query, platforms?, page, limit, stream? }` | 见下 |
| `/catalog/search/artists` | `{ query, platforms?, page, limit }` | 分页的 `ArtistRef` |
| `/catalog/search/albums` | `{ query, platforms?, page, limit }` | 分页的 `AlbumRef` |
| `/catalog/artist` | `{ artist: ArtistRef }` | `{ artist: ArtistRef, description, trackCount }` |
| `/catalog/artist/albums` | `{ artist: ArtistRef, page }` | 分页的 `AlbumRef`，每页 50 |
| `/catalog/artist/tracks` | `{ artist: ArtistRef, limit }` | `{ items: [Track] }` |
| `/catalog/album` | `{ album: AlbumRef }` | `{ album: AlbumRef, items: [Track] }` |
| `/catalog/boards` | `{ platform? }` | `{ items: [{ id, platform, name, trackCount, durationMs, updatedAt }] }`；只含管理员设为可见的榜单；`id` 形如 `lb-<platform>-<原始标识>`；从未加载过完整快照的榜单以 `trackCount: 1, durationMs: 0, updatedAt: 0` 占位，保持入口可打开，`1` 不是真实曲目数 |
| `/catalog/board` | `{ id }` | `{ board, items: [Track] }`（整榜）；榜单暂时为空时返回 `unavailable` |
| `/catalog/songlists` | `{ platform, sortId?, tagId?, page }` | 同 6.2 |
| `/catalog/songlist` | `{ platform, id, page }` | 同 6.2 |
| `/catalog/lyric` | `{ trackId, cachedOnly? }` | `Lyrics` |
| `/catalog/lyric/find` | `{ artist, title }` | `{ track, lyrics: Lyrics }`；按歌手与歌名找最匹配的曲目 |

`/catalog/search/tracks`：不带 `platforms` 时用管理员设置的搜索平台。`stream` 为假时返回 `{ items, failed: [platform…] }`，各平台结果按平台顺序交错合并；全部平台失败才返回错误。三种非流式搜索从首个非空成功页开始等待 2.5 秒宽限期，空成功页或失败不计时；到期未完成的平台按请求顺序列入 `failed`，有分页总数的响应中 `total` 为 `null`。`hasMore` 仍只表示已成功平台还有下一页，迟到平台应重试当前页。未完成平台在独立有界后台继续写入搜索缓存（最多 16 批、移交后最多 15 秒，名额已满或宿主退出则取消）；到期前客户端主动取消不转后台。`stream` 为真时不应用宽限期，响应是 `application/x-ndjson`，每个平台完成即输出一行 `{ "platform": "wy", "items": […], "error": null }`；该平台失败时 `items` 为空数组，`error` 是 4.3 的错误对象（`{ "code": …, "message": … }`）。

### 8.4 用户资料库

`Playlist`：`{ id, ownerId, ownerName, name, comment, public, coverId, trackCount, durationMs, createdAt, updatedAt, revision, trackIds? }`。`trackIds` 只在 `/playlists/get` 里返回。`revision` 与请求中的 `expectedRevision` 均为**无符号整数**，不是十六进制字符串或递增计数。`revision` 是有序曲目标识列表 JSON 的确定性摘要：计算 SHA-256，取前 53 位作为 `u64` 数值（范围 `0`–`2^53-1`），保证网页 JSON / JavaScript 无损往返。列表的顺序、重复项及空列表参与摘要，名称、备注、封面等不参与；调用方应原样回传 `expectedRevision`。歌单对所有者和管理员可写，公开歌单对所有人可读。单个歌单最多 2000 首。

更新类接口里，省略的字段（或 `null`）表示不改；`coverId` 传空串表示清除封面。

| 路径 | 请求 | 响应 |
|---|---|---|
| `/library/tracks` | `{ userId }` | `{ ids }`：该用户的收藏、可读歌单与最近 200 条播放记录里的曲目 |
| `/library/contains` | `{ userId, trackIds }` | `{ ids }`：其中属于该用户资料库的那些 |
| `/library/search` | `{ query, limit, offset }` | `{ items: [Track] }`：只搜已落库的曲目 |
| `/playlists/list` | `{ userId }` | `{ items: [Playlist] }`：自己的加公开的 |
| `/playlists/get` | `{ userId, id }` | `{ playlist }` |
| `/playlists/create` | `{ userId, name, comment?, public?, trackIds?, coverId? }` | `{ playlist }`；`public` 缺省取 `publicPlaylists` 设置 |
| `/playlists/update` | `{ userId, id, name?, comment?, public?, coverId? }` | `{ playlist }` |
| `/playlists/tracks/replace` | `{ userId, id, trackIds, expectedRevision? }` | `{ playlist }`；带 `expectedRevision` 且不一致时返回 `conflict` |
| `/playlists/tracks/add` | `{ userId, id, trackIds, at }`，`at` 为 `start` 或 `end` | `{ added }`；已在歌单里的跳过 |
| `/playlists/tracks/remove` | `{ userId, id, trackIds }` | `{ removed }` |
| `/playlists/delete` | `{ userId, id }` | `{}` |
| `/playlists/cover/put` | `{ userId, contentType, dataB64 }` | `{ coverId }`；仅 JPEG、PNG，不超过 5 MiB |
| `/stars/set` | `{ userId, starred, items: [StarItem] }` | `{}` |
| `/stars/list` | `{ userId, kind? }` | `{ items: [StarItem] }`，带 `createdAt` |
| `/ratings/set` | `{ userId, trackId, rating }` | `{}`；`rating` 为 0 表示清除，否则 1–5 |
| `/ratings/list` | `{ userId }` | `{ items: [{ trackId, rating }] }` |
| `/queue/get` | `{ userId }` | `{ queue }`，没有时为 `null` |
| `/queue/put` | `{ userId, queue }` | `{}` |

`StarItem`：`{ "kind": "track", "trackId": "tr-…" }`、`{ "kind": "album", "album": AlbumRef }` 或 `{ "kind": "artist", "artist": ArtistRef }`。

`queue`：`{ trackIds, currentId, positionMs, changedAt, changedBy }`。

### 8.5 播放上报

| 路径 | 请求 | 响应 |
|---|---|---|
| `/playback/report` | 见下 | `{}` |
| `/playback/now-playing` | `{}` | `{ items: [{ userName, trackId, client, updatedAt }] }`：10 分钟内 |
| `/history/recent` | `{ userId, limit }` | `{ ids }` |
| `/history/frequent` | `{ userId, limit }` | `{ ids }` |

```jsonc
// /playback/report
{
  "userId": 1,
  "trackId": "tr-…",
  "event": "started",            // started：开始播放（更新「正在播放」）；played：算作听过一次
  "client": "Symfonium",         // 客户端名，用于统计与日志展示
  "sessionKey": "…",             // 可选；同一会话内同一曲目 5 秒内的重复 played 只计一次
  "playedAt": 1700000000000,     // 可选，played 时客户端报告的时间
  "durationMs": 180000           // 可选，played 时客户端报告的收听时长
}
```

### 8.6 准备播放与交付

`POST /v1/host/playback/prepare`，必须带当前客户端请求的 `X-Lxsc-Request-Id`。宿主据此读到原始请求的方法、`Range`、`If-Range` 和是否 HTTPS，所以这些不用插件转述。

```jsonc
// 请求
{
  "userId": 1,
  "trackId": "tr-wy-186016",
  "quality": "320k",             // 可选；缺省用该用户的默认音质
  "delivery": "auto",            // auto：按管理员的交付设置；proxy：请求由服务端转发（管理员设为「强制跳转」时无效）
  "purpose": "stream",           // stream | download（见下）
  "record": true,                // 这次交付是否记为一次播放尝试；下载和预检传 false
  "client": { "name": "Symfonium", "session": "…" },   // session 可选
  "ifRange": "…"                 // 可选；用它替换客户端请求里的 If-Range
}

// 响应 200
{
  "ticket": "…",                 // 30 秒内有效，只能用一次
  "track": { /* Track，实际交付的曲目；换平台后可能不是请求的那首 */ },
  "media": {
    "delivery": "redirect",      // redirect | proxy：宿主将采用的方式
    "quality": "320k",
    "contentType": "audio/mpeg",
    "length": 8123456,           // 可为 null
    "etag": null, "lastModified": null,   // 上游响应头的原文字符串，用于与客户端的 If-Range 比对
    "digest": "…"                // 资源指纹；同一资源不变，换了地址、音质或音源就变
  }
}
```

宿主在这一步完成选源、取链、可播放性检查。成功后插件按 7.4 返回 `X-Lxsc-Deliver: <ticket>`，宿主接管连接。插件决定不交付时（例如续传校验不通过）丢弃票据即可，自行回复错误。

`purpose: "download"` 启用严格模式：跳转方式下不接受非零起点的 `Range`；转发方式下要求上游对 `Range` 与 `If-Range` 的应答严格匹配，否则失败；传输中断时直接断开连接而不是正常结束响应。

失败时的错误码：

| `code` | HTTP | 含义 |
|---|---|---|
| `not_found` | 404 | 曲目不存在或查不到元数据 |
| `busy` | 503 | 服务端过载，带 `retryAfterMs` |
| `unavailable` | 502 | 没有可用的播放地址；`reason` 给出细分原因，仅用于日志 |
| `range_not_satisfiable` | 416 | 严格模式下 `Range` 不能满足 |

`reason` 的取值：`no_source`（没有音源支持这个平台）、`exhausted`（全部候选都确认失败）、`timeout`、`decoder_unavailable`（部署缺少解码器）。

### 8.7 封面

`POST /v1/host/cover/prepare`，必须带 `X-Lxsc-Request-Id`。

```jsonc
// 请求：target 六选一
{
  "userId": 1,
  "target": { "trackId": "tr-…" },     // 或 { "album": AlbumRef } / { "artist": ArtistRef }
                                        // 或 { "playlistId": "pl-…" } / { "coverId": "…" } / { "boardId": "lb-…" }
  "size": 300                           // 可选，期望的最大边长
}
// 响应
{ "ticket": "…" }
```

插件随后按 7.4 返回 `X-Lxsc-Deliver-Cover: <ticket>`。宿主按管理员的封面设置做跳转或自行抓取、校验、缩放、缓存后输出；找不到图时输出占位图，不报错。`coverId` 是 `/playlists/cover/put` 返回的值。

### 8.8 插件私有存储

每个插件一个独立的键值空间，别的插件看不到。值是任意 JSON，序列化后不超过 64 KiB；键是 1–256 字节的字符串。`ttlMs` 省略表示不过期，`0` 表示立即过期。`/storage/list` 按键的字节序返回，`limit` 最大 256，`nextCursor` 是不透明字符串，原样回传即可。卸载插件时管理员可选择是否一并清除。

| 路径 | 请求 | 响应 |
|---|---|---|
| `/storage/get` | `{ keys }` | `{ items: { "<key>": <value> } }`，不存在的键不出现 |
| `/storage/put` | `{ items: [{ key, value, ttlMs? }] }` | `{}`；一次调用内全部成功或全部失败 |
| `/storage/delete` | `{ keys }` | `{}` |
| `/storage/list` | `{ prefix, limit, cursor? }` | `{ items: [{ key, value }], nextCursor }` |

进程内状态会随插件重启丢失。需要跨重启保留的（例如发给客户端的资源标识映射）放这里；会话这类允许丢失的可以只放内存。
