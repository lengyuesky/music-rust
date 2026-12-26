# lxsc 宿主设计

本文描述已经装配的 Rust 宿主内部实现，不属于插件契约；宿主与插件之间的唯一契约见 [插件协议](plugin-protocol.md)，网页接口见 [Web API](web-api/README.md)。

## 1. 仓库布局

```text
Cargo.toml / Cargo.lock       Rust workspace 与锁文件
rust-toolchain.toml           Rust 1.100.0
crates/
  lxsc-proto/                 协议请求、响应、清单、索引、错误码及独立校验
  lxsc-plugin-sdk/            插件握手、令牌、配置、宿主能力客户端、Unix HTTP、服务接入
  lxsc-outbound/              宿主与 SDK 共用的安全 HTTP 传输、DNS 固定连接与代理隧道
  lxsc-jsrt/                  QuickJS 事件循环、定时器、受限桥与按调用取消；宿主不依赖
  lxsc-host/                  宿主 crate，产出 lxsc
    build.rs                 将提交的前端产物排序后嵌入，不调用 npm
    assets/web/              已提交的 SPA、哈希 JS/CSS、图标和完整 NOTICE.txt
plugins/
  index.json                 官方索引，未发布时 versions: []
  sources/lx/                洛雪音源插件，内含独立 JS prelude
  sources/chksz/              ChKSz 音源插件
  sources/meting/             多实例 Meting API 音源插件
  platforms/musicsdk/         五平台元数据插件，内含独立 musicSdk bundle
  services/subsonic/          Subsonic / OpenSubsonic 服务插件
  services/fnmusic/           飞牛音乐服务插件
web/                         Vue 3 + Vite + TypeScript + Naive UI 源码、单元测试和 rebuild
scripts/
  dx                         容器内 Cargo/Node/npm 入口与缓存卷
  package-plugin             兼容单架构调用并支持一个包包含两个架构
  plugin-tools.mjs           清单/索引/安全归档共用校验与确定性打包
  generate-plugin-index.mjs   从真实包生成索引，或 --check
  plugin-tools.test.mjs       打包兼容、双架构及真实宿主索引/包预检回归
  build-ffmpeg.sh             只含音频解码的 LGPL 静态 FFmpeg 构建
  check-image-audio.sh        实际目标架构镜像 MP3/FLAC 解码与许可检查
docker/build.Dockerfile      钉死 digest 的 Alpine Rust 开发/CI 环境
Dockerfile                   源码生产构建与复用预编宿主的 ci target
docker-compose.yml           零预装插件的生产/本地测试编排
config.example.yaml          九个文件配置键与 LXSC_* 环境说明
.github/workflows/           CI、双原生架构 Release、默认索引更新
tests/fixtures/              源/平台/服务夹具与 H1–H5/H7 端到端回归
docs/                        插件协议、内部开发指南与十一个领域 Web API
```

插件分别是独立 crate，自带 `plugin.json`。官方发布包同时提供 `bin/linux-amd64/…` 和 `bin/linux-arm64/…`；每个版本的索引只有一个包地址。需要 JS 的插件依赖 `lxsc-jsrt`，纯 Rust 宿主的依赖图不包含 JS 引擎。前端产物在提交前重建，Cargo 构建只读嵌入。

## 2. 启动配置与数据目录

数据目录只由环境变量 `LXSC_DATA_DIR` 指定，宿主缺省 `./data`，生产镜像缺省 `/data`；相对路径以启动工作目录为基准。它**不是配置文件键**，文件出现 `data_dir` 会明确拒绝加载。宿主自动读取 `<数据目录>/config.yaml`（可选），同名环境变量优先；没有旧版 `--config` 入口。

| 文件键 | 环境变量 | 默认值 | 说明 |
|---|---|---|---|
| `listen` | `LXSC_LISTEN` | `0.0.0.0:8080` | 也接受 `:8080`、主机名和带括号 IPv6；镜像设为 `:8080` |
| `admin_user` | `LXSC_ADMIN_USER` | `admin` | 空用户库的初始管理员名称 |
| `admin_password` | `LXSC_ADMIN_PASSWORD` | 空 | 非空口令去首尾空白后至少 12 字符且不同于用户名；空用户库口令为空则拒绝启动，已有用户不被覆盖 |
| `proxy` | `LXSC_PROXY` | 空 | `http/https/socks5/socks5h` 上游代理，宿主与插件共用；属于启动配置 |
| `secret_key` | `LXSC_SECRET_KEY` | 空 | 留空在数据目录生成 `secret.key`；非空字符串经 SHA-256 派生 AES-256-GCM 密钥，不能全空白 |
| `trust_proxy` | `LXSC_TRUST_PROXY` | `false` | 环境支持 true/false/1/0；只有可信来源的转发头影响 HTTPS 与客户端地址 |
| `trusted_proxies` | `LXSC_TRUSTED_PROXIES` | `[]` | YAML 是 CIDR 数组，环境用逗号分隔；启用 trust_proxy 时不能为空，不接受 IPv4 映射 IPv6 网段 |
| `log_level` | `LXSC_LOG_LEVEL` | `info` | error/warn/info/debug |
| `plugin_index` | `LXSC_PLUGIN_INDEX` | `https://raw.githubusercontent.com/lengyuesky/music-rust/main/plugins/index.json` | 可指向真实 Release 索引或第三方 HTTP(S) 索引 |

播放、曲库、封面和 `network*` 为数据库中的运行时设置，不属于启动 YAML。网络下发含 `allowPrivate` 和三个数值上限，代理仍固定取启动配置。

```text
<data_dir>/
  config.yaml / secret.key
  .host.lock                 内核排他锁，同一目录只允许一个宿主
  lxsc.db                    主库
  cache.db                   直链缓存，可停止后删除重建
  plugins/{sources,platforms,services}/<id>/
  plugins/.staging/          URL/上传预检暂存；重启清理失效项
  plugins/.backup/           失败升级/回滚恢复资料，不能盲目删除
  run/                       host.sock 与 <id>.sock，启动清空；目录 0700、套接字 0600
  covers/                    封面磁盘缓存
  backups/                   数据在线快照；目录 0700、未加密备份文件 0600
  restore/                   网页恢复内部目录，0700
    uploads/ / plans/        流式上传暂存、一次性预检计划
    pending/ / previous/     READY 待应用计划、失败回滚原数据
    last.json                最近恢复结果
```

Linux 套接字绝对路径不能超过 107 字节，启动会为最长合法插件 ID 预留长度，超出则提示改用更短的数据目录。加密密钥必须随主库备份；使用外部密钥时单独安全保存它。Rust 版不自动迁移 Go 数据库。

## 3. 已装配模块

| 模块 | 当前职责 |
|---|---|
| `config` / `secret` | 启动配置、密钥、口令与插件 secret 字段统一加解密/脱敏 |
| `db` | rusqlite bundled SQLite、单写连接、只读连接池、事务与迁移 |
| `backup` | 在线一致性快照、固定 UTC+8 调度与保留、可选口令流式导出、恢复预检/待应用及回滚 |
| `settings` / `template` | 强类型运行时快照、原子落库和变更订阅；歌词/封面模板共用校验 |
| `auth` | 四种插件凭据校验、认证失败预算、网页 Cookie 会话、用户与 API key |
| `plugins::store` | 安全解包、索引读取、URL/上传预检确认、热安装/卸载/升级与失败回滚 |
| `plugins::supervisor` / `process` | 发现、启停、握手与配置、健康检查、崩溃退避、故障持久化及标准输入 EOF 回收 |
| `plugins::client` | 插件控制面的 Unix HTTP 客户端，不与外网客户端混用 |
| `router` | 未解码的整段路径分流、可信客户端上下文、根/路径段挂载冲突、流式转发与交付接管 |
| `hostapi` | host.sock 上的八个能力分组；协议列出的全部 48 条能力已实现，按 kind 与令牌限制调用 |
| `catalog` | 多平台搜索、曲目窗口与长期落库、整榜快照、歌词/封面多级回落、换平台匹配 |
| `sources` | 实例存储/装载/原子切换、single 自动建实例、重启恢复、URL 更新、评分/冷却/暂停与调用统计 |
| `playback` | 共享准入、候选竞速/降档/换平台/兜底、真实探测、一次性票据、直链与结论缓存、诊断 |
| `media` | FFmpeg 前缀解码、音频跳转/代理/HEAD/严格 Range、传输取消与失败反馈；共用封面交付 |
| `coverart` | 图片安全抓取、实际解码/校验/缩放、磁盘缓存、稳定占位图与一次性票据 |
| `library` | 可读集合、歌单/历史/收藏/评分/队列、完整导入、乐观锁订阅与后台同步 |
| `stats` | 播放上报、正在播放、去重历史、网页累计进度、北京时间每日拆分与权限统计 |
| `web` | 嵌入式 SPA、十一个 API 领域、Cookie 权限/CSRF、安全错误与静态缓存 |
| `outbound` / `lxsc-outbound` | 共用公网目标限制、DNS 固定连接、策略隔离的短时复用、错峰多地址连接、逐跳重定向、有界响应与代理隧道 |

`lxsc-outbound` 每跳独立获取连接；新建时只连接当次解析并筛选的数字地址，IPv6/IPv4 保持族内顺序交错，约 250 ms 错峰启动，失败立即推进、首个成功取消其它尝试。复用只使用建立时已校验实际 IP 的既有 socket，不发生新的 DNS 解析，DNS 重绑定不能改变其目标；复用键包含 scheme、主机/端口、`allow_private` 与 `insecure`，自定义 Host 不影响键，代理固定于 Client。只有完整读体且连接仍可用才归还，取消、提前丢弃、超时、出错、超限与 `Connection: close` 都断开；空闲 15 秒主动关闭，每键最多 2 条、全局最多 32 条，最后一个 Client 释放即关闭空闲项。复用失败只重试一次新连接：确定未写出请求时恢复原体；已写出但没有收到任何响应字节时仅 GET/HEAD 且体可克隆才重放，新连接失败不重试，原有总期限与阶段预算不重置。

`AppState` 是 `Arc<AppServices>` 的轻量克隆，全部字段、唯一装配顺序与扩展登记点见 [开发指南](host-dev-guide.md)。曲库已经注入真实 `Sources` 与 `OutboundClient`，Web、TCP 和 Unix 能力入口共用同一服务实例。

播放预算与评分以当前 Rust 代码为准，不再指向 Go 分支：源取链 4 秒，取链与验证单次上限 8 秒，解码探测 3 秒，整体准备 30 秒；实例只分主力（normal）与兜底（fallback），角色由管理员按分区（QQ 音乐／其他平台）指定，新实例默认主力，不读清单 role。主力阶梯式竞速，固定失败合并窗口、评分、冷却和限流持久化；兜底不竞速/评分，主力与换源没有结果时按创建顺序依次调用。存在兜底时主力与换源合计上限 15 秒；只有本机无法解码时不进入兜底。详细语义见 [音源 API](web-api/sources.md) 和 [取流 API](web-api/stream.md)。

## 4. 数据库

SQLite 使用 WAL，开启外键；所有字段实际定义以 `migrations/0001_main.sql` / `0001_cache.sql` 为准。一般时间为 Unix 毫秒，例外是统计 `listening_days.day` 使用内部日序号，网页转换为北京时间日期。`meta` 保存 schema 版本与稳定 `serverId`。

### 4.1 用户与插件

| 表 | 关键字段 / 约束 |
|---|---|
| `users` | AUTOINCREMENT `id`、唯一 `name`、`password_enc`、`credential_version`、`is_admin`、`quality`、`created_at` |
| `api_keys` | AUTOINCREMENT `id`、`user_id`（级联删除）、唯一 `key_hash`、`label`、创建/过期/最近使用时间 |
| `settings` | `key` PK、JSON 文本 `value`；运行时写入后发布同一内存快照 |
| `plugins` | `id` PK、kind/version/enabled、origin/origin_url、segment/root_mount、加密 settings、安装/更新时间；清单每次从目录读取 |
| `plugin_storage` | 无外键，PK(plugin_id, BLOB key)，按字节序；值为合法 JSON <=64 KiB，可按卸载开关保留 |
| `source_instances` | 主体、加密 fields、fingerprint、meta/capabilities、state/error、URL/auto_update、检查结果与 retry_at、持久 update_slot/update_attempts、调度 role/tx_role（NULL 视为主力）与 dispatch_enabled/tx_enabled（QQ 音乐用 tx_*，其他平台用前者）、创建/更新时间 |
| `source_schedules` | instance_id PK（级联删除）、JSON payload；指纹变更作废调度 |

### 4.2 曲库与资料库

| 表 | 关键字段 / 约束 |
|---|---|
| `tracks` | `tr-<platform>-<key>` PK，UNIQUE(platform,key)，公共检索字段与含 extra 的完整 JSON |
| `track_fts_keys` / `tracks_fts` | 稳定整数检索键、trigram FTS5、增删改触发器 |
| `catalog_track_cache` | 浏览曲目的完整 JSON 与一小时 expires_at；独立于长期曲目 |
| `catalog_lyrics` | PK(track_id,config_key)、成功歌词 JSON 与过期时间 |
| `board_snapshots` | board_id、名称、有序 track_ids、完整 json、content_hash、duration_ms、内容 updated_at 与独立 refreshed_at |
| `playlist_covers` | 上传者、content_type、图片 BLOB、created_at；歌单关联外键删除时置空 |
| `playlists` / `playlist_tracks` | 所有者与公开属性、封面、创建/更新时间；曲目按 position 保序，允许重复项 |
| `playlist_history` | 变更前有序曲目标识，歌单只留最近十条 |
| `playlist_subscriptions` | 平台/remote_id、auto、version、单调 seen、next_at/last_at/error、持久 failures |
| `stars` / `ratings` | 每用户收藏身份/引用、评分 1–5；评分 0 通过接口删除 |
| `play_queues` | 每用户一份有序 track_ids、current_id、position_ms、changed_at/changed_by |

歌单 `revision` 不保存递增列，按有序 ID 列表 JSON 的 SHA-256 前 53 位计算无符号整数；`expectedRevision` 在写事务中比较。曲目引用写入与 `PreparedTracks::persist_in` 同事务，任何缺失或后续写入失败全部回滚。

### 4.3 播放与统计

| 表 | 关键字段 / 约束 |
|---|---|
| `now_playing` | PK(user_id,client)、track_id、updated_at；十分钟过期 |
| `history` | 用户、track_id、played_at；保存原始播放记录 |
| `listening_sessions` | UNIQUE(user_id,origin,session_key)、曲目/起点/未知时长；report_key/reported_at/history_recorded 支持客户端防重及网页进度 |
| `listening_days` | PK(session_id,day)、非负 milliseconds；北京时间日序号 |
| `playback_logs` | 请求/实际曲目、实例、安全音质/交付/结果、cached、开始/更新时间，保存三十天 |
| `playback_events` | log_id 级联、时间/stage/实例/平台/音质/状态/安全错误/耗时，每日志最多一百条 |

诊断日志与听歌历史分开，准备播放/下载/预检不能冒充一次实际 played。网页累计进度与同键 played 共用一条会话和历史，逐日取累计最大值，重试不重复计数。统计查询同一数据库快照并复核用户权限。

### 4.4 `cache.db`

`playback_urls` 以 `(track_id,quality)` 为主键，记录 URL、实际音质、实例、创建/过期/最近使用时间。`cache_meta` 保存配置指纹，实例或选源/出站设置变化隔离旧缓存。缓存库不是用户资料备份的替代品。

### 4.5 数据备份与恢复边界

`backup` 使用只读主库连接执行 `VACUUM INTO` 生成一致性快照，打包 `manifest.json`、`lxsc.db` 及文件模式的 `secret.key`。不复制插件包、config.yaml、cache.db、封面缓存或 run。外部密钥不入包，恢复时要求外部模式与指纹匹配；文件密钥包不能恢复到仍配置外部密钥的实例。服务端 `backups/` 副本不加密，仅导出时可按口令用 Argon2id 与 AES-256-GCM STREAM 流式加密。

自动设置独立保存在 `settings` 表，不进入 `RuntimeSettings`：默认开启、每日固定 UTC+8 04:00、保留最近 7 份（可调 1–60），错过最近应执行时刻则启动 5 分钟后补做一次。手动备份不自动清理，恢复前快照独立保留最近 3 份；所有备份/恢复操作串行，冲突返回 `busy`。

网页恢复先上传/选择、校验归档摘要与数据库完整性/版本/密钥，生成 15 分钟预检计划；确认前创建 `pre_restore`，随后将计划原子转为 pending 并最后写 READY。宿主优雅关闭并在同一进程内重新启动，在获得数据目录锁后、加载密钥/打开数据库前应用 pending；主库、WAL/SHM 与文件密钥先移至 previous，应用及后续打开/迁移失败时回滚原数据，成功后清理 previous 与可重建的直链缓存。HTTP 202 不代表最终成功，`lastRestore` 才记录最终结果。

恢复回退用户、口令与所有主库资料，网页登录内存会话随重启清空。插件目录不回退：登记存在但目录缺失则网页 `manifestMissing=true`；本机额外合法目录重新发现、以 local 来源默认启用并尝试启动；同 ID/类型版本不一致时以本机版本覆盖登记，保留备份 enabled/settings 等元数据并清旧 fault。挂载/平台冲突及清单/入口无效仍按现有 Supervisor 逻辑处理。完整 API、限制与警告见 [数据备份与网页恢复](web-api/backups.md)。

## 5. `/web`

- `/` 和 `/web` 跳转到 `/web/`。SPA 与图标、JS/CSS、`NOTICE.txt` 来自编译期嵌入资源，不依赖磁盘前端目录或 Node 服务。
- `/web/api` 与未知子接口统一 HTTP 404、JSON `not_found`，不得回落 HTML；已注册 API 方法不匹配为 JSON 405。
- GET/HEAD 静态请求支持 ETag；哈希资源 `public, max-age=31536000, immutable`，入口 HTML 和非哈希资源 `no-cache`。无扩展名的网页路由可回落 SPA，缺失 `assets/` 或带扩展名资源返回 404。
- 登录使用同源 Cookie，管理端点需要管理员；写接口统一 CSRF 和正文类型校验，未知 API 没有旧版 501 占位。
- 空插件库管理员进入市场安装引导；初始索引 `versions: []` 正常显示说明，没有兼容版本时不虚构安装项。市场与 URL/上传预检、升级回滚、实例设置均由真实宿主能力支撑。
- 普通用户可搜索/播放、查看歌词、管理歌单/导入/订阅/收藏/评分/队列、统计与接入地址；管理员另有插件、音源、用户、全站设置与数据备份/恢复。
- 网页取流走 `/web/api/stream/{id}`，共用服务插件的 Playback 与 Media。前端严格类型、单测和提交产物由 `LXSC_DX_SLOT=p1 web/rebuild --check` 统一验证。

## 6. 生产构建与发布边界

生产 Dockerfile 的 Rust builder 和 FFmpeg builder 在目标架构运行，musl 静态宿主与最小 LGPL 解码器进入 Alpine 3.24 运行层，uid 1000、`/data` 卷、端口 8080、`wget /healthz` 健康检查。运行层绝不预装插件；`ci` target 直接拷贝 `.ci/bin/${TARGETARCH}/lxsc`，不触发无关源码 builder。

CI 统一通过容器执行格式、严格 Clippy、全 workspace 测试、JS/网页产物一致性和索引/清单/工具回归。宿主与插件独立维护版本。Release 按标签和插件生产依赖的改动确定构建范围，核对插件各自的 Cargo 版本与清单。两个原生 runner 分别构建选定产物，宿主发布还需验证镜像解码并合并 `linux/amd64,linux/arm64` 标签。稳定发布后只将本次新增的真实插件版本合入 main 的官方索引。详见 [选择发布范围](../README.md#选择发布范围)。

库结构调整应新增经过协调的正式迁移，不在已投入使用的版本 1 初始 SQL 上悄悄修改。历史并行开发曾合并初始迁移，已处于版本 1 的数据不会自动重跑；测试使用新的临时数据目录，不能删除有价值的数据来绕过迁移。
