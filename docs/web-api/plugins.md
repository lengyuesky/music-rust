# 插件管理与客户端接入信息

以下路径均以 `/web/api` 为前缀，遵守 [全局约定](README.md) 的 Cookie、错误信封、CSRF 与不缓存响应头。除特别说明外，请求与响应均为 JSON、小驼峰字段；时间为 Unix 毫秒。

安装、升级、卸载、启停、挂载和配置修改均热生效，**不重启宿主**。插件是具有宿主进程权限的原生程序，不是沙箱；第三方 URL/上传包必须先展示预检信息，管理员明确确认后才安装。前端应把清单名称、说明等当作普通文本，不插入 HTML。

## 权限与端点总表

未登录返回 `401 unauthorized`；管理端点对非管理员返回 `403 forbidden`。

| 方法 | 路径 | 权限 | 成功响应 |
|---|---|---|---|
| GET | `/plugins/services` | 所有已登录用户 | `200 { installedCount, items }` |
| GET | `/plugins` | 管理员 | `200 { installedCount, items: [Plugin] }` |
| GET | `/plugins/{id}` | 管理员 | `200 { plugin: Plugin }` |
| GET | `/plugins/installed/{id}` | 管理员 | 详情别名，避免合法 id 与静态端点同名 |
| DELETE | `/plugins/installed/{id}` | 管理员 | 卸载别名，参数和行为同 `/plugins/{id}` |
| POST | `/plugins/{id}/enable` | 管理员 | `200 { plugin: Plugin }` |
| POST | `/plugins/{id}/disable` | 管理员 | `200 { plugin: Plugin }` |
| POST | `/plugins/{id}/restart` | 管理员 | `200 { plugin: Plugin }` |
| PUT | `/plugins/{id}/mount` | 管理员 | `200 { plugin: Plugin }` |
| PUT | `/plugins/{id}/settings` | 管理员 | `200 { plugin: Plugin }` |
| GET | `/plugins/index` | 管理员 | `200 IndexView` |
| POST | `/plugins/install/index` | 管理员 | 新安装 `201`，升级 `200`；`{ plugin: Plugin }` |
| POST | `/plugins/install/url/preview` | 管理员 | `200 Preview` |
| POST | `/plugins/install/upload/preview` | 管理员 | `200 Preview` |
| POST | `/plugins/install/confirm` | 管理员 | `200 { plugin: Plugin }` |
| DELETE | `/plugins/install/staging/{token}` | 管理员 | `204`，无正文 |
| DELETE | `/plugins/{id}` | 管理员 | `204`，无正文 |

`id` 为协议规定的插件标识（2–32 字符，小写字母开头，后续小写字母/数字/连字符；`host`、`web` 保留）。`index`、`services` **不是保留 id**，但会与静态 API 路由同名：这两个插件的详情/卸载使用 `/plugins/installed/{id}`；前端也可统一用此别名读取或删除任意插件。路径/查询格式错误统一为 `400 bad_request`。未知 API 路径统一返回 HTTP 404、JSON `not_found`。

## 所有用户：引导判断与客户端接入说明

### GET `/plugins/services`

无请求正文。响应示例：

```json
{
  "installedCount": 2,
  "items": [{
    "id": "subsonic",
    "name": "Subsonic 服务",
    "label": "Subsonic / OpenSubsonic",
    "segment": "subsonic",
    "rootMount": true,
    "rootPaths": ["/rest"],
    "state": "ready"
  }]
}
```

- `installedCount` 是数据库中全部已安装插件数量，包含停用、故障和清单损坏的登记项，不仅是服务插件。
- `items` 仅包含监管器中已启用的服务插件，不含配置、密钥、PID、来源地址或管理员故障详情。
- 始终可展示 `/<segment>`；`rootMount=true` 时再展示清单 `rootPaths` 的根地址。关闭根挂载时仍返回声明的 `rootPaths`，但不能把这些根地址标为可连接。
- `state` 非 `ready` 时应显示启动中/不可用，而不是宣称地址可用。
- `installedCount=0` 时，管理员登录后进入安装引导；普通用户可显示“尚未安装服务，请联系管理员”。索引安装引导仍调用管理员的 `/plugins/index`。

错误：全局 `401`；数据库读取失败 `500 internal`。

## 管理员：列表与详情

GET `/plugins` 返回按 `id` 排序的完整列表，不分页。GET `/plugins/{id}` 返回单项；不存在返回 `404 not_found`。

`Plugin` 示例：

```json
{
  "id": "subsonic",
  "name": "Subsonic 服务",
  "version": "0.1.0",
  "kind": "service",
  "protocol": 1,
  "description": "服务说明",
  "homepage": null,
  "entry": {"linux-arm64": "bin/linux-arm64/lxsc-plugin-subsonic"},
  "settingsSchema": [{"key": "apiKey", "label": "密钥", "type": "secret", "required": false, "default": null}],
  "settings": {"apiKey": {"isSet": true}},
  "source": null,
  "platform": null,
  "service": {"segment": "subsonic", "rootPaths": ["/rest"], "label": "Subsonic / OpenSubsonic"},
  "enabled": true,
  "segment": "subsonic",
  "rootMount": true,
  "state": "ready",
  "pid": 123,
  "lastError": null,
  "fault": false,
  "manifestMissing": false,
  "origin": "index",
  "originUrl": "https://example.invalid/index.json",
  "installedAt": 1700000000000,
  "updatedAt": 1700000000000
}
```

- `kind` 为 `source | platform | service`；对应声明与插件协议一致，另外两块为 `null`。
- `settingsSchema` 是清单字段描述。所有 `secret` 字段的 `default` 强制为 `null`，音源 `source.instance.fields` 同样脱敏。
- `settings` 经过字段白名单与 `redact_fields`：secret **只返回** `{ "isSet": true/false }`，不返回明文、密文、摘要或秘密默认值。不要把此读值对象直接提交到设置接口。
- `segment`/`rootMount` 是实际管理配置；`service.segment` 是清单默认值。
- `state` 为 `disabled | starting | ready | backoff | fault | stopping`。`fault` 表示故障锁定或登记项不可加载。
- `lastError` 为宿主生成的安全摘要，原始插件错误可能含密钥/签名 URL，细节只在宿主日志。
- `manifestMissing=true` 表示目录清单缺失/损坏/不符合身份；此时清单字段为空或 `null`，仍可以卸载该登记项。
- `origin` 为 `index | url | upload | local`；索引安装的 `originUrl` 是所用索引地址，URL 安装是包地址，上传是 `null`。

错误：全局权限错误；`404 not_found`；设置存储损坏或数据库读取失败 `500 internal`。

## 管理员：启停、重启、挂载、设置

### POST `/plugins/{id}/enable`、`/disable`、`/restart`

请求正文均为 `{}`（必须为 JSON 对象）。启用、停用幂等。停用先完成协议的优雅停止，路由立即不再匹配该插件。启用/重启可能返回 `starting`，前端轮询列表/详情等待 `ready`。

重启要求插件已启用，清除跨重启保存的故障标记，再重新握手和下发配置。停用状态直接重启为 `400 bad_request`，应先启用。清单损坏而未加载的插件应重新安装/升级，不支持用重启修复缺失的入口文件。

错误：`400 bad_request`（正文或停用插件重启）；`404 not_found`（未加载）；`409 conflict`（启用挂载/平台冲突或操作未完成）；`500 internal`（数据库失败）；`503 unavailable`（宿主退出中）。

### PUT `/plugins/{id}/mount`

```json
{"segment": "music", "rootMount": false}
```

仅服务插件支持，两个字段均必填。路径段遵循协议格式；`/web`、`/healthz` 保留前缀始终拒绝。启用插件还必须与其他启用服务的路径段/实际根挂载无重叠；关闭根挂载后不占清单的 `rootPaths`。修改不重启插件，转发使用新的挂载前缀。

错误：`400 bad_request`（格式、非服务插件）；`404 not_found`；`409 conflict`（保留前缀/挂载冲突）；`500 internal`（保存失败）；`503 unavailable`（宿主退出中）。

### PUT `/plugins/{id}/settings`

```json
{"settings": {"apiKey": "新密钥", "timeout": 10}}
```

补丁语义：省略字段保留旧值；`null` 删除保存覆盖，回落清单非空默认值。只接受已声明键及符合字段类型/选项/范围的值。secret 写入是明文字符串，落库加密；运行中实时调用 `configure`，停用时保存供下次启动应用。修改成功的响应仍是脱敏后的 `Plugin`。

错误：`400 bad_request`（未声明键/无效值/正文）；`404 not_found`；`500 internal`（保存失败）；`503 unavailable`（**已经保存**，但实时下发失败，重启会应用已保存值，不能向用户宣称设置已回滚）。

## 管理员：索引与强校验安装

### GET `/plugins/index[?url=<编码后的索引地址>]`

缺省读取 `config.plugin_index`，`url` 可指定第三方索引。索引读取、索引安装和 URL 预检默认使用[系统设置](settings.md)中的 `pluginMirrorEnabled` 和 `pluginMirrorUrl`。旧客户端可在索引查询参数或安装、预检 JSON 正文中显式传布尔值 `mirror`，单次覆盖开关。

开启镜像后，宿主在 `github.com`、`*.github.com` 和 `*.githubusercontent.com` 的完整 URL 前拼接镜像前缀。例如使用前缀 `https://mirror.example/gh/` 时，下载地址为 `https://mirror.example/gh/https://github.com/org/project/releases/download/v1/pkg.tar.gz`。一次安装读取索引和下载插件包共用同一前缀，响应与安装来源保留原始 URL。其他域名直接使用原地址。所有下载仍遵循宿主出站策略、启动配置的连接代理与实时 `networkAllowPrivate` 限制。

索引总时限 30 秒，JSON 上限 4 MiB。协议 `index=1`，插件与版本字段沿用插件协议，响应额外增加安装/兼容/更新标记：

```json
{
  "index": 1,
  "url": "https://example.invalid/index.json",
  "plugins": [{
    "id": "subsonic", "kind": "service", "name": "服务", "description": "说明",
    "versions": [{
      "version": "0.2.0", "protocol": 1,
      "url": "https://example.invalid/subsonic-0.2.0.tar.gz",
      "sha256": "64位十六进制摘要", "size": 123456,
      "compatible": true, "updateAvailable": true
    }],
    "installed": true,
    "installedVersion": "0.1.0",
    "installedKind": "service",
    "latestCompatibleVersion": "0.2.0",
    "updateAvailable": true
  }]
}
```

保留不兼容版本并标 `compatible=false`；只能安装协议 1 的版本。更新比较遵循 SemVer 优先级，包含预发布版本规则，不把 build metadata 当更新。同名已安装插件不同 `kind` 时标出 `installedKind`，不标可升级。

错误：`400 bad_request`（索引/URL 不合法或目标未获许可）；`422 limit_exceeded`（响应体过大）；`502 upstream`；`504 timeout`；`500 internal`。

### POST `/plugins/install/index`

```json
{"indexUrl": "https://example.invalid/index.json", "id": "subsonic", "version": "0.2.0", "upgrade": true, "expectedVersion": "0.1.0"}
```

`indexUrl` 可省略，使用默认索引；`id`、`version` 必填；`upgrade` 缺省 `false`。服务端重新读取索引，不相信浏览器转述的包 URL 或摘要。流式下载包（120 秒总期限、压缩体至多 256 MiB），**强制检查 SHA-256 与索引 size**，然后核对包内 `id/kind/version` 与索引声明完全一致。

普通安装遇到同 id 明确返回冲突，必须显式 `upgrade=true`。升级目标必须已安装且 kind 一致。省略 `expectedVersion` 时保留手动选择版本及同版本重装的行为。安装默认启用，启用时检查路由和平台冲突。

管理概览的一键更新只选择已安装、同类型且有更高兼容版本的插件，按顺序逐个提交。每次请求的 `expectedVersion` 填入检查时的已安装版本。传入该字段时需要 `upgrade=true`，且目标版本的 SemVer 优先级必须更高，手动重装时也可指定完全相同的版本字符串。参数不符或传入 `null` 返回 `400 bad_request`。

宿主在读取索引前检查已安装版本与 `expectedVersion` 是否完全一致，并在提交时再次核对同一插件的管理记录。版本不符，或下载期间发生启停、挂载、配置、重装、升级或卸载等导致记录变化的操作，返回 `409 conflict`。此时应刷新插件列表与索引后重新判断。首次检查时目标已卸载则返回 `404 not_found`。

响应等待首次握手/configure 完成：新安装 `201`，升级 `200`，正文 `{ plugin: Plugin }`。停用插件升级保持停用。安装/升级清除旧故障标记；升级保留 `enabled`、`segment`、`rootMount`、加密 `settings` 和 `installedAt`。

错误：`400 bad_request`（不兼容版本、哈希/大小/身份不符、安全解包失败）；`404 not_found`（索引无此 id/升级目标不存在）；`409 conflict`（重复、跨 kind、挂载/平台/保留设置不兼容）；`422 limit_exceeded`；`503 busy`（暂存已满）；`502 upstream`；`504 timeout`；`503 unavailable`（启动失败，见回滚规则）。

## 管理员：URL/上传的两阶段确认

### POST `/plugins/install/url/preview`

```json
{"url": "https://example.invalid/plugin.tar.gz", "upgrade": false}
```

不校验哈希，但会流式下载并安全解包、验证协议/清单/本机架构/入口和安装冲突。URL 只支持无用户名/口令、无片段的 HTTP/HTTPS 地址，最多 4096 字符；公网限制、代理、下载时限/大小与索引包相同。

### POST `/plugins/install/upload/preview[?upgrade=true|false]`

正文直接是 `.tar.gz` 二进制，支持：

- `Content-Type: application/gzip`
- `Content-Type: application/octet-stream`

本版**不接受 multipart/form-data**，前端直接发送 `File`/`Blob`，不要包成表单。仅此路由请求体上限 128 MiB（按流累计，无 Content-Length 也不能绕过）；其他 JSON 接口仍为全局 2 MiB。上传总时限 120 秒，读空闲 30 秒。`upgrade` 缺省 `false`。

上传仍要求 Cookie 管理员、同源 `Origin` 和合法 `Sec-Fetch-Site`，没有跨源 CORS；此二进制类型例外不放宽任何其他写接口。

前端示例：

```js
const preview = await fetch('/web/api/plugins/install/upload/preview', {
  method: 'POST', credentials: 'same-origin',
  headers: { 'Content-Type': 'application/gzip' }, body: file
}).then(r => r.json());
// 展示 preview.plugin，管理员明确确认后才提交 confirmToken。
```

### 两种预检共用 `Preview`

```json
{
  "confirmToken": "不透明的64位随机十六进制令牌",
  "expiresAt": 1700000600000,
  "plugin": {
    "id": "subsonic", "name": "服务", "version": "0.2.0", "kind": "service", "protocol": 1,
    "description": "说明", "origin": "url", "originUrl": "https://example.invalid/plugin.tar.gz",
    "upgrade": true, "previousVersion": "0.1.0", "unpackedBytes": 1234567
  }
}
```

令牌 10 分钟有效，绑定发起预检的管理员 ID，**单次消费**。预检只留在暂存目录，不写 `plugins` 表、不注册/停止/启动进程。前端至少展示 id、名称、版本、类型、来源和是否替换/旧版本。

全宿主最多同时四个处理中/等待确认的包；压缩与解压各至多 256 MiB，暂存最坏占用不超过 2 GiB。每 30 秒清理过期项，新预检也先清过期项；宿主重启后令牌作废并清理暂存。

### POST `/plugins/install/confirm`

```json
{"confirmToken": "预检返回的令牌"}
```

再次检查所有权、有效期、安装冲突，并确认预检以来插件版本/管理状态未发生改变。管理状态变化（含启停、挂载、配置或另一升级）为 `409 conflict`，必须重新预检，不能静默覆盖。令牌一经消费，失败也不能重放。

确认后原子落盘并热注册，响应等待首次握手/configure 完成，`200 { plugin: Plugin }`。升级时保留原管理字段和私有存储，并清旧故障。

### DELETE `/plugins/install/staging/{token}`

取消并清理该管理员的未消费暂存，`204` 无正文。仍带 `Content-Type: application/json`，可无请求体。不存在、过期、已消费或属于其他管理员的令牌均为 `404 not_found`，不泄露令牌所有者。

共用错误：预检 `400 bad_request`、`409 conflict`、解包/下载 `422 limit_exceeded`、上传 `413 limit_exceeded`、容量 `503 busy`、下载 `502 upstream`/`504 timeout`；确认额外有 `404 not_found` 和回滚相关 `503 unavailable`。

## 升级失败与回滚

新包必须完整校验后才停旧插件。宿主先走协议的优雅停止，再在同文件系统备份旧目录、原子换入新目录、更新管理记录；启用插件必须完成新版本首次握手/configure。

- 新版本启动/握手失败、目录/数据库替换失败：恢复旧目录、原管理记录及原故障标记；原先启用且无故障的旧版本重新启动。返回 `503 unavailable`，消息明确“已回滚”。新安装失败则清理新目录/登记，同样明确告知。
- 自动回滚自身失败：插件保持停止，故障记录持久化，恢复所需目录保留（可能是已恢复的安装目录，以及 `plugins/.backup/` 内仍未换回的旧包/失败新包），具体备份路径记录宿主日志；返回 `503 unavailable`，消息明确“自动回滚未完成”。不能把这种情况显示成成功。
- 升级过程中该插件可能短暂不可用，宿主其他请求与监听保持运行。同 id 操作互斥。进入目录变更的事务不因浏览器断开而中止；前端连接中断后应重新读取详情确定结果，不直接重放确认令牌。

## 管理员：卸载

### DELETE `/plugins/{id}[?clearStorage=true|false]`

`clearStorage` 缺省 `false`。带 `Content-Type: application/json`，无需正文。

先优雅停止并摘除监管槽位，入口路由与 `list/status` 立即移除；再移走并删除插件目录，事务删除 `plugins` 记录及故障标记。`clearStorage=false` 保留 `plugin_storage`，将来重装同 id 可继续使用；`true` 一并清空该插件的私有空间。其他领域数据不在本接口的清除范围。

成功 `204`。不存在 `404 not_found`；查询格式错误 `400 bad_request`；文件/数据库删除失败会尝试恢复原安装，返回 `503 unavailable`，明确回滚结果。宿主退出时拒绝新操作 `503 unavailable`。

## 解包限制摘要

- 根下直接是普通文件 `plugin.json`；与 `scripts/package-plugin` 的真实包格式一致，不接受额外顶层 id 目录。
- 清单校验、协议 1、非保留 id、本机 `linux-amd64`/`linux-arm64` 入口必须通过；入口是包内普通文件，统一执行权限 `0755`。
- 拒绝绝对/点路径、重复路径、符号/硬链接、设备/FIFO、稀疏/扩展等非普通文件/目录条目；不接受反斜线、空路径段和跨平台盘符。
- 所有已解压字节累计至多 256 MiB，包含 tar 头/填充/尾部；单文件和文件总量同样有界。终止块后只接受零填充并读到 gzip EOF，不能用尾随 gzip 炸弹绕过。
- `plugin.json` 至多 1 MiB，条目数至多 32768；失败立即清理临时文件/目录。
