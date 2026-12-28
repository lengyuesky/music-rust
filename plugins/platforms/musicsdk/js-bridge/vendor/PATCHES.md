# musicSdk 来源、许可与修改记录

本文件区分 **Go 参考版既有审计** 与 **Rust 插件新增修改**。不能把 Go 的历史摘要或来源匹配结果冒充为本插件当前文件的审计结果。这里只导入 `bundle-inputs.json` 中实际使用的五平台源码；评论、热搜、联想、用户歌单和未使用的歌手模块没有进入本插件。

## Go 参考版既有来源证据

原始代码来自 [XCQ0607/lxserver](https://github.com/XCQ0607/lxserver) 的 `src/modules/utils`，其音乐 SDK 再上游为 [lyswhut/lx-music-desktop](https://github.com/lyswhut/lx-music-desktop)。`common/lyricUtils/` 另取自 lxserver 的歌词工具目录。

Go 参考版于 2026-09-06 记录了以下核对版本；本次迁移继承该证据，没有重新联网核验上游：

- lxserver 参考版本：[`64f4bf24143d26c2a03b86bb0abd16919189b7a8`](https://github.com/XCQ0607/lxserver/tree/64f4bf24143d26c2a03b86bb0abd16919189b7a8)。Go 当时的 87 个 JS/TS 文件中，65 个与该版本对应文件一致，22 个存在实现差异；这是 Go 当时的完整集合，不是当前插件文件数量。
- lxserver 另一个核对版本：[`5c220b978ac1864d0a367930e579f009dfe7f933`](https://github.com/XCQ0607/lxserver/tree/5c220b978ac1864d0a367930e579f009dfe7f933)。Go 当时 57 个文件一致、30 个有差异；不能把上游后续变动全部归为本项目修改。
- lx-music-desktop 协议核对版本：[`9c364b482e5621a1d38b50e8610d2fb974457e6e`](https://github.com/lyswhut/lx-music-desktop/tree/9c364b482e5621a1d38b50e8610d2fb974457e6e)。只证明 Go 当时核对了适用协议，不证明 lxserver 最初使用的桌面版提交。

最初导入的上游提交 **未知**。Go 首次受跟踪提交 `4658e093493a58a19edb4ca972101cddfc0dc552` 只能证明文件当时已存在。历史逐文件路径、SHA-256、匹配结果和补记规则原样归档于 [`licenses/go-vendor-provenance.json`](../../licenses/go-vendor-provenance.json)，其中也保留没有导入本插件的其他平台记录。Go 的 `localSha256` 按原规则排除补记标记，不是本插件当前完整文件摘要。

`common/lyricUtils/kg.js`、`common/lyricUtils/util.ts` 在参考版本对应 `src/common/utils/lyricUtils/`，另一个核对版本对应 `src/utils/lyricUtils/`，Go 审计记录两者内容相同。

## 继承的 Go 实现差异

以下差异在迁移前已经存在；原有来源、版权和许可注释继续保留。

| 文件或模块 | Go 既有差异 |
|---|---|
| `request.js` | 保留 needle 语义；代理及实际 HTTP 交给 Go 宿主，不再由 JS 选择代理。 |
| `musicSdk/api-source.js` | 音频直链能力是存根，实际音源由宿主另行提供。 |
| `index.js` | 添加宿主 MD5 桥；2026-10-03 又使实体解码接受数字 ID。 |
| `musicSdk/kw/lyric.js` | `RegExp.$1` 改为 `exec` 捕获结果，兼容 goja。 |
| `musicSdk/mg/musicInfo.js` | 修正正则捕获、Promise 汇总，并补充歌手 ID。 |
| `musicSdk/mg/lyric.js` | 空 resourceinfo 回落到曲目已有歌词地址。 |
| `musicSdk/kg/index.js`、`kw/index.js`、`mg/index.js` | 暴露已接入的歌手或专辑目录模块。 |
| `musicSdk/kg/singer.js` | 图片尺寸替换读取封面字段，不再对对象调用 `replaceAll`。 |
| `musicSdk/wy/extendDetail.js` | 没有发行时间时跳过日期格式化。 |
| 五平台部分搜索、榜单、单曲、歌手模块 | 在返回曲目中保留第一位歌手的平台 ID。 |
| `musicSdk/tx/leaderboard.js` | 2026-10-03 开始传递真实 offset 和总数，300 是每页大小而不是整榜上限。 |
| `musicSdk/mg/leaderboard.js` | 2026-10-03 改用 `needAll=1` 读取完整榜单。 |
| 五平台 `index.js` | 2026-10-09 不再装载未接入的评论、热搜、联想模块；QQ 也不装载用户歌单。 |

Go 已经没有引入 `api-test.js`、`temp/`、`kw/api-temp.js` 等未使用内容。本插件进一步不复制未进入 bundle 的源码；历史注释中的已停用实现只是原样保留的来源记录，并不参与执行。

## Rust 插件修改（2026-12-02）

2026-12-02 修改的 28 个 vendor 文件均添加了显著修改标记。修改限于插件副本，Go 参考版与 `lxsc-jsrt` 没有改变。

| 文件或模块 | 新增修改 |
|---|---|
| `request.js` | 实际网络经 `__host.fetch` → `PluginHttp`；在平台解析前保留 HTTP 404、429、其他 HTTP 错误；识别原生 error_code/retcode 等字段及 QQ 网关子模块的业务 429/404，不递归扫描曲目 data；解析 Retry-After，保留超时错误码。 |
| 五平台 `musicSearch.js` | 失败直接抛错，不递归重试；酷我还校验列表和总数，避免把解析异常伪装成空搜索成功。 |
| 五平台 `leaderboard.js` | 禁止失败重试；QQ 榜期仅属于本次调用，不保留跨请求缓存。 |
| 五平台 `songList.js` | 禁止失败重试；移除酷狗歌单、分类和咪咕详情/分享地址缓存；网易云全量 privileges 分支真正按 1000 首切页；酷我 digest-5 URL 移除多余右括号，波点歌单资料错误不再吞没；咪咕不再伪造总数 99999。酷狗与咪咕只保留有界的不同地址跳转，以操作内 visited 集合拒绝跨地址循环；酷狗链式歌单失败也不自动改走另一个接口。酷狗整包分支显式使用 limit=0，分享链真分页保留请求页码和原生总数，不能把 10000 首的第一页误判为整包。 |
| `kg/util.js`、`mg/utils/index.js`、`tx/singer.js` | HTTP 和业务失败不再自动重试或丢失原始错误；QQ 歌手介绍请求也不吞掉限流和网络错误。 |
| `wy/extendSearch.js`、`kw/album.js` | 原生目录请求失败不重试。 |
| `wy/lyric.js`、`tx/lyric.js`、`kg/lyric.js` | 空歌词或无候选歌词明确 not_found；酷狗时长接受数字及字符串，不重试歌词下载。 |
| `wy/musicInfo.js` | 空单曲明确 not_found，错误响应不伪造对象。 |
| `mg/lyric.js` | 已有歌词地址直接使用；需要补查时保留网络/限流错误；无地址明确 not_found，不重试下载。 |
| `mg/pic.js` | 等待实际 HTTP 并返回 URL，不再返回内部含 Promise 的请求对象，也不重试。 |
| `kg/pic.js` | 缺 extra 时只有 hash 的最小对象不再访问缺失的 audioId；未知 audio ID 留为 0，由 hash 提供身份。 |
| `../sdk-entry.js` | 最小启动层、只访问自有属性、缺方法为 unsupported；每次调用使用 `Object.create(parent)`，酷我单曲也隔离 this，避免并发请求互相取消。 |
| `../prelude/sdk.js` 与 `../shims/` | Buffer、受限 require、最小浏览器全局及 Node 子集；不提供文件系统和任意模块加载。crypto 接受 ArrayBuffer/视图，并把 Node 接受的长行 PEM 规范成 Rust 解码器接受的 64 列。HTTP、计时器、URL、密码学、压缩、编码均复用已有运行时桥。 |

保留的历史 `retryNum`/`tryNum` 形参不是自动重试入口。SDK 方法不会失败后重复请求；缓存和重试由宿主承担。分享地址的有界跳转、歌词候选后下载、先读 ID 再取详情等是同一次操作的不同阶段，不是重试。

Rust 侧只声明原生能力：歌手/专辑搜索仅 wy、tx；歌手详情/专辑仅 wy、tx、kg。Go 对 kw、kg、mg 搜索的曲目聚合，以及 kw、mg 的歌手目录回落，留给宿主。默认歌单排序使用平台首个原生排序；专辑完整分页读取、原始 musicInfo 保存为 extra、合法 key 过滤、hires 归一化、协议分页和错误映射均在 Rust 适配层完成。

## 平台歌单修复（2026-12-05）

| 文件或模块 | 新增修改 |
|---|---|
| `musicSdk/wy/songList.js` | 歌单详情从失效的 linux forward 切换到 `/weapi/v3/playlist/detail`，保留 Cookie 并补充 Origin/Referer；校验响应和歌单对象，401/404 明确 not_found；按 trackIds 总数分页，曲目或权限不齐时只补查当前页，空歌单与越界页不补查；防御缺失权限和作者，并补充歌手 ID。 |
| `musicSdk/wy/musicDetail.js` | 空或非法 ID 列表直接返回空结果；曲目与权限缺失或长度不齐时不再访问空对象，仍跳过没有匹配权限的曲目。 |
| `musicSdk/tx/songList.js` | QQ 私密或已删除歌单的无 cdlist 响应明确 not_found；防御缺失 songlist 及残缺曲目的专辑、文件、歌手字段。 |
| `musicSdk/kw/songList.js` | digest-8/5 防御缺失 musiclist 和 N_MINFO；digest-5 未映射到真实歌单时明确 not_found。 |
| `musicSdk/kg/songList.js` | 接受直接传入的 collection/gcid ID，gcid 先解码再读取全局歌单，解码结果缺失或为空时明确 not_found；special 页 302/404 明确 not_found，非文本响应不调用 match；曲目缺失 audio_info 时跳过，缺失 album_info 时保留其余字段。 |
| `musicSdk/mg/songList.js` | 曲目及资料接口的 200002、成功资料响应缺失 data 明确 not_found；其他无效曲目或资料响应仍为平台错误，不把服务端错误误报为歌单不存在；防御缺失 songList、封面和播放次数。 |

## 网易云单曲搜索修复（2026-12-26）

`musicSdk/wy/musicSearch.js` 与歌手、专辑搜索共用 `/api/cloudsearch/pc`，单曲使用 `type=1`，按请求页长计算偏移。读取 `result.songs` 和 `songCount`，允许零命中时省略列表。缺少歌手和专辑时保留曲目，缺少总数时保留原始页长供 Rust 判断下一页。每页仅请求一次，业务失败和异常响应继续向宿主报错。

## 搜索分页与酷狗音质（2026-12-27）

酷狗、QQ 和咪咕的 `musicSearch.js` 返回去重或过滤前的页长 `rawCount`，Rust 在总数缺失时用它判断是否继续翻页。QQ 允许省略 `meta`。

酷狗的 `musicSearch.js`、`musicInfo.js`、`leaderboard.js` 和 `songList.js` 通过新增的 `kg/quality.js` 同步生成 `types` 和 `_types`。仅正整数大小的文件对应可用档位，兼容数字和数字字符串。

## 可复现产物与摘要

`../rebuild` 通过 Docker 安装锁定版本依赖到容器卷 `/cache/node/lxsc-musicsdk-bundle`，源码树不生成 node_modules。它生成 `assets/sdk.bundle.js`、输入清单、npm 完整许可证与 [`licenses/vendor-provenance.json`](../../licenses/vendor-provenance.json)。`--check` 逐字节比较这些提交产物，不覆盖源码树产物。

当前来源清单的 `currentSha256` 包括本插件文件全部内容及新增标记；`goArchiveSha256` 是历史证据字段。生成器不会重新宣称这些修改后的文件与上游一致，也不会把协议核对版本当作最初导入版本。

## 许可边界

完整上游 LICENSE 与 README 的适用协议节位于 [`licenses/upstream/`](../../licenses/upstream/)。lxserver 原有 File Browser Contributors 声明未删除。lxserver 与 lx-music-desktop README 均包含明确的补充协议及其优先表述，**不能只按 Apache 标签认定可商用**。

网易云 crypto/歌单代码的 NeteaseCloudMusicApi 来源注释保留，MIT 全文沿用 Go 归档的 npm 4.32.0 副本；这不证明最初导入版本。wp_MusicApi 许可是 Go 原评论模块引用的历史归档，当前插件不包含该评论模块。

`kg/vendors/infSign.min.js` 继续按 lxserver 已核对文件保留；未找到该上游另附的独立来源/许可，不声称更深层权属审计已完成。npm 依赖的完整许可证、插件自身 Apache-2.0、直接新增的 chrono 许可与各项证据边界见插件 [`NOTICE`](../../NOTICE)。
