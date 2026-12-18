import type { BackupHealthOptions, BackupHealthResult, BackupSettings, BackupSettingsPatch, RemoteTarget } from '../types'

export function backupKindLabel(kind: string | null): string { return kind === 'auto' ? '自动' : kind === 'manual' ? '手动' : kind === 'pre_restore' ? '恢复前快照' : '未注明' }
export function backupPassphraseError(passphrase: string, repeated: string): string {
  const length = Array.from(passphrase).length
  if (length && (length < 8 || length > 256)) return '下载口令须为 8–256 个字符'
  return passphrase !== repeated ? '两次输入的口令不一致' : ''
}
export function validBackupTime(time: string): boolean { return time.length === 5 && /^(?:[01]\d|2[0-3]):[0-5]\d$/.test(time) }
export function backupTargetLabel(target: RemoteTarget): string { return target === 'webdav' ? 'WebDAV' : 'S3' }
export function backupSettingsError(settings: BackupSettings): string {
  if (!validBackupTime(settings.time)) return '请输入有效的每日时间（北京时间，00:00–23:59）'
  if (!Number.isInteger(settings.keep) || settings.keep < 1 || settings.keep > 60) return '每个远端保留份数须为 1–60 的整数'
  if (settings.webdav.enabled) { try { const url = new URL(settings.webdav.url); if (!url.hostname || !['http:', 'https:'].includes(url.protocol)) return '启用 WebDAV 时请输入有效的 HTTP/HTTPS URL' } catch { return '启用 WebDAV 时请输入有效的 HTTP/HTTPS URL' } }
  const draft = settings as BackupSettings & { passphrase?: string; webdav: BackupSettings['webdav'] & { password?: string; clearPassword?: boolean }; s3: BackupSettings['s3'] & { secretAccessKey?: string; clearSecretAccessKey?: boolean } }
  if (settings.s3.enabled && (!settings.s3.endpoint.trim() || !settings.s3.bucket.trim() || !settings.s3.accessKeyId.trim() || (!settings.s3.hasSecretAccessKey && !draft.s3.secretAccessKey))) return '启用 S3 时请填写 endpoint、bucket、access key 与 secret access key'
  return ''
}
export function backupSettingsPatch(settings: BackupSettings, baseline: BackupSettings): BackupSettingsPatch {
  const patch: BackupSettingsPatch = {}
  if (settings.auto !== baseline.auto) patch.auto = settings.auto
  if (settings.time !== baseline.time) patch.time = settings.time
  if (settings.keep !== baseline.keep) patch.keep = settings.keep
  const draft = settings as BackupSettings & { passphrase?: string; webdav: BackupSettings['webdav'] & { password?: string; clearPassword?: boolean }; s3: BackupSettings['s3'] & { secretAccessKey?: string; clearSecretAccessKey?: boolean } }
  if (draft.passphrase) patch.passphrase = draft.passphrase
  const webdav: NonNullable<BackupSettingsPatch['webdav']> = {}
  if (settings.webdav.enabled !== baseline.webdav.enabled) webdav.enabled = settings.webdav.enabled
  if (settings.webdav.url !== baseline.webdav.url) webdav.url = settings.webdav.url
  if (settings.webdav.username !== baseline.webdav.username) webdav.username = settings.webdav.username
  if (settings.webdav.path !== baseline.webdav.path) webdav.path = settings.webdav.path
  if (draft.webdav.password) webdav.password = draft.webdav.password
  else if (draft.webdav.clearPassword) webdav.clearPassword = true
  if (Object.keys(webdav).length) patch.webdav = webdav
  const s3: NonNullable<BackupSettingsPatch['s3']> = {}
  if (settings.s3.enabled !== baseline.s3.enabled) s3.enabled = settings.s3.enabled
  if (settings.s3.endpoint !== baseline.s3.endpoint) s3.endpoint = settings.s3.endpoint
  if (settings.s3.region !== baseline.s3.region) s3.region = settings.s3.region
  if (settings.s3.bucket !== baseline.s3.bucket) s3.bucket = settings.s3.bucket
  if (settings.s3.accessKeyId !== baseline.s3.accessKeyId) s3.accessKeyId = settings.s3.accessKeyId
  if (settings.s3.prefix !== baseline.s3.prefix) s3.prefix = settings.s3.prefix
  if (settings.s3.forcePathStyle !== baseline.s3.forcePathStyle) s3.forcePathStyle = settings.s3.forcePathStyle
  if (draft.s3.secretAccessKey) s3.secretAccessKey = draft.s3.secretAccessKey
  else if (draft.s3.clearSecretAccessKey) s3.clearSecretAccessKey = true
  if (Object.keys(s3).length) patch.s3 = s3
  return patch
}
const beijingDate = new Intl.DateTimeFormat('zh-CN', { timeZone: 'Asia/Shanghai', year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' })
export function backupDateTime(at: number | null | undefined): string {
  if (at == null || !Number.isFinite(at)) return '—'
  const parts = Object.fromEntries(beijingDate.formatToParts(at).map(part => [part.type, part.value]))
  return `${parts.year}/${parts.month}/${parts.day} ${parts.hour}:${parts.minute}:${parts.second}（北京时间）`
}
export function validRestoreConfirmation(text: string): boolean { return text === '恢复' }
export function restorePlanExpired(expiresAt: number, now = Date.now()): boolean { return expiresAt <= now }
export function backupFileError(file: { name: string; size: number }): string {
  if (!file.name.toLowerCase().endsWith('.lxscbak')) return '请选择 .lxscbak 备份文件'
  return file.size > 0 && file.size <= 1024 ** 3 ? '' : '请选择非空且不超过 1 GiB 的备份文件'
}

export function pollBackupHealth(options: BackupHealthOptions = {}): Promise<BackupHealthResult> {
  const fetchHealth = options.fetch ?? globalThis.fetch
  const setTimer = options.setTimer ?? setTimeout; const clearTimer = options.clearTimer ?? clearTimeout
  return new Promise(resolve => {
    let controller: AbortController | undefined
    let finished = false; let next: ReturnType<typeof setTimeout> | undefined; let deadline: ReturnType<typeof setTimeout> | undefined
    function finish(result: BackupHealthResult): void {
      if (finished) return
      finished = true
      if (next !== undefined) clearTimer(next)
      if (deadline !== undefined) clearTimer(deadline)
      options.signal?.removeEventListener('abort', cancel)
      controller?.abort(); resolve(result)
    }
    function cancel(): void { finish('cancelled') }
    async function check(): Promise<void> {
      if (finished) return
      // 上次探测挂起时先取消，保持每秒探测且不叠加连接。
      controller?.abort()
      const request = new AbortController(); controller = request
      next = setTimer(() => { void check() }, 1000)
      try {
        const response = await fetchHealth('/healthz', { cache: 'no-store', credentials: 'same-origin', signal: request.signal })
        if (request.signal.aborted) return
        if (response.status === 200) {
          const session = await fetchHealth('/web/api/auth/me', { cache: 'no-store', credentials: 'same-origin', signal: request.signal })
          if (!request.signal.aborted && session.status === 401) { finish('ready'); return }
        }
      } catch { /* 重启期间网络不可用属于预期状态，继续探测。 */ }
    }
    if (options.signal?.aborted) { finish('cancelled'); return }
    options.signal?.addEventListener('abort', cancel, { once: true })
    // 独立截止计时器保证挂起的健康请求也不会突破 90 秒。
    deadline = setTimer(() => finish('timeout'), 90000)
    next = setTimer(() => { void check() }, 1000)
  })
}
