# 网页音源管理 API

所有接口位于 `/web/api`，要求有效网页会话及管理员权限；未登录返回 401，普通用户返回 403。写接口沿用统一同源 CSRF 校验，错误体为 `{"error":{"code":"…","message":"…"}}`。不会回显实例句柄、主体、secret 明文或密文。

## 路由

| 方法 | 路径 | 响应 |
|---|---|---|
| GET | `/sources` | `{"items":[音源插件]}`，包括清单能力及实例列表 |
| GET | `/sources/dispatch?platform=wy&quality=flac` | [调度预览](#调度预览)：此刻播放该平台歌曲时各音源的先后 |
| POST | `/sources/instances` | 新建实例，返回实例对象，HTTP 200 |
| GET | `/sources/instances/{id}` | 实例对象，附加 `schedule` 数组 |
| PATCH | `/sources/instances/{id}` | 更新实例，返回实例对象 |
| DELETE | `/sources/instances/{id}` | 删除实例、调度及运行句柄，返回 `{}` |
| GET | `/sources/instances/{id}/statistics?hours=1` | 调用统计，`hours` 只允许 1 或 24 |
| POST | `/sources/instances/{id}/test` | 指定实例的真实取链及 FFmpeg 验证结果 |
| POST | `/sources/instances/{id}/check-update` | 立即检查来源 URL，返回更新后的实例对象 |
| POST | `/sources/instances/{id}/reset-schedule` | 清除评分、冷却、限流与静默暂停，返回 `{}` |

`{id}` 为宿主生成的不透明实例 ID，最长 64 字节，只含字母、数字、`-`、`_`。`check-update`、`reset-schedule` 不要求正文。

## 创建与编辑

创建示例：

```json
{
  "pluginId": "lx",
  "name": "测试音源",
  "enabled": true,
  "payloadB64": "主体内容的标准 Base64",
  "fields": {},
  "autoUpdate": false,
  "role": "normal"
}
```

- `pluginId` 必填，`name` 可省略或提交空/纯空白字符串。名称去除首尾空白及控制字符，最多 200 字符；清洗后非空的名称优先作为管理员自定义别名。
- 创建时名称留空，装载成功后使用已脱敏的 `meta.name`（如洛雪脚本的 `@name`）；元数据名称为空或尚未装载（`unconfigured`、`waiting_plugin` 等）时，回落到插件清单名称。
- `enabled` 默认 true，`fields` 默认空对象，`autoUpdate` 默认 false。
- `role` 可选 `normal`（主力）或 `fallback`（兜底），省略或 null 为主力。兜底只由管理员指定，插件清单的 `source.role` 不影响调度。非法角色返回 400 `bad_request`。
- `dispatch` 可选，分别设置两个分区：`tx` 用于 QQ 音乐，`default` 用于其他平台。每个分区可带 `enabled`（是否参与该分区调度，默认 true）和 `role`，例如 `{"tx":{"enabled":false},"default":{"role":"fallback"}}`。`default.role` 优先于顶层 `role`；创建时 `tx.role` 省略则与 `default` 相同。
- 旧版的 `tier`（调度层级）已取消，顶层或分区内提交时忽略，不报错。
- `payloadB64` 与创建时的 `url` 互斥；主体按插件清单的 `payload.maxBytes` 检查，不能为空。创建及编辑 JSON 上限为 64 MiB，这不是解码后主体上限。
- `url` 必须是完整 HTTP(S) 地址，最长 4096 字节，不允许用户名、密码或片段；插件须声明 `payload.urlImport=true`。下载同样遵守安全出站和清单主体上限。
- `autoUpdate=true` 要求有来源 URL。首次 URL 导入会保存本日检查状态，避免立即重复自动检查。
- 字段只允许清单中声明的键，并检查类型、选项和数值范围；secret 字段加密后写库，装载时解密。

PATCH 使用同样的可编辑字段，但没有 `pluginId`：

```json
{
  "name": "新名称",
  "fields": {"apiKey": "新的密钥"}
}
```

省略字段保持原值；`name` 有以下规则：

- 省略或 null 时保持现有名称；但主体或字段变更、检查更新等重新装载得到新 `meta.name` 后，若更新前的名称等于原元数据名称或插件清单名称，则自动跟随新元数据名称。管理员自定义别名不会被覆盖；未重装或没有新的有效元数据名称时不改名。
- 提交清洗后非空的 `name` 时，使用该自定义别名，本次重新装载也不会覆盖它。
- 提交 `name:""` 或纯空白名称时恢复自动识别：重新装载后使用新 `meta.name`，未重装时使用当前 `meta.name`，为空则回落到插件清单名称。元数据必须先脱敏再用于命名，最终名称同样清洗并限制为 200 字符。

`role`、`dispatch` 及分区内各键省略或 null 时保持原值；顶层 `role` 只改 `default` 分区，修改 QQ 音乐分区须提交 `dispatch.tx`。只提交 `role` 和/或 `dispatch` 的编辑只更新调度设置：不重新装载或验证主体，不改变 `fingerprint`，不清除评分、冷却与暂停，`unconfigured`、`waiting_plugin`、`load_failed` 等状态保持不变；它同样推进 `updatedAt`，因此与其他编辑一样会取消进行中的来源检查。与其他字段一起提交时，随整次编辑一同生效或失败。调度设置变化会作废播放侧的直链、换源结论和失败缓存，下次播放立即按新顺序选源。

`fields` 按键合并，省略 secret 保留已有密文，值为 null 时删除该覆盖值。网页返回的 `{"isSet":true}` 不是可写入的密钥，不应原样提交。`url:""` 清除来源 URL，省略或 null 不改 URL；清除 URL 时应同时提交 `autoUpdate:false`。

内容或字段变更先用全新句柄装载验证，成功后保存并切换，再卸载旧句柄；失败保留旧内容、旧能力及旧句柄。停用实例的内容变更也会验证，但验证句柄不会成为可用播放候选。`instances=single` 由宿主自动创建唯一实例，缺少必填字段或主体时保留 `unconfigured` 草稿，不阻塞插件启动；不能另建第二个实例。

## 实例响应

```json
{
  "id": "src-不透明标识",
  "pluginId": "chksz",
  "name": "ChKSz API",
  "enabled": true,
  "payloadBytes": null,
  "fields": {"apiKey": {"isSet": true}},
  "fingerprint": "内容配置指纹",
  "meta": {"name": "ChKSz API"},
  "capabilities": [
    {"platform":"wy","actions":["musicUrl"],"qualities":["128k","320k","flac","flac24bit","master"]}
  ],
  "state": "ready",
  "error": null,
  "url": null,
  "autoUpdate": false,
  "lastCheckedAt": null,
  "updateResult": null,
  "updateError": null,
  "retryAt": null,
  "nextCheckAt": null,
  "role": "fallback",
  "dispatch": {
    "default": {"enabled": true, "role": "fallback"},
    "tx": {"enabled": true, "role": "fallback"}
  },
  "createdAt": 1700000000000,
  "updatedAt": 1700000000000
}
```

所有时间为 Unix 毫秒；`payloadBytes` 只报告长度。`dispatch` 是两个分区的调度设置，顶层 `role` 等于 `dispatch.default.role`；角色由管理员指定，与插件对象的 `source.role`（清单声明）无关。状态包括 `unconfigured`、`waiting_plugin`、`ready`、`disabled`、`load_failed`；插件崩溃或停用时撤销运行句柄，重新 Ready 后装载全部已启用实例。

`updateResult` 可为 `checking`、`unchanged`、`updated`、`failed`、`cancelled` 或 null。检查开始前持久预占尝试，异常退出仍保留预算；下载期间管理员编辑导致 CAS 冲突时，不覆盖新配置。检查失败返回已持久化的 `failed` 实例对象及固定安全说明，不把上游正文作为错误信息。

自动检查按北京时间每日 03:00 计划，失败后 5 分钟、30 分钟再试，同日最多 3 次；手动检查重新开始当前批次尝试。并发检查最多 2 个，同实例不得同时检查。下载上限 60 秒，检查预算 90 秒；为装载、卸载及原子提交保留余量，已开始的提交不会被客户端断开截成半次切换。数据库阻塞和最终清理可能使收尾略超预算。

## 调度与统计

### 主力与兜底

实例只分 normal（主力）与 fallback（兜底）两种角色，没有更细的层级。角色由管理员按分区指定，新实例默认是主力。一次取流的整体顺序为：

1. 本平台主力自适应竞速。按健康等级（健康、降级、半开）排序，quality 模式再优先请求档次，然后按动态评分、创建顺序排序。健康源首批不搭配降级或半开源。
2. 本平台主力没有结果时，在其他平台检索同一首歌，由主力以同样方式竞速。正式播放并发至少为 2 时，首次取链停滞即可并行检索。连续三次确定失败，或两分钟内两次超时后，可从首批开始并行检索。本平台成功时清除提前检索标记。
3. 主力与换源都没有结果时，兜底按创建顺序逐个实例走完整音质链，不竞速、不评分、不暂停。换源搜到的同名曲目也交给兜底尝试。

只要存在可参与调度的兜底，第 3 步就一定执行：主力“没有这首歌”、超时、断网、限流或隔离暂停、换源搜索失败、插件返回 unavailable/busy，都会转入兜底。唯一例外是本机无法验证音频（缺少解码器，或解码排队已满），此时换哪个音源都一样，直接返回错误，不消耗兜底额度。

存在兜底时，主力与换源合计最多使用 15 秒，到时中止并转入兜底，诊断记录 `normal_timeout` 事件；没有兜底时不设此上限，可用完整个 30 秒准备预算。主力只是暂时失败（超时、限流、繁忙等）时，临时胜出的候选只允许短时复用已验证的直链，最长 5 秒。主力确定没有这首歌或已被隔离时，最终选用的换源或兜底结果可保存 30 分钟。详见[取流缓存](stream.md#准备缓存与错误)。主力被暂停时仍记录 `source_paused`，指定实例测试的暂停诊断不变。

兜底改为主力后参与竞速和评分；主力改为兜底后不再产生调度样本，原有评分保留，按 12 小时半衰期衰减、7 天有效期淘汰，再次改为主力时继续使用。

从带层级的旧版本升级时，管理员明确指定过的角色保留；跟随插件清单的实例一律成为主力，需要兜底的请重新指定。旧版把“与清单相同的角色”也存成跟随清单，因此当时手动选为兜底的 `chksz` 实例同样会变成主力。

### 自适应竞速

管理员设置的 `sourceConcurrency` 始终是一次播放同时取链和验证的硬上限。本平台与换平台共用名额，失败立即补位。以下策略自动生效，不需要设置权重。

- 默认首批两个。首选近期至少八次全档成功、P90 和指数移动平均都不超过 150 毫秒且空闲时，先发一个。前两名都不稳定时可同时发三个。当前有主力处于限流退避时每批只发一个。
- 同平台、同请求音质记录最近半小时最多 32 次首批率先成功的耗时。至少四次后用 P90 加 10 毫秒安排追加请求，限制在 100–500 毫秒，样本不足时默认 250 毫秒。首选稳定时最多等 150 毫秒，首批有明显慢源时也可提前追加。混合平台竞速不计入单平台历史。
- 每 20 次符合条件的多源竞速，第二路尝试最久未请求的空闲健康源。保留首选，限流时跳过探索。预览、单路预取和指定实例测试不消耗探索次数。
- 正式播放在尚无可播结果且有一路取链达到下述慢源阈值时，提前检索一次其他平台。只加入一路健康、歌手有交集、保留版本标记的标题一致、时长已知且差值不超过 3 秒的主力。quality 模式还要求支持请求音质，上游自动降档后按实际音质等待在途高档。剩余候选留给原平台失败后的常规换源。调度预览只推演指定平台的候选。
- 并发已满且至少两路在途时，如果还有其他健康源，可撤销卡在取链阶段的健康请求。取近期 P90 和指数移动平均中的较大值，乘二后限制在 500–1800 毫秒，且至少等两个追加间隔。每次只替换一路，首次替换后保留最早仍在途的一路，后续替换至少间隔一个追加周期。排队、媒体验证、半开探测和已进入音质等待的请求不替换。其他候选耗尽后，被替换的请求还有一次重试机会。

### 调度预览

`GET /sources/dispatch?platform=wy&quality=flac` 推演此刻播放该平台歌曲时各音源的先后。候选、暂停判断、首波数量与对冲延迟都与正式取链共用同一实现，只读，不发起取链。`platform` 必填；`quality` 省略时使用宿主默认音质。参数非法返回 400 `bad_request`；平台合法但没有可用音源时，三个列表均为空。

```json
{
  "platform": "wy",
  "quality": "flac",
  "selection": "quality",
  "concurrency": 3,
  "hedgeMs": 250,
  "normal": [
    {
      "instanceId": "src-不透明标识",
      "name": "测试音源",
      "startMs": 0,
      "state": "healthy",
      "until": null,
      "successRate": 0.95,
      "typicalMs": 420,
      "samples": 20
    }
  ],
  "paused": [],
  "fallback": []
}
```

- `normal` 按预计启动顺序排列。`startMs` 假定前面的请求一直在取链，含慢源替换的预计时刻。null 表示需要等空位。前面的请求提前失败可立即补位，进入媒体验证则不再按取链阈值替换。预览不会推进探索轮次。
- `paused` 是正在限流或隔离、本次会跳过的主力；`fallback` 按尝试顺序排列。两者的 `startMs` 均为 null。
- `state` 为 `healthy`、`degraded`、`halfOpen`、`backoff`（限流）或 `quarantined`（隔离），后两种只出现在 `paused`。兜底不评分，固定为 `healthy`。
- `until` 是暂停截止的 Unix 毫秒，没有或已过期为 null。`successRate`（0–1）、`typicalMs`（历史 p50）和 `samples` 取自该平台的评分样本，没有样本时前两者为 null；兜底没有这些数据。
- 预览不针对具体曲目。曲目自身提供的音质更少时，正式取链的顺序可能不同。

### 评分

播放排序在长期评分基础上，取最近半小时内最多 12 个有效样本计算短期表现。成功率、成功耗时的指数移动平均（新样本权重 0.3）、P90、未降档比例和当前在途负载分别按 35%、30%、15%、10%、10% 参与计算。样本越少越依赖长期评分。竞速落败或被替换时仍在取链的健康源，只用已等待时间上调短期耗时估计，最多保留两分钟，下次成功即清除。该反馈不算失败，不触发熔断。首批耗时、探索计数和实时负载仅在内存中维护。

normal 按“实例 × 平台 × 动作”记录最近 32 个、7 天内的样本，权重按 12 小时半衰期衰减：成功 +1、降档成功 +0.85、强失败 -1；评分带权重 1 的零分先验，成功样本的衰减加权平均延迟每秒扣 0.1、最多 0.35，再按有效成功样本权重收紧，最终分数限于 -1 至 1。新取链只有通过真实音频验证才记成功；上游网络、超时和无效音频均罚源，缓存探测、本机解码器故障、槽位繁忙及预取不记分。完整评分与诊断保留长期样本，半开成功建立新的健康分层基线，不删除旧样本。

固定 5 秒失败合并窗口，第二批强失败起软冷却 30 秒，翻倍至最多 30 分钟；软冷却只降低优先级，不禁止调用。限流遵循 1 秒至 300 秒的 backoff。第四批强失败，或两批相隔至少 5 秒的无回应静默，会进入隔离；隔离逐档为 5 分钟、15 分钟、45 分钟、2 小时、6 小时（上限）。到期后同一实例×平台×动作只允许一个半开试探；失败立即升档再隔离，完整播放成功才清除隔离、限流、软冷却与连败，取消或本机故障只释放占用，取链回应本身不能提前恢复。

限流与隔离虽然共用对外 `retryUntil`，内部持久化单独记录隔离原因，新字段缺省值兼容旧格式；不能根据 `retryUntil` 或恢复后提升的历史隔离档位把短限流判成隔离。旧数据缺少原因时保守按未决暂停处理。配置指纹变更清理旧调度，重启恢复持久状态。正式播放短暂等待匹配的在途预取，再按自身交付条件验证直链缓存。等待上限见 [取流 API](stream.md)。

详情 `schedule` 包含 `platform`、`action`、`score`、`samples`、`success`、`failed`、`consecutiveFailures`、`coolingUntil`、`retryUntil` 及 `p50Ms/p95Ms/p99Ms`。fallback 不评分、不竞速、不持久化调度，只在主力与换源都没有结果后顺序取链；调用仍计入统计。

统计响应包括：

- `since/from/to`、`bucketMinutes`、`inFlight`；
- `total`：本次宿主运行期累计；`summary`：所选 1/24 小时窗口；
- `groups`：按平台及动作汇总；`trend`：时间桶；`recent`：窗口内最近最多 100 次调用。

汇总字段为 `calls/success/failed/cancelled/downgrades/attempts/durationMs/averageMs/maxMs/errors`。重装后重试计入 attempts；明细中的 `requestedQuality` 保留原请求档、`quality` 为实际返回档。统计只保留安全曲名、歌手和机器错误类别，不保存直链或插件原始错误；统计不跨宿主重启保存。

## 测试与错误

```json
{"trackId":"tr-wy-example","quality":"320k"}
```

测试只使用指定实例，省略音质取宿主默认音质，仍执行降档、准入、30 秒预算和真实媒体解码。返回 `{"track":曲目对象,"media":媒体对象}`，不返回直链或交付票据；`media` 字段与 [取流 API](stream.md) 相同，delivery 为 proxy。

常见错误为 400 `bad_request`、404 `not_found`、409 `conflict`、422 `load_failed`、502 `invalid_response/upstream`、504 `timeout`、503 `busy/unavailable`。测试播放使用独立错误映射：502 `unavailable`，reason 为 `no_source/exhausted/timeout/decoder_unavailable`；本机准入忙为 503 `busy` 并带 `Retry-After`。插件在取链错误中给出协议白名单细分原因（`private_address`、`service_unavailable`、`quota_exhausted`）时，`message` 给出对应的具体提示（私网/fake-ip 拦截、上游暂停或熔断、额度用尽），对外 reason 不变。取链报 `instance_not_loaded` 时，宿主只重装并重试一次。

music-url 若包含任意非空 secret 的明文（包括百分号或表单编码），宿主按 `invalid_response` 拒绝；normal 计强失败，不交付地址。歌词和封面由实际注入的 SourceMetadata 提供回落，缓存身份包含音源配置指纹。
