# 宿主开发指南

H1（用户、认证、设置）、H2（安全安装与插件热管理）、H3（曲库）、H4（音源编排、播放准备与音频交付）、H5（资料库与统计）、H6（内置网页）和 H7（安全出站与封面）均已合并装配。插件契约以 [插件协议](plugin-protocol.md) 为准，内部职责见 [宿主设计](host-design.md)，网页接口见 [Web API 索引](web-api/README.md)。本文保留集中登记与并行开发约定，不再把已经接实的领域写成占位。

## 1. 最终目录与领域边界

以下路径相对 `crates/lxsc-host/`。同目录的 `tests.rs`、`*_tests.rs` 为相应领域回归，不将业务重新堆进中央文件。

```text
Cargo.toml
build.rs                    按路径排序生成 include_bytes! 嵌入表；不调用 Node/npm
assets/web/                 已提交 SPA 产物、哈希 JS/CSS、图标、完整 NOTICE.txt
src/
  main.rs / lib.rs          二进制、模块登记、管理员初始化、启动与优雅退出
  state.rs                  AppState 与共享服务唯一异步装配点
  config.rs / secret.rs     启动配置与统一加密器
  secret/fields.rs          secret 字段加解密、脱敏与补丁语义
  auth.rs / auth/           AuthService、会话、认证失败预算
  settings.rs / settings/   强类型运行时快照、原子写入、变更订阅与校验
  backup/                   在线数据快照、自动调度、口令导出与网页恢复
    mod.rs / service.rs      集中导出、共享 BackupService 与串行操作/调度生命周期
    models.rs / types.rs     API/归档对象及备份领域错误
    schedule.rs             固定 UTC+8 日时刻与补漏计算
    archive.rs / crypto.rs  固定条目归档与有界验证、Argon2id/AES-GCM STREAM
    apply.rs                持锁启动时应用 pending、previous 回滚与恢复结果
    plugins_tests.rs        真宿主/数据库/网页接口的恢复后插件对账回归
  template.rs               歌词/封面共用模板解析、字段编码与展开
  outbound.rs               共用安全出站包装；实现曲库 MetadataHttp
  router.rs                 原始路径分流、可信请求上下文与流式插件转发
  catalog/
    mod.rs                  曲目读取、写入预检及真实 SourceMetadata 接缝
    settings.rs             从 SettingsService 投影，不直读数据库
    backend.rs              就绪平台与协议响应校验
    search.rs               多平台合并、NDJSON 进度与取消
    directory.rs            歌手、专辑与在线歌单
    boards.rs               整榜拼接、快照、预热
    lyrics.rs / cover.rs    元数据多级回落、首选/自定义封面地址
    cache.rs / admission.rs 在途合并、缓存与共享准入
    matching.rs / ids.rs     换平台匹配与标识解析
    http.rs                 Web/宿主能力共用输出边界
    tests.rs
  sources/
    mod.rs / backend.rs     实例装载、就绪视图、原子切换与插件调用
    schedule.rs             normal 评分、窗口、冷却、暂停及持久状态
    statistics.rs           音源调用统计与安全诊断
    updates.rs              URL 自动更新、持久预算与重启恢复
    tests.rs
  playback/
    mod.rs / admission.rs   共享播放准备、准入与退出控制
    selection.rs / work.rs  候选与降档、换平台、兜底、共享准备与预取等待
    policy.rs / plan.rs     自适应首批、追加间隔、音质等待与只读调度预览
    race.rs / attempt.rs    有界竞速、慢请求替换、单次取链与真实验证
    cache.rs / tickets.rs   配置代次、直链/结论缓存及一次性票据
    tests.rs
  media/
    mod.rs / audio.rs       已实现跳转/代理交付、HEAD、Range、取消与失败反馈
    range.rs                严格范围解析与上游响应核验
    probe.rs / probe/tests.rs  有界音频前缀与 FFmpeg 真实解码
    cover.rs / cover_tests.rs  Web/服务插件共用封面交付
  coverart/
    mod.rs / resolve.rs     图片抓取、目标权限、catalog.remote_cover 接缝
    image.rs / cache.rs     纯 Rust 图片处理与磁盘缓存
    tickets.rs / work.rs    一次性票据、合并抓取与期限
    tests.rs
  library/
    mod.rs                  可读集合、歌单、收藏、评分、队列及事务
    import.rs               完整分页导入与限制
    subscriptions.rs        订阅、后台同步、乐观锁及失败退避
    tests.rs
  stats/
    mod.rs / date.rs        played、网页进度去重、北京时间归日与权限统计
    tests.rs
  plugins/
    mod.rs / supervisor.rs  发现、启停、配置、故障退避与挂载
    process.rs / client.rs  子进程、握手、EOF 退出与控制面 Unix HTTP
    supervisor_h1_tests.rs
    store/
      mod.rs / index.rs     安装服务、真实索引校验与兼容版本
      archive.rs / download.rs  安全解包、有界下载/上传及预检
      lifecycle.rs          热安装、升级回滚、卸载与恢复
      tests.rs
  db/
    mod.rs / core.rs        登记、连接、事务入口、迁移、meta、通用设置键值
    users.rs / api_keys.rs  用户凭据、首次管理员与 API key
    settings.rs / plugins.rs / storage.rs
    tracks.rs / covers.rs   曲目窗口/长期曲目/FTS/歌词/榜单、上传图与权限
    sources.rs              实例、更新预算及调度存储
    url_cache.rs / playback_logs.rs
    library.rs / library/{import,subscriptions}.rs
    stats.rs / stats/query.rs
  migrations/
    0001_main.sql / 0001_cache.sql
  hostapi/
    mod.rs                  Bearer 鉴权、调用方、可信上下文、ApiError 与总路由
    info.rs                 8.1 信息与运行时设置
    auth_users.rs           8.2 认证与用户
    catalog.rs              8.3 曲库
    library.rs              8.4 资料库
    reporting.rs            8.5 播放上报与历史
    playback.rs             8.6 准备播放
    cover.rs                8.7 封面准备
    storage.rs              8.8 私有存储
    tests.rs / cover_tests.rs  全部 48 条能力登记、提取器与权限回归
  web/
    mod.rs / assets.rs      API 总路由、SPA/静态嵌入、ETag 与缓存策略
    error.rs / extract.rs   WebError、LoggedInUser、AdminUser、WebContext、WebJson
    auth.rs / users.rs / settings.rs / plugins.rs / sources.rs
    catalog.rs / cover.rs / library.rs / stats.rs / stream.rs
    backups.rs              管理员备份列表/设置、二进制导出上传、预检确认恢复
    h1_tests.rs / plugins_tests.rs / sources_tests.rs / cover_tests.rs / stream_tests.rs
  integration_tests.rs      同一状态的本地代理、曲库、封面与 Web 联调
```

工作区其它关键目录：

```text
crates/lxsc-proto/           完整协议对象、清单/索引与独立校验
crates/lxsc-plugin-sdk/      插件服务、宿主能力客户端、Unix HTTP、配置与令牌
crates/lxsc-outbound/
  src/lib.rs                有界响应、总期限/读空闲、逐跳重定向与响应信息
  src/pool.rs               策略隔离短时池、主动过期/取消、请求字节与未发送体保留
  src/transport.rs          公网分类、DNS 固定/错峰连接、HTTP CONNECT/SOCKS 隧道
  src/tests.rs              本地 DNS/连接/代理/响应体回归
crates/lxsc-jsrt/            只由需要 JS 的插件依赖，宿主不包含 JS 引擎
plugins/{sources,platforms,services}/<id>/  独立原生插件与各自清单
plugins/index.json          index: 1；发布前五项 versions: []
web/                        SPA 源码与 rebuild，依赖放容器缓存，不生成源码 node_modules
tests/fixtures/tests/
  end_to_end.rs / h1_end_to_end.rs / h2_plugins_e2e.rs
  catalog.rs / cover_end_to_end.rs / h1_h3_h7_integration.rs
  h4_playback_e2e.rs / h5_library_stats_e2e.rs
scripts/                    dx、单/双架构打包、真实包索引、最小 FFmpeg 与镜像解码验证
Dockerfile / docker-compose.yml / .github/workflows/  生产构建与 CI/Release
```

宿主与 SDK 共用 `lxsc-outbound` 的目标检查与传输，不各自维护公网名单。每跳独立取连接；新建连接重新解析并校验，既有连接仅在 scheme、目标主机/端口、私网许可和证书策略相同的池中复用。复用不触发 DNS，实际 IP 已在建立时固定校验，因此不放宽 SSRF/DNS 重绑定边界。完整读体后才归还；探测读取前缀后丢弃、音频转发取消、错误/超时/超限仍立即中止驱动。池默认空闲 15 秒主动关闭，每键 2 条、全局 32 条，最后一个 Client 释放关闭空闲连接且中止清理任务。复用上的失败最多换新连接重试一次，未写出请求可恢复原体；已写出且没有任何响应字节时仅 GET/HEAD 可克隆体允许重放，各阶段和总期限不重置。多地址只来自当次筛选结果，IPv6/IPv4 交错、约 250 ms 错峰；代理端点也使用此实现，隧道目标仍可逐地址顺序尝试。插件控制面继续用 `plugins/client.rs` 的 Unix HTTP，不能混用外网出口。数据库查询写在 `db/<领域>.rs` 的 `impl Db` 中；子路由返回 `Router<AppState>`，Web 登记相对路径，由 `web/mod.rs` 挂到 `/web/api`，最终 TCP/Unix 入口才绑定同一状态。

## 2. 登记点与完整共享状态

| 要增加什么 | 修改位置 | 最小改动 |
|---|---|---|
| 新业务模块 | `src/lib.rs` | 一行 `mod <领域>;` |
| 新数据库领域 | `src/db/mod.rs` | 模块声明；需要暴露领域类型时再导出 |
| 新能力分组 | `src/hostapi/mod.rs` | 模块声明与 `.merge(<领域>::router())` |
| 新 Web API 领域 | `src/web/mod.rs` | 模块声明与 `.merge(<领域>::router())` |
| 新共享服务 | `src/state.rs` | `AppServices` 字段及 `AppState::new` 初始化；不增加位置参数 |
| 已有分组的新路由 | 相应 `hostapi/*.rs` / `web/*.rs` | 八个能力分组、十一个 Web API 领域已经登记 |
| 音频交付/验证 | `media/audio.rs` / `media/probe.rs` | 沿用真实票据、可信客户端上下文及安全出站 |
| 封面地址/图片 | `catalog/cover.rs` / `coverart/` | 元数据与安全图片处理分离，不重复查库/展开模板 |
| 前端源码/提交产物 | `web/` / `assets/web/` | 经 `web/rebuild` 重建，Cargo 不运行 npm |

`crate::AppState` 可克隆并 `Deref` 到 `Arc<AppServices>` 中的服务；因为配置/密钥可能含秘密，不实现 `Debug`。`AppServices` 的**全部 17 个字段**如下：

| 字段 | Rust 类型 | 用途 |
|---|---|---|
| `config` | `Config` | 启动监听、代理、可信反代和索引配置 |
| `db` | `Db` | 主库/缓存库、事务和只读池 |
| `secret_box` | `SecretBox` | 共用已加载密钥，不重复读取 secret.key |
| `supervisor` | `Supervisor` | 插件进程、令牌、状态、配置和挂载 |
| `plugin_store` | `PluginStore` | 索引、预检确认、热安装/卸载/升级与回滚 |
| `catalog` | `Catalog` | 元数据、临时/长期曲目、榜单、歌词/封面及匹配 |
| `requests` | `RequestRegistry` | 原客户端可信请求登记与交付关联 |
| `settings` | `SettingsService` | 强类型运行时设置与订阅 |
| `auth` | `AuthService` | 凭据、Cookie、用户/API key 与认证预算 |
| `outbound` | `OutboundClient` | 共用安全 HTTP 出口 |
| `covers` | `CoverService` | 图片解析、权限、缓存和票据 |
| `library` | `Library` | 歌单、导入、订阅、收藏、评分和队列 |
| `stats` | `Stats` | 播放上报、去重历史、累计进度和统计 |
| `sources` | `Sources` | 实例装载、URL 更新、调度及 SourceMetadata |
| `playback` | `Playback` | 共享选源、真实探测、缓存、票据和诊断 |
| `backups` | `BackupService` | 数据快照、自动保留、下载授权、恢复预检与确认 |
| `restart` | `CancellationToken` | 恢复确认后通知二进制入口进行进程内重启 |

唯一装配入口保持 `AppState::new(config, db, secret_box, supervisor, requests).await?`，返回 `anyhow::Result<AppState>`。装配顺序为：

1. `SettingsService::load` → `AuthService` → `OutboundClient`。
2. `PluginStore` → `Sources` → `Catalog`（构造时注入真实 `SourceMetadata`）。
3. `Playback` → `CoverService` → `Library` → `Stats`。
4. 共享重启 `CancellationToken` → `BackupService`（复用同一 `Db`、`SecretBox` 与重启通知）。

曲库获得同一份设置和实际安全出口，生产状态已接入真实音源歌词/图片，不用 `NoSourceMetadata` 冒充尚未合并的领域。TCP、host.sock、Web API 不得另建实例。

### 启动与退出

`Host::start` 先准备短数据目录、取得排他 `.host.lock`，再由 `backup::apply` 检查 READY 待恢复计划；必须在加载 `SecretBox`、打开主库与迁移之前应用，失败时回滚 previous 后重新使用原数据。随后准备 0700 的 run、加载密钥、打开数据库并读取稳定 serverId，在监听前 `Db::bootstrap_admin`。空用户库必须提供合法初始口令；已有用户不被覆盖。绑定 TCP/0600 host.sock 并装配状态后，依次启动 Sources、Playback，发现并启动磁盘插件，再启动 Catalog 预热和 Library 订阅；`Host::start` 成功组装全部服务并完成插件发现后调用 `state.backups.start()` 启动备份调度。

恢复确认通过共享 `restart` 取消令牌请求进程内重启；`Host::restart_requested().await`（测试可调用）等待该通知。二进制 `entrypoint` 以同一份 `Config` 循环执行 `Host::start`，并在终止信号、终端信号或 `restart_requested()` 之间选择；恢复通知走下一轮 `Host::start`，普通信号则退出循环。优雅退出时先调用 `state.backups.shutdown().await`，停止调度并等待快照/恢复文件操作结束，再停止新 TCP 请求并向 Playback 请求停止、收尾 TCP；随后依次等待 PluginStore、Library、Playback、Sources、Catalog、Settings、Supervisor 退出，最后停止 host.sock、删除套接字、释放排他锁。插件停止期间仍可调用宿主能力。`Drop` 路径调用 `state.backups.request_stop()`，并向其它后台服务发出取消；它不替代需要等待子进程回收的 `Host::shutdown().await`。

## 3. 共享约定与领域接缝

### 强类型设置与模板

- 领域读取 `state.settings.snapshot()` 得到不可变 `Arc<SettingsValues>`；更新统一 `state.settings.update(patch).await`。校验、单事务持久化、快照发布、网络配置下发由设置服务负责，直接 `db.set_setting` 不会刷新运行时快照，只适用于其它领域键或启动前准备夹具。
- 用快照的 `is_configured(key)` 配合其数值，避免新标记配旧值；订阅用 `subscribe()` 的 watch 接收器。
- 搜索/榜单未配置列表时追加就绪自定义平台，显式 `[]` 表示全部关闭；停用/故障的平台不返回。`showBoards=false` 关闭列表和预热，旧展示偏好不能截断整榜。
- 自定义歌词/封面模板共用 `template::parse_template`；空串关闭，占位符只能进入路径/查询值，不能控制主机。曲库负责展开，图片领域拿到的是完整 fallback 地址。
- configure.network 是 `allowPrivate` 布尔及 `maxConcurrent` / `timeoutMs` / `maxBodyBytes` 三个数值；`proxy` 始终是启动配置。普通出站在请求开始读取网络快照，封面交付每次读取 coverMode，修改不要求重启。

### 数据库事务与迁移

优先使用 crate 内 `Db::main_read_tx`、`main_write_tx`、`cache_read_tx`、`cache_write_tx`：移入 `Send + 'static` 的有所有权数据，闭包接收 `&rusqlite::Transaction<'_>`、返回 `anyhow::Result<T>`，`T: Send + 'static`。不得跨 `.await` 持有连接、语句或行引用。读取用只读池/延迟事务，写入用单写连接/立即事务；成功提交、错误回滚，旧连接入口为兼容保留。

初始迁移已经合并各领域的最终表，涵盖 AUTOINCREMENT 用户/API key、FTS 键/触发器、曲目窗口/歌词/完整榜单、实例调度与更新预算、资料库订阅、播放日志和去重统计。已处于版本 1 的数据不会重跑初始迁移；后续结构变更应协调新增正式迁移，不延续开发阶段抢改 0001 的做法，也不各自抢迁移编号。测试使用新的临时目录，不能删有价值数据来绕过迁移。

### 提取器、48 条能力与错误

- 八个 `hostapi` 分组已实现协议全部 **48 条宿主能力**，保留 `for_each_host_endpoint!` 登记覆盖。`CallingPlugin` 校验 Bearer；source/platform 只允许 info/settings/storage，service 按协议调用全部能力，合法路由不会因为旧占位说明误落 `unsupported`。
- `ClientRequestContext` 读取入口保存的原客户端方法/头/地址/HTTPS，不能信任插件转述的头。可选关联用 `Option<ClientRequestContext>`，准备播放与封面必须关联真实 request ID。
- Web 用 `LoggedInUser` / `AdminUser`、`State<AppState>`、`WebJson`；每次重新读取用户与 credentialVersion，API key 不能替代网页 Cookie。
- 十一个 API 领域均已实现，统一 CSRF、JSON 正文、上限与安全响应。未知 `/web/api` 为 404 JSON `not_found`，不能回落 SPA；静态资源缺失 404、合法无扩展网页路径回落嵌入 SPA，不再有文本 501 占位。
- 错误由 `ApiError` / `WebError` 的领域转换统一输出 `{"error":{"code":"…","message":"…"}}`，不回显数据库、秘密、签名 URL 或上游自由文本。畸形 JSON 由真实提取器给 bad_request，不人为改成 unsupported。

### H2：插件安装与热管理

`state.plugin_store` 已接实索引、URL/上传预检确认、安装/升级/卸载和失败恢复，与 Supervisor 发现、启停、挂载共同工作。下载经 `state.outbound` 显式限制正文与总期限，边读边检查，不先读完整大包。索引版本按协议与真实 size/hash 校验，归档拒绝危险路径/链接/特殊文件；架构入口、清单身份与握手都必须匹配。

`Supervisor::set_settings(id, patch)` 保持补丁语义：省略保留、null 清除覆盖并回落默认，secret 加密落库、解密下发、外部读值脱敏。`ready_platforms()` 只给启用且就绪的平台，同名平台取插件顺序首个，不泄露令牌/连接/设置。升级失败恢复旧目录、配置及挂载，不把失败新包当作已安装版本；取消暂存或重启清理不等于卸载旧插件。

### 数据备份与网页恢复

`backup::BackupService` 持有同一已加载密钥和 `Db`，统一负责在线快照、调度、保留、下载授权、上传与预检；`web/backups.rs` 只处理管理员/Cookie、正文与统一错误边界，不另建数据库或密钥。备份设置独立保存在 `settings` 表，不塞进 `RuntimeSettings`。自动任务固定 UTC+8，默认 04:00、开启、保留 7 份（范围 1–60），错过最近应执行时刻在启动 5 分钟后补一份；手动不自动清理，恢复前快照只留 3 份。

本机 `backups/` 与恢复内部目录为 0700，备份文件与应用后的数据库/文件密钥为 0600，本机副本始终未加密。导出使用一次性、绑定用户的 5 分钟下载 token，可选 Argon2id + AES-256-GCM STREAM；正文与加解密必须流式、有界，不把 1 GiB 上传或整份下载读入内存。二进制恢复上传仅该明确登记的路由允许 `application/octet-stream`，仍须通过同源检查，不能顺便放宽 JSON 路由。

prepare 必须验证归档条目、摘要、SQLite 完整性/版本和密钥配套性后才签发 15 分钟计划；外部密钥包只接受当前相同外部密钥，文件密钥包拒绝当前仍配置外部密钥的实例。确认先建 `pre_restore`，原子转移计划并最后写 READY，再以进程内重启应用。`backup::apply` 的 previous 与持久日志负责应用和数据库迁移失败的回滚；备份服务退出须先停止调度并等待在途文件/数据库操作，再允许释放锁重启。HTTP 202 与 `/healthz` 200 都不能代替 `lastRestore.ok` 的最终结果。

恢复只还原主库与适用的文件密钥，不含插件包、config.yaml 或缓存。重启清空全部网页登录会话，用户和凭据回到备份时状态；前端重新登录并核查 `lastRestore`。`backup/plugins_tests.rs` 用真实 Host、SQLite、Cookie 与管理 HTTP 覆盖三种启动对账：缺本机目录的登记项 `manifestMissing=true`；本机多出的合法插件重新登记、默认启用并实际尝试启动；版本不一致以本机版本覆盖登记，保留 enabled/settings 等元数据且清旧 fault。合成插件只证明启动尝试，不伪造握手 Ready。更完整的契约和管理员限制见 [备份 API](web-api/backups.md)。

### H4：音源、播放与真实音频

Sources 已实现实例持久化、脚本加载与切换、single 自动实例、URL 更新预算、重启恢复、normal 评分/暂停/冷却及 fallback。Catalog 的 `SourceMetadata` 是真实 Sources，歌词/图片/指纹与缓存代次均已贯通。

Playback 共用 `catalog.track` / `cross_candidates` 等，不重建搜索缓存；选源、降档、换平台及最后兜底都必须经过有界前缀和 FFmpeg 真实解码验证，不能仅凭 Content-Type 当作音频。一次性票据绑定调用插件和原请求，Media 已实现消费、redirect/proxy/force_redirect、GET/HEAD、严格 Range、取消与传输失败反馈；Web stream 复用同一路径。

探测经安全出口带 `Range`、`Accept-Encoding: identity` 和有界正文。长期代理允许 `max_body_bytes=None` / `total_timeout=None`，仍保留读空闲超时，以响应流构造 Body，不一次性读完整文件。不透传客户端认证到上游，不在错误或诊断中泄露带签名直链。

### H5：资料库、订阅与统计

Library 已接实可读集合/搜索、歌单及十条历史、收藏/评分/队列、完整分页导入、持久乐观锁订阅和后台同步。写入前 `catalog.prepare_tracks(ids)` 一次报告全部缺失；将 `PreparedTracks` 移入同一个资料库写事务并 `persist_in(tx)`，后续失败全部回滚，不用另一事务提前保存部分曲目。`local_search_in` 在 SQL 分页前过滤用户可读 ID；内部保留 extra，仅在对外边界删除。

`revision` / `expectedRevision` 是 0..2^53-1 的无符号整数：有序曲目 ID 列表 JSON 的 SHA-256 前 53 位。顺序、重复和空列表参与，名称等元属性不参与，检查与写入同事务。

Stats 已实现 nowPlaying/played、原始历史、播放去重、网页累计进度和北京时间跨日汇总；准备播放和诊断日志不是实际听歌事件。客户端重试或同一网页会话反复上报不能多算历史/时长，统计在同一快照核验用户权限。

### H7：封面与安全出站

`covers.prepare` 检查目标/权限并签发绑定插件的 30 秒一次性票据，`media::serve_cover` 与 Web 共用。上传图优先；歌单无上传图取首个有已落库元数据的曲目，继续 Catalog 的本地/平台 pic/音源 pic/自定义地址回落。榜单用稳定本地图，不扫描整榜首曲。

封面首选抓取、重定向校验、自定义回落（含 URL 引用）与自定义歌词统一遵循管理员的 `networkAllowPrivate` 设置：默认 `false` 时仅允许公网，显式开启后允许私网。封面磁盘缓存、旧图兜底、合并抓取的失败缓存与自定义歌词数据库缓存均按 `public` / `private` 作用域隔离；公网作用域请求固定仅公网，私网作用域仍受实时设置约束，动态切换时不会复用另一作用域的结果或失败结论。自定义歌词仍有 5 秒总期限、256 KiB 正文上限；图片校验、资源上限及客户端头隔离不变。其它外网调用依然用同一 `lxsc-outbound`，逐跳连接/目标策略检查（新建时固定 DNS）、重定向与代理隧道不能旁路。

### H6：前端嵌入

Vue 3/Vite/TypeScript/Naive UI 的源码在根 `web/`，提交产物在 `assets/web/`。宿主 `build.rs` 按确定顺序 include_bytes!，构建与运行都不执行 npm，生产容器没有 JS 工具链。静态 GET/HEAD、ETag、哈希资源一年 immutable 和入口 no-cache 由 `web/assets.rs` 统一处理。

`web/rebuild --check` 在容器缓存安装锁定依赖，严格 vue-tsc、vitest、Vite、完整许可生成和提交产物逐字节比较全部通过才成功；修改源码后用不带 --check 的命令更新产物。不能只跑 Vite 就声称类型/单测或产物一致性通过。

## 4. 检查、测试与打包

所有 Cargo、Node/npm 都通过本工作树 Docker 脚本执行，不装本机 Rust，不在源码生成 node_modules。并行工作树用各自 `LXSC_DX_SLOT`；dx 按 `docker/` 构建上下文内容的 SHA-256 标签检查开发镜像，内容变化时自动重建。CI 在 runner 临时目录设置 `LXSC_DX_CACHE_DIR`，将 Cargo 的 registry/index、registry/cache、git/db 和 Node 的 npm-cache 绑定到容器对应缓存路径；target 仍使用独立 Docker 卷，不纳入跨运行缓存，也不缓存 node_modules。以下用 `p1`，构建并发保持 dx 默认：

```sh
LXSC_DX_SLOT=p1 scripts/dx cargo fmt --all --check
LXSC_DX_SLOT=p1 scripts/dx cargo clippy --workspace --all-targets -- -D warnings
LXSC_DX_SLOT=p1 scripts/dx cargo test --workspace
LXSC_DX_SLOT=p1 scripts/dx cargo test -p lxsc-test-plugins --test end_to_end --test h2_plugins_e2e

LXSC_DX_SLOT=p1 plugins/sources/lx/js-bridge/rebuild --check
LXSC_DX_SLOT=p1 plugins/platforms/musicsdk/js-bridge/rebuild --check
LXSC_DX_SLOT=p1 web/rebuild --check
LXSC_DX_SLOT=p1 scripts/dx node scripts/generate-plugin-index.mjs --check
LXSC_DX_SLOT=p1 scripts/dx node --test scripts/plugin-tools.test.mjs
```

只修格式同样用 dx `cargo fmt --all`。禁止放开 workspace `unsafe_code = "forbid"`，依赖必须兼容 musl 静态链接。不要执行 Docker prune / `scripts/dx --clean` / 删除共享镜像卷；只精准清理自己创建的临时资源。

- 数据库测试用 tempfile 新目录与 `Db::open`；`AppState::for_test` 仅 cfg(test)，建立 admin/test-admin-password 并异步装配全部服务，不监听、不启动插件或预热，不能移除其默认管理员行为。
- 真宿主测试提供合法首启口令或已有用户库，使用短 `/tmp` 数据目录、`127.0.0.1:0` 和 `Host::local_addr()`，结束显式 `shutdown().await`。
- fixtures 经 `CARGO_BIN_EXE_fixture-*` 取得源/平台/服务二进制，放临时类型目录、入口 0755，等待 Ready；不修改生产退避参数加速测试。
- 保留生命周期、H1/H2、Catalog/Cover、H4/H5 与跨域回归；跨域使用合成公网地址和本地 CONNECT 代理，不依赖公网歌曲或任意外部测试文件。FFmpeg 由 dx 环境提供，H4 必须跑真实解码。
- 48 条能力登记覆盖与提取器/权限测试必须保留。没有遗漏的待实现分组；能力合法性、畸形正文与 kind 禁止各自走真实错误边界。

旧三/四参数打包入口兼容测试夹具，新模式用 `scripts/package-plugin <插件目录> <输出.tar.gz> --bin linux-amd64=<文件> --bin linux-arm64=<文件>`。工具按清单真实入口打确定性归档，官方索引从包内清单与真实压缩字节生成，单个版本一个双架构包。工具回归可设置 `LXSC_HOST_BINARY=/cache/target/debug/lxsc`，额外启动真宿主验证初始/已发布索引和上传预检；完整用法见根 README。

中央模块、共享状态、迁移、Cargo 清单与跨插件契约仍需协调。每个官方插件独立维护 Cargo 版本和同版清单。CI 核对全部官方清单，Release 核对选定插件的变更和版本，缺失清单或任一选定插件缺少双架构产物时中止发布。详见 [选择发布范围](../README.md#选择发布范围)。
