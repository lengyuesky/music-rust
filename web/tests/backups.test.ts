import { afterEach, describe, expect, it, vi } from 'vitest'
import { backupsApi } from '../src/backups'
import { backupDateTime, backupFileError, backupKindLabel, backupPassphraseError, backupSettingsError, backupSettingsPatch, pollBackupHealth, restorePlanExpired, validBackupTime, validRestoreConfirmation } from '../src/utils/backups'
import type { BackupSettings } from '../src/types'

const response = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status, headers: { 'Content-Type': 'application/json' } })
const emptySettings = (): BackupSettings => ({ auto: false, time: '04:00', keep: 7, hasPassphrase: false, webdav: { enabled: false, url: '', username: '', hasPassword: false, path: '' }, s3: { enabled: false, endpoint: '', region: '', bucket: '', accessKeyId: '', hasSecretAccessKey: false, prefix: '', forcePathStyle: false } })
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); vi.restoreAllMocks() })

describe('备份表单与摘要纯逻辑', () => {
  it('所有备份类型使用中文标签，未注明的上传类型也可展示', () => {
    expect(['auto', 'manual', 'pre_restore', null].map(kind => backupKindLabel(kind as Parameters<typeof backupKindLabel>[0]))).toEqual(['自动', '手动', '恢复前快照', '未注明'])
  })
  it('下载口令可不加密，但两项仍须一致', () => {
    expect(backupPassphraseError('', '')).toBe('')
    expect(backupPassphraseError('12345678', '12345678')).toBe('')
    expect(backupPassphraseError('12345678', '不同口令')).toContain('不一致')
    expect(backupPassphraseError('', '残留口令')).toContain('不一致')
  })
  it('口令长度边界按字符计算，不裁剪空格', () => {
    for (const length of [7, 257]) expect(backupPassphraseError('密'.repeat(length), '密'.repeat(length))).toContain('8–256')
    for (const length of [8, 256]) expect(backupPassphraseError('密'.repeat(length), '密'.repeat(length))).toBe('')
    expect(backupPassphraseError('𠮷'.repeat(8), '𠮷'.repeat(8))).toBe('')
    expect(backupPassphraseError('        ', '        ')).toBe('')
  })
  it('每日时间严格符合 HH:MM 与有效时分范围', () => {
    for (const time of ['00:00', '04:00', '23:59']) expect(validBackupTime(time)).toBe(true)
    for (const time of ['', '4:00', '04:0', '24:00', '12:60', ' 04:00', '04:00\n', '04:00:00']) expect(validBackupTime(time)).toBe(false)
  })
  it('保留份数校验覆盖整数、上下界与非法数值', () => {
    const settings: BackupSettings = emptySettings()
    for (const keep of [1, 60]) expect(backupSettingsError({ ...settings, keep })).toBe('')
    for (const keep of [0, 61, 1.5, Number.NaN, Infinity]) expect(backupSettingsError({ ...settings, keep })).toContain('1–60')
    expect(backupSettingsError({ ...settings, time: '24:00' })).toContain('北京时间')
  })
  it('设置补丁只包含变更项，并保留关闭开关的 false', () => {
    const baseline: BackupSettings = { ...emptySettings(), auto: true }
    expect(backupSettingsPatch({ ...baseline }, baseline)).toEqual({})
    expect(backupSettingsPatch({ ...baseline, auto: false }, baseline)).toEqual({ auto: false })
    expect(backupSettingsPatch({ ...baseline, auto: false, time: '23:59', keep: 60 }, baseline)).toEqual({ auto: false, time: '23:59', keep: 60 })
    expect(baseline).toEqual({ ...emptySettings(), auto: true })
  })
  it('摘要时间固定使用北京时间，零时间戳也有效', () => {
    expect(backupDateTime(Date.UTC(2026, 11, 15, 20, 5, 6))).toBe('2026/12/16 04:05:06（北京时间）')
    expect(backupDateTime(0)).toContain('08:00:00')
    for (const at of [null, undefined, Number.NaN]) expect(backupDateTime(at)).toBe('—')
  })
  it('确认文本必须恰好是恢复，预检在截止时刻失效', () => {
    expect(validRestoreConfirmation('恢复')).toBe(true)
    for (const text of ['', ' 恢复', '恢复 ', '恢复\n', '确认恢复']) expect(validRestoreConfirmation(text)).toBe(false)
    expect(restorePlanExpired(1000, 999)).toBe(false); expect(restorePlanExpired(1000, 1000)).toBe(true)
  })
  it('本地文件限定扩展名、非空与 1 GiB 上限', () => {
    expect(backupFileError({ name: '测试.LXSCBAK', size: 1024 ** 3 })).toBe('')
    expect(backupFileError({ name: '测试.zip', size: 1 })).toContain('.lxscbak')
    for (const size of [0, 1024 ** 3 + 1]) expect(backupFileError({ name: '测试.lxscbak', size })).toContain('1 GiB')
  })
})

describe('恢复健康探测状态机', () => {
  function timers() { vi.useFakeTimers(); return { setTimer: (callback: () => void, delay: number) => setTimeout(callback, delay), clearTimer: (timer: ReturnType<typeof setTimeout>) => clearTimeout(timer) } }
  it('先等待一秒，再验证健康端点与旧会话失效，200/401 后清理计时器', async () => {
    const clock = timers(); const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValueOnce(new Response(null)).mockResolvedValueOnce(new Response(null, { status: 401 }))
    const pending = pollBackupHealth({ ...clock, fetch })
    await vi.advanceTimersByTimeAsync(999); expect(fetch).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1); expect(await pending).toBe('ready')
    expect(fetch.mock.calls.map(call => call[0])).toEqual(['/healthz', '/web/api/auth/me'])
    for (const call of fetch.mock.calls) expect(call[1]).toMatchObject({ cache: 'no-store', credentials: 'same-origin', signal: expect.any(AbortSignal) })
    expect(vi.getTimerCount()).toBe(0)
  })
  it('网络失败、旧实例与非 200 状态都继续轮询，直到认证端点返回 401', async () => {
    const clock = timers()
    const fetch = vi.fn<typeof globalThis.fetch>()
      .mockRejectedValueOnce(new TypeError('连接失败'))
      .mockResolvedValueOnce(new Response(null, { status: 503 }))
      .mockResolvedValueOnce(new Response(null))
      .mockResolvedValueOnce(new Response(null))
      .mockResolvedValueOnce(new Response(null))
      .mockResolvedValueOnce(new Response(JSON.stringify({ user: { id: 1 } }), { status: 200 }))
      .mockResolvedValueOnce(new Response(null))
      .mockRejectedValueOnce(new TypeError('认证端点暂不可用'))
      .mockResolvedValueOnce(new Response(null))
      .mockResolvedValueOnce(new Response(null, { status: 401 }))
    const pending = pollBackupHealth({ ...clock, fetch })
    await vi.advanceTimersByTimeAsync(6000)
    expect(await pending).toBe('ready')
    expect(fetch.mock.calls.map(call => call[0])).toEqual(['/healthz', '/healthz', '/healthz', '/web/api/auth/me', '/healthz', '/web/api/auth/me', '/healthz', '/web/api/auth/me', '/healthz', '/web/api/auth/me'])
    expect(vi.getTimerCount()).toBe(0)
  })
  it('最多等待 90 秒，持续失败后不再发出请求', async () => {
    const clock = timers(); const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(new Response(null, { status: 503 }))
    const pending = pollBackupHealth({ ...clock, fetch })
    await vi.advanceTimersByTimeAsync(90000); expect(await pending).toBe('timeout'); expect(fetch).toHaveBeenCalledTimes(89)
    await vi.advanceTimersByTimeAsync(10000); expect(fetch).toHaveBeenCalledTimes(89); expect(vi.getTimerCount()).toBe(0)
  })
  it('挂起请求每秒取消重探，90 秒截止仍有效', async () => {
    const clock = timers(); const fetch = vi.fn<typeof globalThis.fetch>().mockImplementation(() => new Promise(() => undefined))
    const pending = pollBackupHealth({ ...clock, fetch })
    await vi.advanceTimersByTimeAsync(2000)
    expect(fetch.mock.calls[0]?.[1]?.signal?.aborted).toBe(true); expect(fetch.mock.calls[1]?.[1]?.signal?.aborted).toBe(false)
    await vi.advanceTimersByTimeAsync(88000); expect(await pending).toBe('timeout')
    expect(fetch.mock.calls.at(-1)?.[1]?.signal?.aborted).toBe(true); expect(vi.getTimerCount()).toBe(0)
  })
  it('已取消的旧探测即使迟到返回 200 也不能误报恢复', async () => {
    const clock = timers(); let resolve: (value: Response) => void = () => undefined
    const fetch = vi.fn<typeof globalThis.fetch>().mockImplementationOnce(() => new Promise(done => { resolve = done })).mockResolvedValue(new Response(null, { status: 503 }))
    const controller = new AbortController(); const pending = pollBackupHealth({ ...clock, fetch, signal: controller.signal })
    await vi.advanceTimersByTimeAsync(2000); resolve(new Response(null)); await vi.advanceTimersByTimeAsync(1000)
    expect(fetch).toHaveBeenCalledTimes(3); controller.abort(); expect(await pending).toBe('cancelled'); expect(vi.getTimerCount()).toBe(0)
  })
  it('提前或进行中取消均清理计时器和请求', async () => {
    const clock = timers(); const fetch = vi.fn<typeof globalThis.fetch>().mockImplementation(() => new Promise(() => undefined))
    const before = new AbortController(); before.abort()
    expect(await pollBackupHealth({ ...clock, fetch, signal: before.signal })).toBe('cancelled'); expect(fetch).not.toHaveBeenCalled()
    const during = new AbortController(); const pending = pollBackupHealth({ ...clock, fetch, signal: during.signal })
    await vi.advanceTimersByTimeAsync(1000); during.abort(); expect(await pending).toBe('cancelled')
    expect(fetch.mock.calls[0]?.[1]?.signal?.aborted).toBe(true); expect(vi.getTimerCount()).toBe(0)
  })
})

describe('备份接口严格遵循契约', () => {
  it('远端创建与测试连接遵循目标请求和结果契约', async () => {
    const fetch = vi.fn().mockResolvedValueOnce(response({ name: 'remote.lxscbak', size: 10, encrypted: true, results: [{ target: 'webdav', ok: true }, { target: 's3', ok: false, error: '拒绝访问' }] })).mockResolvedValueOnce(response({ ok: true, message: '连接成功' })); vi.stubGlobal('fetch', fetch)
    const created = await backupsApi.create()
    expect(created.results).toHaveLength(2)
    expect(await backupsApi.test({ target: 'webdav', webdav: { url: 'https://dav.example', password: 'secret' } })).toEqual({ ok: true, message: '连接成功' })
    expect(fetch.mock.calls.map(call => [call[0], call[1].method, call[1].body])).toEqual([
      ['/web/api/backups', 'POST', '{}'], ['/web/api/backups/test', 'POST', '{"target":"webdav","webdav":{"url":"https://dav.example","password":"secret"}}'],
    ])
  })
  it('远端删除与导出路径包含目标', async () => {
    const fetch = vi.fn().mockResolvedValueOnce(new Response(null, { status: 204 })).mockResolvedValueOnce(response({ url: '/dl', expiresAt: 1000, encrypted: false, filename: 'file' })); vi.stubGlobal('fetch', fetch)
    await backupsApi.remove('s3', 'backup name.lxscbak'); await backupsApi.export('s3', 'backup name.lxscbak', '')
    expect(fetch.mock.calls.map(call => call[0])).toEqual(['/web/api/backups/s3/backup%20name.lxscbak', '/web/api/backups/s3/backup%20name.lxscbak/export'])
  })
  it('列表、设置、手动创建与删除使用规定路径和最小请求体', async () => {
    const fetch = vi.fn().mockImplementation(() => Promise.resolve(response({}))); vi.stubGlobal('fetch', fetch)
    await backupsApi.list(); await backupsApi.settings({ auto: false }); await backupsApi.create(); await backupsApi.remove('webdav', 'lxsc-20261215-040000-auto.lxscbak')
    expect(fetch.mock.calls.map(call => [call[0], call[1].method, call[1].body])).toEqual([
      ['/web/api/backups', 'GET', undefined], ['/web/api/backups/settings', 'PUT', '{"auto":false}'], ['/web/api/backups', 'POST', '{}'], ['/web/api/backups/webdav/lxsc-20261215-040000-auto.lxscbak', 'DELETE', '{}'],
    ])
  })
  it('未加密导出省略口令，加密导出保留原始口令且只取下载地址', async () => {
    const exported = { url: '/web/api/backups/downloads/一次性令牌', expiresAt: 1000, encrypted: true, filename: '测试.lxscbak' }
    const fetch = vi.fn().mockImplementation(() => Promise.resolve(response(exported))); vi.stubGlobal('fetch', fetch)
    await backupsApi.export('webdav', '测试.lxscbak', ''); expect(await backupsApi.export('webdav', '测试.lxscbak', ' 12345678 ')).toEqual(exported)
    await backupsApi.exportLive(''); expect(await backupsApi.exportLive(' 12345678 ')).toEqual(exported)
    expect(fetch.mock.calls[0]?.[0]).toBe('/web/api/backups/webdav/%E6%B5%8B%E8%AF%95.lxscbak/export')
    expect(fetch.mock.calls[2]?.[0]).toBe('/web/api/backups/export')
    expect(fetch.mock.calls[3]?.[0]).toBe('/web/api/backups/export')
    expect(fetch.mock.calls.map(call => call[1].body)).toEqual(['{}', '{"passphrase":" 12345678 "}', '{}', '{"passphrase":" 12345678 "}'])
    expect(fetch).toHaveBeenCalledTimes(4)
  })
  it('上传直接发送原始 Blob，明确使用八位字节流而非 multipart', async () => {
    const file = new Blob(['备份']); const fetch = vi.fn().mockResolvedValue(response({ uploadId: '上传令牌', encrypted: true, size: file.size })); vi.stubGlobal('fetch', fetch)
    expect(await backupsApi.upload(file)).toMatchObject({ encrypted: true })
    expect(fetch).toHaveBeenCalledWith('/web/api/backups/restore/upload', expect.objectContaining({ method: 'POST', body: file, headers: { Accept: 'application/json', 'Content-Type': 'application/octet-stream' } }))
  })
  it('两种来源的预检、取消及确认使用一次性令牌', async () => {
    const fetch = vi.fn().mockImplementation(() => Promise.resolve(response({}))); vi.stubGlobal('fetch', fetch)
    await backupsApi.prepare({ target: 'webdav', backup: '备份名' }); await backupsApi.prepare({ uploadId: '上传令牌', passphrase: '备份口令' })
    fetch.mockResolvedValueOnce(new Response(null, { status: 204 })); await backupsApi.cancel('a/b', true)
    fetch.mockResolvedValueOnce(response({ restarting: true }, 202)); expect(await backupsApi.confirm('预检令牌')).toEqual({ restarting: true })
    expect(fetch.mock.calls[0]?.[1].body).toBe('{"target":"webdav","backup":"备份名"}'); expect(fetch.mock.calls[1]?.[1].body).toBe('{"uploadId":"上传令牌","passphrase":"备份口令"}')
    expect(fetch.mock.calls[2]).toEqual(['/web/api/backups/restore/plans/a%2Fb', expect.objectContaining({ method: 'DELETE', keepalive: true })])
    expect(fetch.mock.calls[3]).toEqual(['/web/api/backups/restore/confirm', expect.objectContaining({ method: 'POST', body: '{"token":"预检令牌"}' })])
  })
  it.each(['busy', 'key_mismatch', 'unsupported_version', 'invalid_backup', 'not_found', 'bad_passphrase'])('原样保留错误码 %s 及服务端中文原因', async code => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(response({ error: { code, message: '服务端具体原因' } }, 400)))
    await expect(backupsApi.prepare({ uploadId: '上传令牌' })).rejects.toMatchObject({ code, message: '服务端具体原因' })
  })
})
