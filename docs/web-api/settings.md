# 运行时设置

所有路径以下省略 `/web/api` 前缀。会话、CSRF、正文和错误格式见 [全局约定](README.md)。启动配置（监听、管理员首启口令、代理、加密密钥、可信代理等）不是本接口的运行时设置。

## GET `/settings`

权限：管理员。无正文。成功 HTTP 200：

```json
{
  "settings": { "defaultQuality": "320k", "searchLimit": 20, "publicPlaylists": false },
  "configured": [],
  "platforms": [{ "id": "fx", "name": "示例平台" }],
  "searchPlatforms": [{ "id": "fx", "name": "示例平台" }],
  "boardPlatforms": [{ "id": "fx", "name": "示例平台" }]
}
```

示例中的 `settings` 为节选，实际返回下表全部设置。

- `configured`：管理员已经显式保存过的键；未保存的键使用默认值。
- `platforms`：当前启用且就绪的平台插件声明的平台，供表单选择。
- `searchPlatforms`：实际启用的搜索平台及顺序。
- `boardPlatforms`：经过 `showBoards` 和 `boardSources` 设置筛选后的就绪平台；具体榜单可见性还由 `boardSelections` 决定。

未显式配置 `searchSources` / `boardSources` 时，默认五平台顺序与当前就绪声明取交集，再追加插件声明的自定义平台。显式保存列表后仅启用列表选中的平台，保存 `[]` 表示全部关闭。插件暂时停用或故障会从实际列表消失，但不会删除保存的顺序。

## PUT `/settings`

权限：管理员。直接提交设置补丁对象，不再套一层 `settings`：

```json
{ "searchLimit": 35, "searchSources": ["fx"], "networkTimeoutMs": 30000 }
```

只修改提供的键；省略表示不改。未知键、null、错误类型、非法选项或越界一律 `400 bad_request`；整数/布尔不接受旧版字符串格式。平台列表和榜单选择的键必须属于当前启用且就绪的平台插件声明。

全部补丁先校验，再以单个事务写入 `settings` 表（每个值是 JSON 文本），提交后发布内存快照和变更订阅。成功 HTTP 200，结构同 GET。其它领域的数据库设置键不会被覆盖。正常停止宿主时会拒绝尚未提交的排队写入，并等待正在提交的设置完成；退出期间写入返回 `503 unavailable`，不会在重启后由旧请求迟到落库。

四个 `network*` 设置变更时重新下发全部插件的 `configure`；宿主启动也从保存值装配首次配置。代理仍取启动 `proxy` 配置。如果个别插件拒绝配置，则返回 `503 unavailable`，**设置已保存且内存快照已更新，不是假装回滚**；后续插件启动/重启会应用已保存值。前端应显示错误说明，重新读取设置，不要盲目将表单恢复成旧值。

## 设置项完整清单

| 键 | JSON 类型 | 默认值 | 校验/用途 |
|---|---|---|---|
| `searchSources` | 字符串数组 | `["wy","tx","kw","kg","mg"]` | 去重、保序；当前就绪声明的平台子集；未显式配置时追加自定义平台 |
| `streamMode` | 枚举字符串 | `"redirect"` | `redirect` / `force_redirect` / `proxy` |
| `sourceSelection` | 枚举字符串 | `"quality"` | `quality` / `speed` |
| `sourceConcurrency` | 整数 | `3` | 1–10；主力音源同时在途的取链＋验证上限 |
| `coverMode` | 枚举字符串 | `"redirect"` | `redirect` / `proxy` |
| `customLyricsURL` | 字符串 | `"https://api.lrc.cx/lyrics"` | 空串关闭，否则为公网 HTTP(S) 模板，最长 2048 字节 |
| `customCoverURL` | 字符串 | `"https://api.lrc.cx/cover"` | 同上 |
| `urlCacheTTL` | 整数，秒 | `604800` | 仅 `-1`（永久）、`0`（关闭）、`86400`、`604800`、`2592000` |
| `searchCacheTTL` | 整数，秒 | `600` | 0–9223372036，0 关闭缓存 |
| `defaultQuality` | 音质枚举字符串 | `"320k"` | 协议 4.4，`hires` 归一为 `flac24bit`；用于新建用户 |
| `showBoards` | 布尔 | `true` | 是否展示榜单 |
| `boardSources` | 字符串数组 | `["wy","tx","kw","kg","mg"]` | 平台规则同 `searchSources` |
| `boardSelections` | 平台 → 字符串数组的对象 | `{}` | 缺少平台键表示该平台全部榜单可见；显式 `[]` 表示全隐藏；榜单 ID 去首尾空白、去重、不能为空或 `"0"` |
| `boardLimit` | 整数 | `3` | 1–20；保留 Go 的旧展示偏好键，目前仅登记，不截断完整榜单 |
| `boardTrackLimit` | 整数 | `30` | 1–100；同上 |
| `artistSongLimit` | 整数 | `30` | 1–100 |
| `artistAlbumLimit` | 整数 | `12` | 1–50 |
| `searchLimit` | 整数 | `20` | 每平台每次搜索条数，1–100 |
| `publicPlaylists` | 布尔 | `false` | 新建歌单默认公开 |
| `serverName` | 字符串 | `"lxsc"` | 不能为空白，最多 200 UTF-8 字节 |
| `pluginMirrorEnabled` | 布尔 | `false` | 对 GitHub 上的插件索引和安装包启用镜像加速 |
| `pluginMirrorUrl` | 字符串 | `"https://gh-proxy.org/"` | HTTP(S) 镜像前缀，支持非零端口和子路径。最长 2048 字节，禁止凭据、查询参数和片段，保存时去除首尾空白并统一为一个结尾斜杠 |
| `networkAllowPrivate` | 布尔 | `false` | 协议 configure.network.allowPrivate；管理员统一控制插件与宿主出站，含封面抓取/重定向校验、自定义歌词与流媒体；默认仅允许公网，显式开启后允许私网 |
| `networkMaxConcurrent` | 整数 | `8` | 1–256；configure.network.maxConcurrent |
| `networkTimeoutMs` | 整数，毫秒 | `60000` | 1–600000；configure.network.timeoutMs |
| `networkMaxBodyBytes` | 整数，字节 | `67108864` | 1–268435456；configure.network.maxBodyBytes |

URL 模板只允许在路径或查询值中使用 `{title}`、`{artist}`、`{album}`、`{id}`、`{source}`、`{trackId}`、`{duration}`；不能用占位符改主机或查询键，不允许用户信息、fragment、非 80/443 端口或字面私网/保留 IP。保存时统一复用 `template::parse_template` 做静态校验，连接时的 DNS、重定向与 `networkAllowPrivate` 地址策略由共用安全出站领域执行。

管理员在「系统设置 → 插件镜像代理」中保存的开关和地址对整个宿主生效。首次启用需在此保存一次。关闭加速时保留地址。保存后发起的插件下载使用新设置，具体范围见[插件管理](plugins.md)。

曲库、播放、封面、资料库和插件安装读取同一份 `SettingsService` 快照。

## PUT `/settings/quality`

权限：任意登录用户；只改当前会话所属用户的默认音质，不修改全站 `defaultQuality`。

```json
{ "quality": "flac24bit" }
```

只接受协议音质枚举，`hires` 返回规范值 `flac24bit`。成功 HTTP 200：`{ "user": User }`。此操作不更换 `credentialVersion`，不使现有会话失效。

## 相对 Go 的调整

- 原字符串落库、逗号列表和数字/布尔字符串兼容改为严格 JSON 类型；新版不迁移旧库。
- 平台白名单由固定五平台改为当前已启用且就绪的平台插件声明。
- `fallbackAPIKey` / 派生 `fallbackAPIKeySet` 不再是宿主全局设置，ChKSz 凭据由音源实例的 `secret` 字段保存、加密和脱敏。
- 备份的 `backup.webdav.*`、调试功能及旧启动配置中的 SDK worker 等设置不搬迁。
- `boardLimit` / `boardTrackLimit` 保留键、默认值和范围，但不得用于截断协议要求的整榜快照。
- 新增四个网络设置键；协议未给网络上限范围，H1 增加上表的资源上限防止误配。
