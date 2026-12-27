# 网页取流与播放诊断 API

网页取流和服务插件 `POST /v1/host/playback/prepare` 共用音源选择、真实 FFmpeg 验证、缓存、准入、票据和流式交付。网页使用登录会话中的真实用户，不允许传 `userId` 冒充；内部票据不绑定插件，服务插件票据绑定申请插件及原客户端方法、Range、If-Range。

## `GET /web/api/stream/{id}`，同时支持 HEAD

`{id}` 为宿主曲目 ID，例如 `tr-wy-example`。需要有效登录会话；无需服务插件，也不向网页返回 JSON 票据。

| 参数 | 取值 | 默认值与行为 |
|---|---|---|
| `quality` | `128k/192k/320k/flac/flac24bit/master/atmos/atmos_plus/dolby` | 省略取用户默认音质；`hires` 归一为 `flac24bit` |
| `delivery` | `auto/proxy` | 默认 auto；最终仍由全局 streamMode 与安全上下文决定 |
| `purpose` | `stream/download` | 默认 stream；download 开启严格范围验证及附件文件名 |
| `record` | `true/false` | 默认 true，仅记录播放准备及交付诊断 |
| `secure` | `0/1` | `1` 可主动要求 HTTPS 客户端策略；`0` 不能撤销宿主判定的可信 HTTPS |
| `ifRange` | HTTP 校验器原文，URL 编码 | 覆盖客户端 `If-Range` 请求头，供重新下载时显式选择校验器 |

未知字段或无效枚举返回 400，包括 `userId`。`secure` 不接受 0/1 以外的值。Range、If-Range 不允许重复头。

示例：

```text
/web/api/stream/tr-wy-example?quality=flac&delivery=proxy
/web/api/stream/tr-wy-example?purpose=download&delivery=proxy&ifRange=%22resource-v1%22
```

### 交付

- **302**：返回已验证直链的 Location，正文为空，`Cache-Control: no-store`、`Referrer-Policy: no-referrer`。宿主不能观察后续客户端直连下载是否成功，因此 redirect 的 success 只表示成功交出跳转。
- **200/206**：宿主流式代理音频，内存有界，不设置响应体总量上限。使用安全出站，逐跳核对地址；不透传客户端 Cookie、Authorization、X-Lxsc 或上游 trailers。
- **HEAD**：默认代理取得真实响应头后关闭上游，正文为空。全局 `streamMode=force_redirect` 时，HEAD 与 GET 均返回 302，相同选源条件下共享在途准备与验证。每个请求单独校验原始方法、Range 和 If-Range，并使用独立的一次性票据。
- **416**：范围非法、资源身份或续传响应不匹配；不会把上游错误页面当音频输出。客户端应重新下载整份文件。

音源返回酷我（`*.kuwo.cn` 单级子域名）和 QQ 音乐（`*.stream.qqmusic.qq.com`、`aqqmusic.tc.qq.com`）的 `http://` 直链时，宿主先用同一地址的 `https://` 做真实探测，通过后验证、缓存和交付的都是 https 地址；只有 https 连接失败或超时才退回原来的 http。其他域名保持音源给出的协议。

非 force_redirect 时，全局 proxy、客户端 delivery=proxy、HEAD、可信 HTTPS 客户端访问 HTTP 直链均采用代理。force_redirect 优先于上述偏好；客户端无法用查询参数绕过该全局策略。

启用直链缓存后，宿主按用户、客户端、可选会话、曲目、音质及交付条件识别重复起播。一次流式 GET 返回 302 后，同一客户端在 250 毫秒至 20 秒内再次从头请求且仍选中同一地址时，宿主尝试同平台、同曲目、同实际音质的其他健康主力。宿主为同一客户端返回另一首曲目的起播 302 后，上一首的重试计时结束。切歌以客户端请求的原始曲目为准。切回上一首时重新计时，已交付的备用地址仍可用于续读。

每轮最多尝试 3 个实例，同时最多 2 路且受 sourceConcurrency 限制，并发重试共享 1.2 秒预算。找不到合适的备用直链时沿用原地址，5 秒内暂停再次尝试。

从头请求指没有有效 If-Range，且没有 Range 或使用 `bytes=0-` 的 GET。HEAD、有限首段探测和续读均不会触发换链。对当前地址的有效非零分段会结束本轮重试计时。已知文件长为 N 字节时，起点大于或等于 N 的分段保留重试机会。换链在 302 票据成功交付时生效，此后同一客户端的预检和续读优先使用该地址。备用地址仅在内存中保留，遵守直链有效期且最长 10 分钟，最多保存 512 条客户端记录。其他会话继续使用共享缓存。重复起播仅是判断依据，客户端连通性仍需在设备端确认。

在 `force_redirect` 下，跨平台起播的共享提示过期后，同一会话在交付后 10 分钟内的预检和分段请求仍会优先查找已交付版本。只有缓存地址与上次交付一致且仍通过验证时才复用。重新从头起播可选回原平台。

代理保留媒体头白名单：Content-Type、Content-Length、Content-Range、Accept-Ranges、ETag、Last-Modified；带 `Cache-Control: private, no-store`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`。download 使用 `attachment`，ASCII 备用文件名与 RFC 5987 UTF-8 `filename*`；文件扩展名来自真实解码格式，不相信源 URL 后缀。

### 严格续传

只接受单一 `bytes=` 范围，多范围拒绝。非零起点下载必须代理，且上游须返回：

1. 206，Content-Range 起止与请求精确匹配，总长合法；
2. Content-Length 存在时与本次范围字节数匹配；
3. 与有效 If-Range 相符的强 ETag 或 Last-Modified 日期，弱 ETag 不可用于续传。

请求 `bytes=0-` 可重新拿整份 200；指定有限 end 或 suffix 时采用更保守的精确范围规则。redirect 不能保证非零续传，因此准备时拒绝；仅从零开始或已知覆盖整份文件的 suffix 可跳转。准备返回的媒体 length 始终整文件长，206 的 HTTP Content-Length 则是本次范围长，不能混用。

代理读取错误或未达到声明长度时，响应体返回传输错误，不会以正常 EOF 结束；坏直链及相关探测/换平台结论作废，反馈 normal 的 media 强失败。下游取消只记 interrupted，不惩罚源。宿主能观察上游读取及响应体取消，但最后一帧进入 HTTP 发送缓冲后才发生的下游 socket 写失败不一定可精确区分，诊断不是客户端完整下载确认。

### 准备、缓存与错误

quality 模式优先健康等级，再比较请求档、动态评分与创建顺序，允许源内及源间降档。已有可播放结果后停止扩展，只等在途更高档。已有 FLAC 及以上时再等 150–300 毫秒，其他档再等 300–500 毫秒，具体按更高档候选近期 P90 加 50 毫秒确定。若更高档候选都已降级或近期成功率、达标率很低，只等 75 毫秒。后续成功不会延长等待期限。speed 模式选最早可播放结果。

sourceConcurrency 是主力实际在途的取链＋验证上限，本平台和跨平台共享额度。首批按近期表现发起 1–3 路，按首批首次成功耗时的 P90 自适应追加，默认间隔 250 毫秒，失败立即补位。满并发时可替换取链过慢的健康实例。详见[自适应竞速](sources.md#自适应竞速)。

选源依次为本平台主力（normal）、换平台主力、兜底（fallback），角色只由管理员指定（见 [音源 API](sources.md) 的“主力与兜底”）。并发至少为 2 且本平台取链停滞时，正式播放可提前检索其他平台，选择一路同歌手、同版本、相近时长的健康主力加入竞速。主力共用并发额度和音质等待窗口。本平台主力没有结果时复用检索结果，继续尝试其余换平台候选。随后按创建顺序逐个尝试兜底，换源搜到的曲目一并交给兜底。

存在可用兜底时，主力不论因何没有结果都会转入兜底，包括超时、断网、限流或隔离暂停、换源搜索失败及插件返回 unavailable/busy。唯一例外是本机无法验证音频（缺少解码器或解码排队已满），直接返回原错误，不调用兜底。存在兜底时主力与换源合计最多 15 秒，到时中止并记 `normal_timeout` 事件；没有兜底时不设此上限。限流和隔离都保留 `source_paused` 诊断事件，指定实例测试仍提示限流或故障暂停。

同曲目、音质、配置及交付条件的正式准备合并，最后一个等待者取消即撤销共享准备任务。正式播放开始选择前，会登记为同曲目、同音质、同配置指纹的在途预取的等待者。可并发且至少两个健康主力可用时，按首批历史等待 100–500 毫秒（默认 250 毫秒），其他情况最多等 1 秒。该等待也保护预取任务免于预取客户端取消。预取成功后，正式播放从已有直链缓存正常取用，交付条件不同则按正常规则重新探测，不直接共享预取的选择结果。预取失败或等待超时立即回到正式流程，不继承预取失败结论、不为预取记分，也不将其失败事件并入播放诊断；等待计入整体准备期限，取消及最后等待者离开仍会撤销任务。预取本身仅 1 路并发、交付偏好 auto，预算 12 秒；urlCacheTTL=0 时直接跳过。

单次取链 4 秒，取链＋探测单次上限 8 秒，真实探测 3 秒，换平台搜索 5 秒，整体准备 30 秒。解码槽位按 CPU 数限制为 1–4 个，槽位不足时在探测预算内排队；截止时仍等待本机槽位则返回 busy，不当成音源超时、不扣分、不删除有效直链缓存，decoder_unavailable 同样保留缓存。全局准备准入 16、队列 32、每用户 4，最多等 2 秒；代理传输准入 32、无排队、每用户 4。未消费票据固定 30 秒过期并释放上游连接与额度。

直链按 urlCacheTTL 保存（0 关闭，-1 永久）；降档最多 5 分钟、TX 最多 60 秒、fallback 最多 10 分钟，取最严格上限。探测成功 45 秒，失败 3 秒；decoder_unavailable、busy、timeout 不入失败探测缓存，预取只缓存成功探测，不保存失败探测结论。完整失败结论保存 30 秒。仅在前序主力确定失败并最终选用替代结果时，跨平台或兜底结论保存 30 分钟。强制跳转且启用直链缓存时，提前换源胜出或前序主力仅临时失败，会为同曲、同请求音质、相同配置及交付条件的后续请求保留 5 秒候选提示，仅用于复用有效直链。临时故障时兜底直链也最多缓存 5 秒。命中结论或提示均不续期。插件版本/启停、实例启停/内容/能力/调度角色与分区开关及播放、出站配置指纹改变会作废旧缓存，普通进程重启不改变资源 digest。

错误体采用统一格式：

```json
{"error":{"code":"unavailable","message":"暂时没有可播放的音频","reason":"exhausted"}}
```

- 401 unauthorized：未登录；404 not_found：用户或曲目不存在；400 bad_request：参数不合法。
- 502 unavailable，reason 恰为 `no_source`、`exhausted`、`timeout`、`decoder_unavailable` 之一。
- 503 busy，本机准入或解码槽位繁忙，带 retryAfterMs 和 Retry-After。
- 416 range_not_satisfiable，严格续传不安全。

## 播放诊断

均要求登录，普通用户只能查询本人；管理员可查询全部。无权限的日志与不存在的日志统一返回 404。30 天自动清理，每条日志最多最近 100 个事件。`record=false` 不生成诊断；日志不写 now_playing、history、listening_sessions、listening_days 或任何收藏、评分、队列。

### `GET /web/api/playback/logs?page=1&limit=50`

沿用统一分页，page 从 1 开始，limit 默认 50、最大 200：

```json
{"items": [], "total": 0, "hasMore": false}
```

每项字段：`id/userId/pluginId/client/playbackKey/trackId/resolvedTrackId/instanceId/instanceName/requestedQuality/quality/delivery/outcome/status/cached/startedAt/updatedAt`。时间为 Unix 毫秒；status 是 HTTP 状态字符串或 null；outcome 可为 preparing、prepared、success、failed、interrupted、expired。`trackId` 是原请求曲目，`resolvedTrackId` 是实际选择曲目；网页 pluginId 为 null。

### `GET /web/api/playback/logs/{id}`

返回 `{"log":日志对象,"events":[事件对象]}`。

### `GET /web/api/playback/logs/{id}/events`

返回 `{"items":[事件对象]}`，与详情采用同一事务内的权限判断。

事件字段为 `id/at/stage/instanceId/platform/quality/status/cached/error/elapsedMs`。stage 包括 metadata、music_url_start、music_url、media_probe_start、media_probe、source_replaced、cross_search、cross_hedge、normal_timeout、fallback、url_cache_invalidated、proxy_response、proxy_first_frame、prepare、redirect、head、range、proxy_copy、ticket_expired 等。source_replaced 标记取链较慢的请求被替换，elapsedMs 为撤销时已等待的时长。error 仅机器类别，不含直链、签名参数、密钥或插件原始错误；music_url 阶段在插件给出协议白名单细分原因（`private_address`、`service_unavailable`、`quota_exhausted`）时记录该原因，否则记录错误码。取消或总预算超时仍保留已完成的选择阶段，最终交付/中断事件保留在最近百条内。

直链流式 GET 以 `redirect_start` 和 `redirect_range` 区分从头请求和分段请求。`redirect_retry` 表示尝试换链，`redirect_alternative` 表示选中备用地址，`redirect_reuse` 表示沿用原地址，其中 `error=budget_timeout` 表示换链已用完 1.2 秒预算。`redirect_resume` 表示复用已交付的备用地址，`substitute_cache` 表示复用缓存中的换源结果。`redirect.elapsedMs` 从服务端进入播放准备计至构造跳转响应，旧版本的 0 为占位值。网页将成功的 302 标为“已返回跳转”。

代理请求的 `proxy_response.elapsedMs` 记录打开上游至收到响应头的耗时。`proxy_first_frame.elapsedMs` 从服务端进入播放准备开始计时，直到首次向 HTTP 层交付非空音频数据，包含准入、选源、验音与等待首帧的时间。每次代理交付最多记录一次。HEAD、302、空流和首帧前中断的请求没有该事件。`proxy_copy` 记录传输收尾。客户端跟随 302 后的等待和设备实际出声时间需在客户端测量。
