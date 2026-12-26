# lxsc

**纯 Rust 音乐宿主，配合独立原生插件，把在线曲库、音源、网页播放器和音乐客户端接到一起。**

宿主 `lxsc` 是一个可静态链接的 Rust 可执行文件，负责用户、曲库、资料库、选源、真实音频解码验证、媒体交付与插件管理。插件是独立子进程，通过 Unix 套接字上的 HTTP 协议通信。**宿主不包含 JS 引擎**；只有洛雪音源与 musicSdk 插件依赖隔离的 QuickJS 运行时。Vue 3 网页产物已嵌入宿主，不需要额外的 Node 服务。

生产镜像支持 `linux/amd64`、`linux/arm64`，只包含宿主和最小静态 FFmpeg，**不预装任何插件**。插件由管理员在 `/web/` 市场安装、上传可信插件包，或放入数据目录作本地测试。

> 这是纯 Rust 插件化版本，不兼容早期 Go 版数据库和旧的 SDK worker 等配置。请使用新的数据目录，不要直接挂载有价值的旧库。`main` 分支已通过 GitHub Actions 自动构建并推送 `ghcr.io/lengyuesky/music-rust:latest` 双架构镜像。官方插件在网页市场独立发布与升级。

## Docker Compose：5 分钟部署

准备 Docker Engine / Docker Desktop 与 Compose v2，直接使用根目录的 [docker-compose.yml](docker-compose.yml) 即可拉取 `ghcr.io/lengyuesky/music-rust:latest` 启动服务：

```sh
mkdir -p data
# Linux 绑定目录须允许容器 uid/gid 1000 写入；按实际文件权限调整。
# sudo chown 1000:1000 data

# 生成并保存首次管理员口令。也可自行设置至少 12 字符的随机强口令。
export LXSC_ADMIN_PASSWORD="$(openssl rand -base64 24)"
printf '首次管理员 admin 的口令（请妥善保存）：%s\n' "$LXSC_ADMIN_PASSWORD"

docker compose pull
docker compose up -d
docker compose logs -f lxsc
```

1. 打开 **`http://服务器地址:8080/web/`**，用 `admin` 和刚才设置的口令登录。
2. 空插件库会进入首次安装引导。在市场安装 **musicSdk 平台插件**、需要的**音源插件**，以及客户端所需的**服务插件**。
3. 在“音源”里上传或 URL 导入你有权使用的洛雪 `.js` 脚本；使用 ChKSz 时为其唯一音源实例填写 API 密钥。仅安装插件不会凭空生成可用音源脚本或授权。
4. 等待插件状态为“就绪”，搜索一首歌并播放。网页播放器不需要服务插件；Subsonic / 飞牛客户端则需要对应服务插件。

`LXSC_ADMIN_PASSWORD` 去掉首尾空白后须至少 12 个字符且不同于用户名；空用户库未提供口令时宿主拒绝启动。它只用于首次创建管理员，已有用户不会被环境变量覆盖。Compose 示例每次启动都要求该变量存在，可在权限为 `0600`、不提交到 Git 的 `.env` 中保存，或在当前终端继续导出；改密请使用网页，不要把启动配置当作重置接口。

正式部署应在受控反向代理后提供 HTTPS。默认 `trust_proxy=false`，不会盲信 Cloudflare 或客户端转发头。只有确实部署了可信反代时，才同时配置 `LXSC_TRUST_PROXY=true` 和真实代理 CIDR 的 `LXSC_TRUSTED_PROXIES`；不要使用 `0.0.0.0/0` / `::/0`。在反代场景可将 Compose 端口改为 `127.0.0.1:8080:8080`。

### 镜像与索引版本

容器镜像统一发布到 GitHub Container Registry（`ghcr.io/lengyuesky/music-rust`），同时支持 `linux/amd64` 与 `linux/arm64`：

- `latest` / `main` / `sha-<7位哈希>`：推送影响宿主镜像的改动到 `main` 分支或手动触发[容器构建工作流](.github/workflows/docker.yml)时自动构建并更新。
- `vX.Y.Z` / `X.Y.Z`：由宿主标签触发 [Release 工作流](.github/workflows/release.yml)，稳定宿主同时更新 `latest`。`plugin-<ID>-vX.Y.Z` 标签只发布指定插件。

```sh
# 跟随 main 分支最新构建镜像（docker-compose.yml 默认值）
export LXSC_IMAGE=ghcr.io/lengyuesky/music-rust:latest

# 或锁定到某次提交 / 已发布的版本 Tag
# export LXSC_IMAGE=ghcr.io/lengyuesky/music-rust:sha-f2180df
# export LXSC_IMAGE=ghcr.io/lengyuesky/music-rust:v0.1.0

# 希望固定某次发布时，显式选择其真实索引资产。
# 只有该 Release 已经发布且资产存在时才使用以下地址。
# export LXSC_PLUGIN_INDEX=https://github.com/lengyuesky/music-rust/releases/download/v0.1.0/index.json
```

Compose 中可取消 `LXSC_PLUGIN_INDEX` 示例行的注释，或在 `data/config.yaml` 设置 `plugin_index`。宿主默认读取 `https://raw.githubusercontent.com/lengyuesky/music-rust/main/plugins/index.json`。Release 根据真实双架构包计算 SHA-256 和 size，先公开 `index.json` 资产，再把稳定发布的版本直接合入 `main/plugins/index.json`（保留已有版本、拒绝替换已发布的同版本资产），**提交后默认市场即出现这些版本**。若日后为 `main` 开启分支保护，需放行 Actions，否则可手工合并已发布索引。预发布只提供 Release 索引，不进入稳定市场，也不更新镜像 `latest`。

### 本地源码构建与手工插件测试

```sh
# 编译当前架构生产镜像；不在本机安装 Rust 或 Node 工具链。
docker build -t lxsc-rust:local .
export LXSC_IMAGE=lxsc-rust:local
docker compose up -d
```

首次发布前，或测试未发布插件时，可上传本地 `.tar.gz`，按网页预检信息明确确认；也可在**停止宿主后**手工放入解包后的目录：

```text
data/plugins/
  sources/lx/plugin.json
  sources/lx/bin/linux-arm64/lxsc-plugin-lx
  platforms/musicsdk/plugin.json
  platforms/musicsdk/bin/linux-arm64/lxsc-plugin-musicsdk
  services/subsonic/plugin.json
  services/subsonic/bin/linux-arm64/lxsc-plugin-subsonic
```

每个插件目录的名称必须与 `plugin.json` 的 `id` 一致，类型目录必须与 `kind` 一致；amd64 机器换用 `linux-amd64` 入口。包根下直接是 `plugin.json` 与 `bin/`，不能再套一层插件 ID 目录。只解包经过可信来源与 SHA-256 核对的包，入口权限设为 `0755`，并保证 uid 1000 能读取；然后 `docker compose restart lxsc`，宿主首次发现时自动登记并启用。网页安装、升级和启停则热生效，不需要重启宿主。

Compose 还提供只读绑定某个本地插件目录的注释示例。它适合开发测试，但无法经网页升级或卸载这个只读挂载，不能代替正式市场安装。

## 六个官方插件

| 插件 ID | 类型 | 功能 | 客户端挂载 / 配置 |
|---|---|---|---|
| `lx` | 音源 | 在独立 QuickJS 进程运行洛雪音源脚本，支持多个脚本实例 | 不占客户端路径；在“音源”上传或 URL 导入脚本 |
| `chksz` | 音源 | 通过 ChKSz 为网易云、QQ 音乐、酷狗取链；默认与其他音源一起作为主力，适合在“音源”页指定为兜底 | 不占客户端路径；唯一实例的 `apiKey` 为加密 secret 字段 |
| `meting` | 音源 | 通过可配置 Meting API 适配网易云、QQ 音乐、酷狗与酷我，提供多实例播放及可选歌词、封面 | 可创建多个独立配置实例 |
| `musicsdk` | 平台 | 提供网易云 `wy`、QQ 音乐 `tx`、酷我 `kw`、酷狗 `kg`、咪咕 `mg` 的搜索、榜单、歌单等元数据 | 不占客户端路径；并非音频直链音源 |
| `subsonic` | 服务 | Subsonic / OpenSubsonic 客户端适配 | 根路径 `/rest/…`；路径段 `/subsonic/rest/…` |
| `fnmusic` | 服务 | 飞牛音乐客户端适配 | 根路径 `/music/…`、`/trimcon/…`；路径段 `/fnmusic/music/…`、`/fnmusic/trimcon/…` |

服务插件的路径段可在网页改名，“根路径挂载”可整体关闭；**路径段挂载始终存在**。`/web`、`/healthz`、`/api/admin` 是宿主保留前缀，与其他启用插件有整段前缀冲突时拒绝启用，不按子字符串匹配。只有就绪的插件才可正常接入。

插件是与宿主同 uid 的原生程序，**不是进程级安全沙箱**。公网目标检查约束经宿主 / SDK 安全 HTTP 客户端发出的请求，不代表能安全运行任意第三方可执行文件。

## 客户端接入

- **Subsonic / OpenSubsonic**：安装并启用 `subsonic` 后，通常把服务器地址填为 `http(s)://服务器:端口`，客户端自动访问 `/rest/…`。关闭根挂载或希望显式隔离路径时，填 `http(s)://服务器:端口/subsonic`，实际请求是 `/subsonic/rest/…`。使用宿主账户；服务支持的能力以插件实现和客户端兼容行为为准。
- **飞牛音乐**：安装并启用 `fnmusic`，根挂载提供客户端需要的 `/music` 与 `/trimcon`。支持自定义地址前缀的调用方可使用 `/fnmusic`；实际 API 仍为 `/fnmusic/music/…` 和 `/fnmusic/trimcon/…`，不是把 `/music` 改名为 `/fnmusic`。有些客户端只能填写根服务器地址，应保留根挂载。
- **网页播放器**：访问 `/web/`；同源 Cookie 会话，无额外服务插件。搜索、歌词、封面、歌单、导入、订阅与统计统一调用 `/web/api`。

网页“客户端接入”页会列出当前启用服务的实际路径段、根挂载开关及就绪状态。API key 在本人账户页创建，只显示一次；它用于服务插件认证，不能当作网页 Cookie 登录的替代品。

- **AI / 自动化运维（仅管理员）**：使用管理员本人 API key，以 `Authorization: Bearer <API_KEY>` 访问 `/api/admin` 自发现能力，再读取 `/api/admin/diagnostics` 综合诊断；支持插件启停/重启、音源实测与调度重置、运行时设置更新等。账户页提供接口地址与 AI 接入提示词，普通用户密钥无权访问。详见 [管理员 API](docs/admin-api.md)。

## 配置速查

数据目录由 **`LXSC_DATA_DIR` 环境变量**决定：非容器默认 `./data`，生产镜像固定默认 `/data`。相对路径相对于启动工作目录。宿主只自动读取 `<数据目录>/config.yaml`，文件可省略；同名环境变量覆盖文件。**配置文件不能写 `data_dir`，也没有旧版 `--config` 入口。**完整示例见 [config.example.yaml](config.example.yaml)。

| config.yaml 键 | 环境变量 | 宿主默认 | 说明 |
|---|---|---|---|
| — | `LXSC_DATA_DIR` | `./data`（镜像 `/data`） | 只认环境变量；影响配置、数据库、插件、套接字与封面目录 |
| `listen` | `LXSC_LISTEN` | `0.0.0.0:8080`（镜像 `:8080`） | 支持 `:端口`、`主机:端口`、`[IPv6]:端口` |
| `admin_user` | `LXSC_ADMIN_USER` | `admin` | 仅在空用户库创建管理员 |
| `admin_password` | `LXSC_ADMIN_PASSWORD` | 空 | 首启必填，至少 12 字符且不同于用户名；已有用户不覆盖 |
| `proxy` | `LXSC_PROXY` | 空 | 宿主和插件共用的 `http` / `https` / `socks5` / `socks5h` 上游代理，修改需重启 |
| `secret_key` | `LXSC_SECRET_KEY` | 空 | 留空自动生成 `secret.key`；指定时应使用高熵字符串，不能全空白 |
| `trust_proxy` | `LXSC_TRUST_PROXY` | `false` | 环境支持 `true/false/1/0`；启用时必须指定可信网段 |
| `trusted_proxies` | `LXSC_TRUSTED_PROXIES` | `[]` | YAML 为 CIDR 数组；环境为逗号分隔的 IPv4/IPv6 CIDR，不接受 IPv4 映射 IPv6 |
| `log_level` | `LXSC_LOG_LEVEL` | `info` | `error` / `warn` / `info` / `debug` |
| `plugin_index` | `LXSC_PLUGIN_INDEX` | `https://raw.githubusercontent.com/lengyuesky/music-rust/main/plugins/index.json` | HTTP(S) 插件索引，支持固定 Release / 第三方索引 |

容器 `TZ=Asia/Shanghai` 影响运行环境；听歌统计按固定北京时间归日。容器里的 `127.0.0.1` 指容器自身，代理应使用容器实际可达的地址。公网限制关闭远端 DNS 捷径，`socks5h` 不会绕过逐跳目标检查。

`defaultQuality`、`streamMode`、搜索平台、榜单可见性及 `networkAllowPrivate` / `networkMaxConcurrent` / `networkTimeoutMs` / `networkMaxBodyBytes` 都是**网页里的运行时设置**，保存到数据库并实时应用。全局出站代理由启动配置 `proxy` 控制。详见 [运行时设置](docs/web-api/settings.md)。

要加速 GitHub 上的插件索引和安装包，在「系统设置 → 插件镜像代理」开启镜像加速，填写可信的 HTTP(S) 地址前缀，例如 `https://mirror.example/gh/`，点击「保存本组」。首次引导、插件市场、手动 URL 安装和管理概览的一键更新共用此设置。镜像默认关闭，旧版浏览器中启用过的用户需要在系统设置中开启一次。

### 数据与备份

```text
/data/
  config.yaml          可选启动配置
  secret.key           自动生成的口令加密密钥，权限 0600
  lxsc.db              用户、插件状态、音源、曲库、歌单与统计主库
  cache.db             直链缓存，可在停止后删除重建
  plugins/             sources、platforms、services；含安装暂存与失败恢复目录
  run/                 host.sock、插件套接字；启动清理
  covers/              封面缓存
  backups/             本机数据备份，目录 0700、文件 0600；副本未加密
  restore/             网页恢复的上传、预检、待应用与回滚暂存，目录 0700
```

管理员可在网页创建**在线数据备份**、下载、删除和恢复，无需为创建备份停止宿主。默认每天 **北京时间 UTC+8 04:00** 自动备份，保留最近 **7** 份；支持关闭、调整时间和保留 1–60 份。错过最近应执行时刻时，宿主启动 5 分钟后补做一次。手动备份不会自动删除，每次恢复前另建快照并保留最近 3 份。

备份只包含 SQLite 主库的一致性快照与文件模式的 `secret.key`，**不含插件包、config.yaml、直链缓存、封面缓存或 run/**。下载时可选择至少 8 字符的口令，以 Argon2id + AES-256-GCM 流式加密导出；留空导出未加密包。**服务器 backups/ 中的原副本始终未加密**，目录权限不替代异地备份或磁盘保护。主库和密钥须成套保存；使用外部 `LXSC_SECRET_KEY` 时备份不包含它，须另行安全保管，恢复要求相同密钥。

恢复只在网页操作：选择本机备份或上传 → 预检并确认摘要/插件警告 → 生成恢复前快照 → 宿主进程内重启应用，失败回滚原数据。用户、口令与 API key 等回到备份时状态，网页会话全部失效，须用备份时的账号重新登录。**插件包需另行重装或保留**：缺目录的登记项显示“清单缺失”；本机多出的合法插件会重新发现并默认启用，版本不同则使用本机包并保留备份中的启停和设置。完整限制、密钥匹配、保留规则及接口见 [数据备份与网页恢复](docs/web-api/backups.md)。

不要直接修改运行中的数据库、删除 `secret.key`，或为了绕过迁移删除有价值的数据。Linux Unix 套接字绝对路径最多 107 字节，非容器部署请用短数据路径；同一数据目录只能运行一个宿主。

## 开发与构建

详细内部约定见 [宿主开发指南](docs/host-dev-guide.md)、[宿主设计](docs/host-design.md)。插件的唯一契约是 [插件协议](docs/plugin-protocol.md)；网页接口的十一个领域从 [Web API 索引](docs/web-api/README.md)进入。

所有 Cargo、Node 与 npm 操作都通过 `scripts/dx` 在 Docker 内执行，不向本机安装 Rust，也不在源码树生成 `node_modules`。脚本使用钉死 digest 的 `rust:1.100.0-alpine3.24`，依赖与产物保留在 Docker 缓存卷。并行工作树请使用各自构建槽位；以下示例统一使用 `p1`：

```sh
LXSC_DX_SLOT=p1 scripts/dx cargo fmt --all --check
LXSC_DX_SLOT=p1 scripts/dx cargo clippy --workspace --all-targets -- -D warnings
LXSC_DX_SLOT=p1 scripts/dx cargo test --workspace

LXSC_DX_SLOT=p1 plugins/sources/lx/js-bridge/rebuild --check
LXSC_DX_SLOT=p1 plugins/platforms/musicsdk/js-bridge/rebuild --check
LXSC_DX_SLOT=p1 web/rebuild --check
```

`web/rebuild --check` 包括严格 `vue-tsc --noEmit`、前端单元测试、Vite 构建、许可生成与已提交嵌入资源逐字节比较。修改前端后运行 `LXSC_DX_SLOT=p1 web/rebuild` 更新产物；仅类型或单测可分别加 `--typecheck`、`--test`。Cargo / 生产 Docker 构建不会运行 npm。

### 插件打包与索引

原有 3/4 参数调用保持兼容，可打当前 Linux 容器架构的本地测试包：

```sh
mkdir -p tmp
LXSC_DX_SLOT=p1 scripts/dx cargo build --release -p lxsc-plugin-lx
LXSC_DX_SLOT=p1 scripts/dx scripts/package-plugin plugins/sources/lx \
  /cache/target/release/lxsc-plugin-lx tmp/lx-0.1.0.tar.gz
# 第四参数可显式写 linux-amd64 或 linux-arm64；单架构包只保留已提供的 entry。
```

官方发布先在两种原生 Linux runner 上分别编译并汇总到 `.ci/bin/amd64`、`.ci/bin/arm64`，然后一个版本打一个双架构包：

```sh
mkdir -p .ci/release
LXSC_DX_SLOT=p1 scripts/dx scripts/package-plugin plugins/sources/lx .ci/release/lx-0.1.0.tar.gz \
  --bin linux-amd64=.ci/bin/amd64/lxsc-plugin-lx \
  --bin linux-arm64=.ci/bin/arm64/lxsc-plugin-lx

# 下载前缀必须对应真实 Release；初始仓库索引不填未发布条目。
LXSC_DX_SLOT=p1 scripts/dx node scripts/generate-plugin-index.mjs \
  --packages .ci/release --base-url "$RELEASE_DOWNLOAD_PREFIX" \
  --output .ci/release/index.json plugins/sources/lx
LXSC_DX_SLOT=p1 scripts/dx node scripts/generate-plugin-index.mjs --check
LXSC_DX_SLOT=p1 scripts/dx node --test scripts/*.test.mjs
```

打包校验协议、清单、目标入口、普通文件与大小限制，使用固定元数据的 ustar/gzip，保留 `NOTICE`、`LICENSE`、`licenses/`、`resources/` 和已有 vendor 修改说明，不把源码或 `node_modules` 塞进包。索引工具从包内清单和实际压缩字节生成一个 `url` / `sha256` / `size`，官方索引模式拒绝单架构包。

### CI / 容器构建 / Release

- [CI](.github/workflows/ci.yml)：PR、`main` / `rust-rewrite` push，或无输入的手动 `workflow_dispatch`；格式、严格 Clippy、全工作区测试（含 FFmpeg）、两份 JS 桥和 SPA 产物一致性、全部清单与索引校验、打包工具与真实宿主解析回归。
- [容器镜像构建](.github/workflows/docker.yml)：[主分支推送检查](.github/workflows/docker-push.yml)确认镜像输入变化（纯文档、索引、插件源码及仅插件包版本变化跳过）或手动 `workflow_dispatch`（支持附加自定义标签及控制是否更新 `latest`）；在 `ubuntu-latest`（`linux/amd64`）与 `ubuntu-24.04-arm`（`linux/arm64`）原生 runner 上使用 `Dockerfile` 并行编译并启用 BuildKit GHA 缓存，不依赖 QEMU。构建与 CI 并行，构建只按 digest 推送；两架构 digest 均通过 `scripts/check-image-audio.sh` 完成 MP3 / FLAC 真实解码与许可复验，并且同一完整提交 SHA、分支为 `main` 的最新 push 或手动 `workflow_dispatch` CI 尝试成功后，才合并发布双架构清单的 `latest`、`main`、`sha-<短哈希>` 及可选自定义标签，不重复运行 CI。机器人索引提交等没有自动 CI 的情况，先在 `main` 手动运行上述检查工作流，通过后再重跑门禁；API 查询或解析故障仅警告重试，不放行，也不计入确认缺少运行的发现时限。其他分支手动构建跳过该门禁。
- [Release](.github/workflows/release.yml) 在两个原生 Linux runner 上分别构建 amd64 与 arm64 静态 musl 产物。发布前必须通过同一提交的完整 CI。宿主发布还会校验镜像解码，合并双架构标签。标签最长 128 字符，版本使用不带 `+` 构建元信息的 SemVer。

#### 选择发布范围

宿主版本由根 `Cargo.toml` 的 `workspace.package.version` 控制。每个插件在自己的 `Cargo.toml` 和 `plugin.json` 声明相同版本，并同步提交 `Cargo.lock`。可在含发布标签的完整检出中预览本次改动与选包结果。

```sh
LXSC_DX_SLOT=p1 scripts/dx node scripts/release.mjs plan plugins-preview auto
LXSC_DX_SLOT=p1 scripts/dx node scripts/release.mjs plan plugin-musicsdk-v0.1.2
```

| 发布范围 | 触发方式 |
| --- | --- |
| 单插件 | 推送 `plugin-<ID>-v<插件版本>`，例如 `plugin-musicsdk-v0.1.2`。 |
| 批量插件 | 推送 `plugins-<批次名>` 后手动运行 Release，填写该标签和 `plugins`，例如 `lx,meting`。 |
| 宿主 | 推送 `v<宿主版本>`，默认按 `auto` 同时发布符合条件的插件。仅发布宿主时在附注标签正文单独写一行 `plugins=none`。 |
| 全量 | 在宿主附注标签正文写 `plugins=all`，或在批量发布时填写 `all`。所有插件都需具备可发布的新版本。 |

`auto` 将插件与市场中各自的上次稳定标签比较，检查源码、资源、共享生产依赖及构建输入。只有首次发布或包含实际改动且提升版本的插件才入选。手动运行也可对已有标签指定 `auto`、`all`、`none`（仅宿主）或逗号分隔的插件 ID。显式选择的任一版本不合格时整批中止。预发布插件使用单插件预发布标签，或与预发布宿主一起发布。

每个插件包同时包含两种架构。插件独立发布只提供本批插件的 `index.json`，宿主发布提供完整市场快照，复用历史包地址。稳定发布后自动合并本批新增版本到 `main/plugins/index.json`。相同版本的已公开资产受保护，重试时可续传草稿。

复验最小运行镜像：`LXSC_DX_SLOT=p1 scripts/check-image-audio.sh <镜像>`。它只生成本地合成音频、使用自动删除的临时容器，不删除调用方镜像。开发时不要执行 Docker prune 或 `scripts/dx --clean`，不要删除其它工作树正在使用的共享镜像 / 卷；只精准回收自己创建的临时资源。

## 许可证与第三方致谢

自有宿主、SDK 和适配代码使用 [Apache License 2.0](LICENSE)。感谢 Rust / Tokio / Axum / SQLite、Vue / Naive UI、QuickJS、FFmpeg，以及洛雪 musicSdk 和其上游项目。

第三方代码保留其各自许可和补充协议，**不能把整个发行物简单视为“全部 Apache、任意商用”**。尤其 musicSdk 上游包含非商业使用、音乐版权和免责声明等附加约定；部署和分发前请阅读：

- [洛雪音源插件 NOTICE](plugins/sources/lx/NOTICE) 与 `plugins/sources/lx/licenses/`。
- [musicSdk 插件 NOTICE](plugins/platforms/musicsdk/NOTICE)、`licenses/upstream/` 与 [vendor 修改说明](plugins/platforms/musicsdk/js-bridge/vendor/PATCHES.md)。
- [网页 NOTICE](web/NOTICE)，及随宿主嵌入、可从 `/web/NOTICE.txt` 读取的完整依赖许可。
- 镜像 `/usr/share/licenses/lxsc/`：项目许可、网页声明、Alpine 包记录，以及 `ffmpeg/` 中的 LGPL-2.1-or-later 全文、上游 LICENSE、源码 URL / SHA-256、实际 configure 参数和构建脚本。最小 FFmpeg 不启用 GPL / nonfree。

项目不提供音乐、歌词、封面或平台接口的版权授权，也不保证第三方接口、地区访问或客户端兼容性永久不变。请仅用于合法、获授权的用途。
