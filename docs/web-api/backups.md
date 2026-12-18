# 数据备份与网页恢复

本领域统一位于 `/web/api/backups`，**全部接口仅管理员可用**，沿用 [全局会话、CSRF、安全响应头和错误信封](README.md)。时间戳为 Unix 毫秒，容量为字节。备份包含敏感账户与密钥资料，不应通过公共静态目录、共享链接或日志公开。

## 备份范围与限制

备份是**主库在线一致性快照，加上文件模式的加密密钥**，不是整个数据目录的镜像：

| 包含 | 不包含 |
|---|---|
| `lxsc.db` 中的用户、口令密文、API key、插件登记与设置、音源实例、曲库、歌单、统计等 | 插件可执行包与整个 `plugins/` 目录 |
| 文件密钥模式下的 `secret.key` | `config.yaml`、外部 `LXSC_SECRET_KEY` 的值 |
| 格式、版本、时间及文件校验摘要 | `cache.db` 及其 WAL/SHM、`covers/`、`run/`、宿主内存状态 |

- 主库通过只读连接执行 `VACUUM INTO` 生成快照；**创建备份无需停止宿主**，不要用运行中的 `lxsc.db` 单文件复制代替一致性快照。
- **插件包必须另行安装或保存**。恢复不会替换、删除或回滚本机插件目录，不保证插件版本与备份时相同；具体启动对账见下文。
- 音源和插件字段虽在主库中加密，备份仍包含账户及解密所需资料；未加密导出须按明文敏感资料保管。
- 外部密钥模式的包不含密钥。必须单独安全保管与备份相匹配的 `LXSC_SECRET_KEY`，否则不能恢复其中的加密字段。
- 只支持网页恢复，没有恢复命令行。Rust 版备份不转换 Go 版数据库，也不接受任意 SQLite 文件冒充合法备份。
- 恢复是**整体回退，不是合并**。备份之后创建的用户、改过的口令、API key、歌单和设置等不保留；用户与凭据回到备份时的状态。网页登录会话只在内存中，恢复重启后全部失效，旧 Cookie（包括备份时的 Cookie）不能代替重新登录。

### 本机存储与权限

```text
<data_dir>/
  backups/                                      0700
    lxsc-20261215-040000-auto.lxscbak              0600
    lxsc-20261215-153012-manual.lxscbak            0600
    lxsc-20261215-160501-pre_restore.lxscbak       0600
  restore/                                      0700
    uploads/                                    上传暂存
    plans/                                      预检计划
    pending/                                    待下次进程内启动应用
    previous/                                   应用失败时回滚原数据
    last.json                                   最近一次恢复结果
```

服务器 `backups/` 中的副本**始终未加密**，即使下载时选择口令也不会改变本机副本；目录与数据位于同一数据卷，不防磁盘损坏、数据卷丢失或同 uid 进程读取。应定期导出到独立、安全的存储位置。本机目录权限为 `0700`，备份文件及应用后的数据库/文件密钥权限为 `0600`。

备份名必须匹配：

```text
^lxsc-\d{8}-\d{6}-(auto|manual|pre_restore)(-\d+)?\.lxscbak$
```

同秒冲突可添加 `-2` 等序号。接口的 `{name}` 是文件名，不接受绝对路径、目录分隔符或 `..` 路径穿越；非法名称返回 `400 bad_request`。

## 归档与口令导出格式

未加密 `.lxscbak` 是 gzip 压缩 tar，固定包含 `manifest.json`、`lxsc.db`，文件密钥模式另含 `secret.key`。不包含任意插件包或用户提供的额外路径。

```ts
interface BackupManifest {
  format: 1
  kind: 'auto' | 'manual' | 'pre_restore'
  createdAt: number
  hostVersion: string
  schemaVersion: number
  serverId: string
  keyMode: 'file' | 'external'
  keyFingerprint: string
  files: { path: string; size: number; sha256: string }[]
}
```

`hostVersion` 为宿主版本，`schemaVersion` 为主库 `PRAGMA user_version`。`files` 对每个数据文件记录字节大小及 SHA-256。`keyFingerprint` 是 `SHA-256("lxsc-backup-key-v1" || 32 字节 AES 密钥)` 的十六进制前 32 字符，只用于匹配密钥，不是外部密钥本身。

下载口令可选：省略 `passphrase` 可导出未加密包；提供时必须为 8–256 个字符，空串不作为合法口令。前端的“留空不加密”应通过省略字段实现。口令不替代网页登录口令，丢失后无法找回。

加密文件仍使用 `.lxscbak` 扩展名，通过文件头识别：

- 未加密 gzip 魔数为 `1f 8b`。
- 加密魔数为 `b"LXSCBAK\x01"`，随后为 Argon2id 的 `m_cost`（KiB）、`t_cost`、`p`，各占 4 字节小端整数，再接 16 字节 salt、流式 nonce 前缀及 AES-256-GCM 分块密文。
- Argon2id 默认 `m_cost=65536`（64 MiB）、`t_cost=3`、`p=1`；解密拒绝超过 `m_cost=262144`（256 MiB）、`t_cost=10`、`p=4` 的参数。
- 使用 AEAD STREAM 构造，每块最多 64 KiB 明文，末块具有结束认证标记，校验块次序并拒绝截断或重排；不能当成若干独立、可任意拼接的 GCM 数据块。
- 具体采用 `EncryptorBE32` / `DecryptorBE32`：nonce 前缀为 7 字节，完整文件头共 43 字节；每块都将这 43 字节作为 AAD 认证。STREAM 把前缀、32 位大端递增块计数器及结束标记组成 GCM nonce。
- 文件头之后直接连续写密文块，不另写长度字段。每个满明文块为 65536 字节，对应 65552 字节密文（含 16 字节认证标签），按非末块认证；最后一个短块为 0–65535 字节明文加 16 字节标签，按末块认证。即使输入长度恰好为 64 KiB 的整数倍，也必须追加空明文的末块标签，不能在满块后直接结束。
- 加密下载、上传及解密均以流式方式处理，不将整份备份读入内存。口令错误或认证失败统一为 `bad_passphrase`，不区分错误口令与密文篡改。

## 自动调度与保留策略

```ts
interface BackupSettings {
  auto: boolean  // 默认 true
  time: string   // 默认 "04:00"，固定北京时间 UTC+8
  keep: number   // 默认 7，范围 1–60
}
```

备份设置保存在主库 `settings` 表，由本领域接口读写，**不属于** `/settings` 的 `RuntimeSettings`，也不是 `config.yaml` 配置键。

- 每天按设定时刻执行，固定 UTC+8，不随容器或系统时区变化。
- 如果宿主在最近一个应执行时刻没有运行，且该时刻之后还没有自动备份，启动 **5 分钟后补做一次**；不是把每个停机日全部补齐。
- 自动备份只保留最近 `keep` 份；调小 `keep` 会立即清理多余自动备份。
- 手动备份不会被自动保留策略删除，需管理员手动清理。
- 每次确认恢复前创建 `pre_restore` 快照，独立保留最近 3 份，不占自动备份配额。
- 自动备份失败只记录到 `lastAuto`，不使宿主停止。
- 同一时刻只允许一个备份或恢复操作，冲突返回 `409 busy`。下载授权、预检计划与上传暂存都有独立时效，不能将列表的 `running` 当作确认恢复的凭据。

## 列表与设置

### `GET /backups` → `BackupsView`

```ts
interface BackupEntry {
  name: string
  kind: 'auto' | 'manual' | 'pre_restore'
  createdAt: number
  size: number
  hostVersion: string
  schemaVersion: number
  keyIncluded: boolean
}

interface BackupsView {
  items: BackupEntry[]  // 按 createdAt 降序，不使用通用分页
  settings: BackupSettings
  nextAutoAt: number | null  // auto=false 时为 null
  lastAuto: {
    at: number
    ok: boolean
    error: string | null
    name: string | null
  } | null
  running: boolean
  keyMode: 'file' | 'external'
  usageBytes: number  // backups/ 总占用
  lastRestore: {
    at: number
    source: string
    backupCreatedAt: number | null
    ok: boolean
    error: string | null
  } | null
}
```

### `PUT /backups/settings` → `BackupsView`

正文为 `Partial<BackupSettings>`，省略字段不修改，例如：

```json
{ "auto": true, "time": "04:00", "keep": 7 }
```

`time` 必须为两位小时与两位分钟的 `HH:MM`，范围 `00:00`–`23:59`；`keep` 必须为 1–60 的整数，错误为 `400 bad_request`。保存后立即重新计算 `nextAutoAt`，调小保留数同时清理过量自动备份。

## 手动创建、删除与下载

### `POST /backups` → `BackupEntry`

正文 `{}`。同步生成一份手动在线备份，可能需要数秒；正在执行备份或恢复时返回 `409 busy`。

### `DELETE /backups/{name}` → `204 No Content`

仅删除指定本机备份。不合法的名称为 `400 bad_request`，不存在为 `404 not_found`。

### `POST /backups/{name}/export`

```ts
// 请求
{ passphrase?: string }

// 响应
{ url: string; expiresAt: number; encrypted: boolean; filename: string }
```

返回一次性下载授权，`url` 固定形如 `/web/api/backups/downloads/<token>`，**5 分钟有效且绑定当前登录用户**。口令长度错误为 `400 bad_request`。不要把口令放入 URL、查询串、文件名或浏览器持久存储。

### `GET /backups/downloads/{token}` → 文件流

下载地址仍须携带当前管理员 Cookie，不是任何人持有即可读取的公开链接。token 用后即失效；无效、过期或不属于当前用户返回 `404 not_found`。

```http
Content-Type: application/octet-stream
Content-Disposition: attachment; filename="lxsc-backup-YYYYMMDD-HHMMSS.lxscbak"
Cache-Control: no-store
```

加密下载文件名为 `lxsc-backup-YYYYMMDD-HHMMSS-encrypted.lxscbak`。服务端边读边加密输出，不更改本机备份。断开的下载不要假定可以复用 token 或续传，应重新申请导出授权。

## 恢复来源与预检

### `POST /backups/restore/upload`

正文为原始文件字节，**不是 JSON、multipart 或 base64**；使用 `Content-Type: application/octet-stream`，仍执行同源/CSRF 检查。

```ts
// 响应
{ uploadId: string; encrypted: boolean; size: number }
```

流式落盘到 `restore/uploads/`，单次上限 **1 GiB**，超出为 `413 limit_exceeded`。上传成功不代表备份有效；若 30 分钟内未被 prepare 使用，自动清理上传暂存。

### `POST /backups/restore/prepare` → `RestorePlan`

```ts
// backup 与 uploadId 必须二选一
{ backup?: string; uploadId?: string; passphrase?: string }

interface RestorePlan {
  token: string
  expiresAt: number
  summary: {
    name: string  // 本机备份名或上传文件说明
    kind: 'auto' | 'manual' | 'pre_restore' | null
    createdAt: number
    hostVersion: string
    schemaVersion: number
    currentSchemaVersion: number
    keyMode: 'file' | 'external'
    users: number
    playlists: number
    sourceInstances: number
    plugins: {
      id: string
      kind: string
      version: string  // 备份内的登记版本，不承诺恢复该版本的插件包
      installedHere: boolean
    }[]
  }
  warnings: string[]  // 可直接展示的中文提示
}
```

prepare 不替换现用数据库。服务端按以下顺序预检：

1. 必要时按口令解密，安全解包到 `restore/plans/<token>/`。
2. 校验 `manifest.json`、文件范围、大小及每个文件的 SHA-256。
3. 只读打开快照，要求 `PRAGMA integrity_check` 为 `ok`；`user_version` 不得高于当前宿主支持的迁移版本，较旧则提示恢复后迁移。
4. 校验加密密钥与已有加密数据能否配套使用，再生成摘要及一次性恢复 token，**15 分钟有效**；到期或取消会删除计划目录。

密钥模式必须满足：

| 备份模式 | 当前宿主模式 | 结果 |
|---|---|---|
| `file`，含 `secret.key` | 未配置外部密钥 | 使用包内密钥试解已有加密数据，失败为 `invalid_backup` |
| `file`，含 `secret.key` | 配置了外部 `LXSC_SECRET_KEY` | `key_mismatch`，因为重启后外部密钥会覆盖文件密钥选择 |
| `external`，不含密钥 | 同样使用外部密钥且指纹一致 | 可继续预检 |
| `external` | 文件密钥模式，或外部密钥指纹不同 | `key_mismatch` |

加密包缺少口令或口令/认证错误为 `400 bad_passphrase`，前端应据此提示输入或重试口令。来源不存在为 `404 not_found`，并发操作为 `409 busy`，新版本数据为 `400 unsupported_version`，密钥不匹配为 `400 key_mismatch`，归档、摘要或数据库无效为 `400 invalid_backup`；中文 `message` 可直接展示。

### 恢复后的插件启动对账

以下行为由真实 `Host::start`、数据库及插件管理 HTTP 接口的回归测试覆盖，不是备份额外实现的一套插件迁移规则。预检应如实提示差异，**`installedHere=true` 不代表版本相同或插件一定能就绪**。

| 备份数据库与本机目录 | 恢复后实际启动行为 |
|---|---|
| 备份有登记，本机缺插件目录 | 保留数据库登记与 enabled；Supervisor 不创建该插件的运行项；网页返回 `manifestMissing=true`。原登记启用时显示 `state="fault"`、`fault=true`、无 PID，需重新安装插件包。 |
| 本机有合法插件目录，备份无登记 | 宿主重新发现，按本机清单版本以 `origin="local"`、空的已存设置登记，默认启用并尝试启动；服务插件使用清单默认路径段和根挂载。存在挂载/平台冲突时会禁用；清单或入口无效的目录不会登记，成功发现也不等于握手就绪。 |
| 同 ID、同类型，本机清单版本与备份登记不同 | **以本机清单版本覆盖数据库 version**，不是下载旧包；保留备份中的 enabled、settings（含原密文）、origin、originUrl、已有 segment、rootMount 与 installedAt，刷新 updatedAt，并清除旧版本的持久 fault。若保留为启用状态则尝试启动，停用状态不会自行启用。 |

因此恢复前应明确展示：哪些插件需重装，哪些本机额外插件可能重新启用，哪些会使用不同于备份登记的本机版本，以及旧数据将自动迁移的提示。新插件版本若不接受备份设置仍可能配置失败；备份不负责转换插件私有数据或保证第三方插件兼容。

### `DELETE /backups/restore/plans/{token}` → `204 No Content`

取消预检并清理相应计划的临时文件，不更改正在运行的数据库。

## 确认恢复与进程内重启

### `POST /backups/restore/confirm`

```ts
// 请求
{ token: string }

// HTTP 202 响应
{ restarting: true }
```

确认后依次执行：

1. 在线生成一份 `pre_restore` 快照，保留恢复前的数据与适用的文件密钥。
2. 把已预检计划原子移动到 `restore/pending/`，最后写入 `READY` 标记，不能将半完成计划当作可应用数据。
3. 响应 HTTP 202，约 300 ms 后触发**同一进程内重启**：优雅关闭插件、服务与数据目录锁，再重新 `Host::start`；不依赖 Docker 重启策略。
4. 新启动在取得 `.host.lock` 后、加载 `SecretBox` 和打开数据库前应用 pending：把原主库及 WAL/SHM、适用的 `secret.key` 移入 `restore/previous/`，放入已校验的新数据并设置 `0600`，删除可重建的 `cache.db*`，再继续数据库打开与迁移。
5. 文件应用或随后打开/迁移失败时，将 previous 原数据移回并继续用原数据启动；成功后删除 previous。最近结果写入 `restore/last.json`，通过 `GET /backups` 的 `lastRestore` 展示。

**202 仅表示接受恢复并将重启，不等于恢复最终成功。** 前端应显示“正在恢复并重启”，按以下顺序等待：

- 轮询站点根路径 **`GET /healthz`**，不是 `/web/api/healthz`。
- 先等它失败，或先直接等待 1 秒，避免把重启前的健康响应当成恢复完成；之后每秒请求一次，最长 90 秒。
- 恢复后跳转登录页，提示“已恢复，请使用备份时的账号重新登录”；若超时则提示检查宿主日志，不无限等待。
- 重新登录后读取 `lastRestore` 判断是否成功、是否回滚到原数据。若恢复失败回滚，使用原数据中的账户口令。

`lastRestore` 中 `at` 为执行时间，`source` 是本机备份名或上传文件说明，`backupCreatedAt` 是备份创建时间（无法获知时为 `null`），`ok` 是最终结果，`error` 为中文错误或 `null`。不要仅根据 `/healthz` 恢复 200 就断言数据恢复成功。
