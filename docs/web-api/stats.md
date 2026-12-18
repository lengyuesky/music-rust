# 播放上报与听歌统计

以下路径省略 `/web/api`。所有接口要求 Cookie 登录，写入使用 JSON 并遵守 [全局 Cookie、CSRF、错误和分页约定](README.md)。默认正文上限 2 MiB。统计只接受公共元数据，任何 `Track` 响应均去掉平台 `extra`。

网页上报身份固定来自 Cookie，来源固定为 `web`；正文不能提交 `userId`、`origin` 或其它未知字段。服务插件经协议 `POST /v1/host/playback/report` 上报时来源固定为 `client`，不能冒充网页来源。

## 播放事件

### POST `/stats/report`

`POST /stats` 是同一处理函数的兼容入口，行为完全相同。

```json
{
  "trackId": "tr-wy-123",
  "event": "played",
  "client": "网页播放器",
  "sessionKey": "web_session_001",
  "playedAt": 1700000000000,
  "durationMs": 120000
}
```

- `trackId`、`event` 必填，事件只允许 `started` 或 `played`。
- `client` 可省略或为 null，网页缺省“网页播放器”。最多 256 UTF-8 字节且不能含控制字符；首尾去空白后为空则归为“未知客户端”。
- `sessionKey` 可省略或为 null；非空时最长 256 字节且无控制字符。建议网页使用每次播放唯一、8–128 字节的 ASCII 字母/数字/下划线/连字符标识，才能与进度接口共用。
- `playedAt` 可省略或为 null，缺省宿主接收时刻；必须是非未来、非负 Unix 毫秒。统计将它解释为本次收听的**起点**。
- `durationMs` 是非负整数。正值优先；省略、null 或 0 则使用曲目元数据时长。两者都为 0 时标记 `unknownDuration`。
- 一次估算的收听时长最多 24 小时。对于已完成播放，建议明确提交起点，避免缺省“现在”再加整曲估算导致部分时长落入尚未到来的日期。

宿主只从长期曲目库或最近一小时曲库缓存预检 `trackId`，不因未知 ID 自动请求平台；缺失为 `not_found`，不留下元数据、历史、会话、每日记录或正在播放半成品。

成功 HTTP 200，响应 `{}`。

### `started` 与正在播放

`started` 原子保存曲目元数据后，更新当前用户 + 客户端的正在播放项，不写播放历史、不计播放次数或听歌时长。每用户最多保留二十个客户端。十分钟内没有新的 started 刷新的条目过期；`played` 不立即删除 started 条目。

### `played` 的事务与防重

一次接受的报告在同一写事务中保存曲目元数据、`history`、`listening_sessions` 与按日拆分的 `listening_days`。任何后段错误全部回滚。

服务插件的五秒防重身份为用户、来源、客户端、外部会话键和曲目 ID。只有服务端接收时间距上次接受报告小于 5000 毫秒，且 `playedAt` 起点差也小于 5000 毫秒才视为重复；满五秒可以再次计数。不同时刻的离线批量播放不会因复用客户端会话键而互相抹掉。未提供会话键时不执行这项防重。

网页提供 `sessionKey` 时采用稳定的播放会话，**同一键不能改变曲目或起点**；同一次播放的重复 played 永远只计一次，且与进度上报共享一条历史。已经由进度计数的会话不再按整曲时长额外估算。每次新播放必须生成新键；共享时 `playedAt` 必须等于进度请求的 `startedAt`。

## 网页累计进度

### POST `/stats/progress`

```json
{
  "sessionKey": "web_session_001",
  "trackId": "tr-wy-123",
  "startedAt": 1700000000000,
  "days": { "2023-11-15": 60000 }
}
```

- 四个字段必填，拒绝未知字段。
- `sessionKey` 为 8–128 字节，只允许 ASCII 字母、数字、`_`、`-`；一次播放一个键。
- `startedAt` 为非负、非未来的 Unix 毫秒，与首次保存的会话起点完全一致；会话最多距当前时间 366 天。
- `days` 的键为严格且有效的 `YYYY-MM-DD`，按北京时间归日，最多 367 个且不得为空。
- 每个值是该播放会话在此日的**累计毫秒**，不是本次新增量。不得超过该日期与 `[startedAt, 接收时刻]` 的可用时间交集；未来日期、不合法日期或超出实际可用时间拒绝。

服务端逐日取 `max(旧累计, 新累计)`，允许重试、乱序、只提交部分日期；省略旧日期不会删除它。全零心跳可以建立会话，但不写每日时长、不写历史、不计播放次数。首次出现正累计才计一次播放并写历史，后续只更新累计值。

进度、played 可按任意顺序到达，但累计不会回退：若先 played 用整曲估算，再发较低进度，旧估算不会被降下来。要得到实测网页时长，应持续发送 progress，最终 played 使用同一会话键和起点。暂停期间不增加累计值；跨日时由前端分别累计两日。

成功 `{}`，会话曲目/起点不符为 `400 bad_request`；失败时包括已预检元数据在内全部回滚。

## 汇总统计

### GET `/stats?range=30d&scope=me`

无正文，返回汇总和分项。统计范围按北京时间的**完整日期**选取，`from`、`to` 均包含，不按浏览器/宿主操作系统时区解释。

| 参数 | 取值与规则 |
|---|---|
| `range` | 缺省 `30d`；`7d` 最近七天、`30d` 最近三十天、`year` 本年一月一日至今天、`all` 首条实际每日记录至今天、`custom` 自定义日期。 |
| `from`、`to` | 仅 `range=custom` 使用，均必填严格 `YYYY-MM-DD`；起点不得晚于终点，终点不得在未来。 |
| `days` | 兼容 Go 的 7、30、90、365 天模式；只在缺省 `range=30d`、无 from/to 时使用，不能与显式其它范围混合。 |
| `scope` | 缺省 `me`；`all` 全站；`user` 指定用户。 |
| `userId` | 只用于管理员的 `scope=user`，必须对应现存用户；不是身份替代。 |

普通用户只可 `scope=me`；`all`、`user` 为 `403 forbidden`。管理员可查看全站或指定用户；查询事务再次复核管理员身份。一次查询最多约一百年；没有记录的 `all` 范围为今天，所有数值为零。

```json
{
  "from": "2025-06-04",
  "to": "2025-06-10",
  "timezone": "Asia/Shanghai",
  "webMs": 60000,
  "clientMs": 120000,
  "totalMs": 180000,
  "plays": 2,
  "unknownDuration": 0,
  "tracks": 2,
  "activeDays": 1,
  "countedDays": 7,
  "averageMs": 25714,
  "daily": [
    { "day": "2025-06-04", "webMs": 0, "clientMs": 0, "totalMs": 0, "plays": 0, "unknownDuration": 0 }
  ],
  "topTracks": [],
  "topArtists": [],
  "platforms": [],
  "recent": []
}
```

示例 daily 仅展示一个元素，实际返回范围内每一天，包括无播放的零日。

### 统计口径

- `totalMs = webMs + clientMs`；毫秒均为整数。
- played 估算区间 `[playedAt, playedAt + durationMs)` 按固定 UTC+8 拆分，例如北京午夜前 30 秒开始、持续 120 秒，前一天 30000 毫秒、后一天 90000 毫秒。
- `plays` 按范围内有每日记录的不同收听会话计数。跨日会话在总计/排行/平台分布中只算一次；每日各算一次，所以 daily.plays 相加可能大于总 plays。
- 未知时长仍在起点日期写零时长记录，计一次播放及 `unknownDuration`，不增加总时长。
- `tracks` 为范围内不同曲目数；`activeDays` 为有实际每日记录的日期数（含未知时长零记录，不含全零网页心跳）。
- `countedDays` 为请求范围全部日期数，`averageMs` 为 totalMs / countedDays 的整数除法；不使用 Go 的统计启用日期 `enabled_at` 分母口径。
- `topTracks` 与 `topArtists` 最多各 200 项，按总时长降序、播放数降序、稳定身份键打平。分项分页针对这份最多 200 项的排行，不声称是全库排行总数。
- 歌手时长归主歌手 `Track.artists[0]`；合作曲不把同一段时长重复分给多位歌手。按平台 + ID（缺 ID 时归一化名称）分组；同名不同平台不自动合并。
- 平台分布按时长降序、平台 ID 打平。
- 历史/排行读取当前保存的曲目公共元数据，不使用 Go 会话内的名称/歌手快照；后续元数据更新会反映在查询中。
- 汇总 `recent` 最多二十条，按播放起点时间倒序、历史 ID 倒序，且起点日期须落在请求范围。跨日会话若起点在范围外，仍可参与该范围时长，但不会出现在这个 recent 子集。
- 汇总各项在同一个只读数据库快照中计算。

### 分项形状

`topTracks` 每项是公共曲目 + 展平计数：

```json
{ "track": { "id": "tr-wy-123", "platform": "wy", "key": "123", "name": "曲目", "artists": [{ "name": "歌手", "id": "20" }], "durationMs": 120000 }, "webMs": 0, "clientMs": 120000, "totalMs": 120000, "plays": 1, "unknownDuration": 0 }
```

`topArtists` 每项使用 `artist: ArtistRef`，其余五个计数相同；`platforms` 每项使用 `platform: "wy"`，其余计数相同。`recent` 每项为 `{ "id": 42, "playedAt": 1700000000000, "track": Track }`。

## 分项分页

以下 GET 使用与汇总相同的 `range/days/from/to/scope/userId`，另接受全局 `page=1&limit=50`（1–200），返回 `{ "items": [], "total": 0, "hasMore": false }`：

| 路径 | items | 排序/总数 |
|---|---|---|
| `/stats/daily` | `{day, webMs, clientMs, totalMs, plays, unknownDuration}` | 日期升序，零日补全，total 为请求范围天数。 |
| `/stats/tracks` | `{track, webMs, clientMs, totalMs, plays, unknownDuration}` | 与 topTracks 相同，total 为最多 200 项排行长度。 |
| `/stats/artists` | `{artist, webMs, clientMs, totalMs, plays, unknownDuration}` | 与 topArtists 相同，total 为最多 200 项排行长度。 |
| `/stats/platforms` | `{platform, webMs, clientMs, totalMs, plays, unknownDuration}` | 与平台分布相同，total 为有记录平台数。 |

### GET `/stats/history?page=1&limit=50`

只查询当前 Cookie 用户的全部播放历史，**不接受 scope/userId 作为换用户依据，也不按 range 过滤**。按 `playedAt` 降序、ID 降序进行数据库分页，total 为本人原始历史条数，items 为 `{ "id", "playedAt", "track" }`。started 不进入此列表；played/progress 同会话只产生一条历史。

服务协议另外提供 `POST /v1/host/history/recent`、`POST /v1/host/history/frequent`，正文 `{"userId":2,"limit":50}`、响应 `{"ids":[]}`。它们按曲目去重：recent 按最近播放时间及记录 ID，frequent 按播放次数、最近时间和曲目 ID；limit 接受 0–1000。网页 history 是原始记录分页，不能把这两种列表混用。

### GET `/stats/now-playing?page=1&limit=50`

已登录用户可读取**全站正在播放名单**，与不带 userId 的宿主 now-playing 接口一致，不是私人历史。返回：

```json
{ "items": [{ "userName": "用户甲", "trackId": "tr-wy-123", "client": "网页播放器", "updatedAt": 1700000000000 }], "total": 1, "hasMore": false }
```

按更新时间降序、用户 ID、客户端排序，只包含 `updatedAt > 当前时刻 - 600000` 且不在未来的记录；恰好十分钟过期。

## 错误

使用全局统一 JSON 信封；内部 SQL 与平台私有数据不回显。

| HTTP | code | 含义 |
|---|---|---|
| 400 | `bad_request` | 非法事件/字段/日期/分页，未来起点，超出真实可用时间，网页会话绑定冲突或单次时长大于 24 小时 |
| 401 | `unauthorized` | Cookie 缺失或失效 |
| 403 | `forbidden` | 普通用户查询全站/他人，或 CSRF 拒绝 |
| 404 | `not_found` | 目标用户不存在或曲目预检缺失 |
| 413 | `limit_exceeded` | 请求正文超过 2 MiB |
| 422 | `limit_exceeded` | 查询日期跨度超过约一百年 |
| 500 | `internal` | 数据库或内部服务失败；报告事务完整回滚 |

用户删除会级联清理本人历史、正在播放和听歌会话/每日记录。统计始终读取当前用户角色，不因旧 Cookie 缓存管理员权限。
