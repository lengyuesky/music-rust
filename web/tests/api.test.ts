import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, api, asApiError, fetchPluginIndex, invalidateApiRequests, parseApiError, parseNdjson, searchStream, setUnauthorizedHandler, upgradeIndexPlugin } from '../src/api'

const json = (value: unknown, status = 200, headers: Record<string, string> = {}) => new Response(JSON.stringify(value), { status, headers: { 'Content-Type': 'application/json', ...headers } })
afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); setUnauthorizedHandler(() => undefined) })

describe('统一 API 错误与限频', () => {
  it('索引离线但没有限频时无需等待下一次计时刷新即可重新检查', () => {
    expect(parseApiError({ error: { code: 'upstream' } }, 502, null, 1025).retryAt).toBe(0)
  })
  it('保留机器错误、中文消息、理由与精确重试时间', () => {
    const error = parseApiError({ error: { code: 'rate_limited', message: '认证尝试过多', retryAfterMs: 12501, reason: '账号预算' } }, 429, '13', 1000)
    expect(error).toBeInstanceOf(ApiError); expect(error.message).toBe('认证尝试过多'); expect(error.retryAt).toBe(13501); expect(Math.ceil((error.retryAt - 1000) / 1000)).toBe(13); expect(error.reason).toBe('账号预算')
  })
  it('无毫秒字段时解析 Retry-After 秒与日期', () => {
    expect(parseApiError({ error: { code: 'busy', message: '繁忙' } }, 503, '2', 0).retryAt).toBe(2000)
    expect(parseApiError({ error: { code: 'busy', message: '繁忙' } }, 503, 'Thu, 01 Jan 1970 00:00:04 GMT', 1000).retryAfterMs).toBe(3000)
  })
  it('拒绝负值或非有限重试时间并提供格式失败提示', () => {
    expect(parseApiError({ error: { code: 'busy', retryAfterMs: -20 } }, 503).retryAfterMs).toBe(0)
    expect(parseApiError({ error: { code: 'busy', retryAfterMs: Number.NaN } }, 503).retryAfterMs).toBe(0)
    expect(parseApiError('不是 JSON', 502).message).toContain('HTTP 502')
  })
  it('所有请求使用同源 Cookie，DELETE 仍发送 JSON 请求头', async () => {
    const fetch = vi.fn().mockResolvedValue(json({ ok: true })); vi.stubGlobal('fetch', fetch)
    await api('/users/2', { method: 'DELETE' })
    expect(fetch).toHaveBeenCalledWith('/web/api/users/2', expect.objectContaining({ credentials: 'same-origin', cache: 'no-store', method: 'DELETE', body: '{}', headers: expect.objectContaining({ 'Content-Type': 'application/json' }) }))
  })
  it('插件上传直接提交二进制而非 multipart，204 不尝试解析 JSON', async () => {
    const file = new Blob(['包内容'], { type: 'application/gzip' }); const fetch = vi.fn().mockResolvedValue(new Response(null, { status: 204 })); vi.stubGlobal('fetch', fetch)
    expect(await api('/plugins/install/upload/preview', { method: 'POST', raw: file })).toBeUndefined()
    expect(fetch.mock.calls[0]?.[1]).toMatchObject({ body: file, headers: { 'Content-Type': 'application/gzip' } })
  })
  it('401 会话失效触发登录跳转，错误登录凭据不会递归跳转', async () => {
    const callback = vi.fn(); setUnauthorizedHandler(callback)
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(json({ error: { code: 'unauthorized', message: '未登录' } }, 401)).mockResolvedValueOnce(json({ error: { code: 'wrong_credentials', message: '凭据错误' } }, 401)))
    await expect(api('/auth/me')).rejects.toMatchObject({ code: 'unauthorized' }); expect(callback).toHaveBeenCalledTimes(1)
    await expect(api('/auth/login', { method: 'POST' })).rejects.toMatchObject({ code: 'wrong_credentials' }); expect(callback).toHaveBeenCalledTimes(1)
  })
  it('会话代次变更后旧请求的 401 不会踢出新会话', async () => {
    let resolve: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(done => { resolve = done })))
    const callback = vi.fn(); setUnauthorizedHandler(callback)
    const pending = api('/auth/me')
    invalidateApiRequests()
    resolve(json({ error: { code: 'unauthorized', message: '旧会话过期' } }, 401))
    await expect(pending).rejects.toMatchObject({ code: 'unauthorized' })
    expect(callback).not.toHaveBeenCalled()
  })
  it('阻止把凭据发送到外部 URL', async () => { const fetch = vi.fn(); vi.stubGlobal('fetch', fetch); await expect(api('//evil.invalid/path')).rejects.toMatchObject({ code: 'bad_request' }); expect(fetch).not.toHaveBeenCalled() })
  it('默认索引由宿主选择，自定义索引仅传入完整 URL', async () => {
    const fetch = vi.fn().mockImplementation(async () => json({ plugins: [] }))
    vi.stubGlobal('fetch', fetch)
    const url = 'https://plugins.invalid/index.json?a=1&b=x+y'
    await fetchPluginIndex()
    await fetchPluginIndex('  ')
    await fetchPluginIndex(`  ${url}  `)
    expect(fetch.mock.calls.map(call => call[0])).toEqual([
      '/web/api/plugins/index',
      '/web/api/plugins/index',
      `/web/api/plugins/index?url=${encodeURIComponent(url)}`,
    ])
  })
  it('索引升级提交当前版本，返回版本与目标不一致时要求重新检查', async () => {
    const request = { indexUrl: 'https://plugins.invalid/index.json', id: 'musicsdk', version: '1.10.0', expectedVersion: '1.9.0' }
    const plugin = { id: request.id, version: request.version }
    const fetch = vi.fn().mockResolvedValueOnce(json({ plugin })).mockResolvedValueOnce(json({ plugin: { ...plugin, version: '1.11.0' } }))
    vi.stubGlobal('fetch', fetch)
    expect(await upgradeIndexPlugin(request)).toEqual(plugin)
    expect(fetch.mock.calls[0]?.[0]).toBe('/web/api/plugins/install/index')
    expect(JSON.parse(fetch.mock.calls[0]?.[1].body)).toEqual({ ...request, upgrade: true })
    await expect(upgradeIndexPlugin(request)).rejects.toMatchObject({ code: 'conflict' })
  })
  it('HEAD 不提交正文，成功也不要求 JSON 正文', async () => {
    const fetch = vi.fn().mockResolvedValue(new Response(null)); vi.stubGlobal('fetch', fetch)
    expect(await api('/stream/tr-aa-one', { method: 'HEAD' })).toBeUndefined()
    expect(fetch.mock.calls[0]?.[1]).toMatchObject({ method: 'HEAD', body: undefined, headers: { Accept: 'application/json' } })
    expect(fetch.mock.calls[0]?.[1].headers).not.toHaveProperty('Content-Type')
  })
  it('原生浏览器异常不把英文系统消息直接作为界面提示', () => {
    expect(asApiError(new DOMException('The element has no supported sources', 'NotSupportedError')).message).toBe('浏览器无法播放此音频，请尝试切换音质或查看播放诊断')
    expect(asApiError(new DOMException('User gesture is required', 'NotAllowedError')).code).toBe('autoplay_blocked')
  })
  it('网络与取消统一为可识别错误', () => { expect(asApiError(new TypeError('失败')).message).toContain('网络'); expect(asApiError(new DOMException('取消', 'AbortError')).code).toBe('cancelled') })
})

function chunks(bytes: Uint8Array, widths: number[]): ReadableStream<Uint8Array> {
  return new ReadableStream({ start(controller) { let at = 0; for (const width of widths) { controller.enqueue(bytes.slice(at, at + width)); at += width }; if (at < bytes.length) controller.enqueue(bytes.slice(at)); controller.close() } })
}
describe('流式 NDJSON 搜索', () => {
  it('跨字节 UTF-8、跨网络 chunk、CRLF、空行与无尾换行均正常增量解析', async () => {
    const raw = '﻿{"platform":"甲","items":[{"name":"中文歌曲"}],"error":null}\r\n\n{"platform":"乙","items":[],"error":{"code":"rate_limited","message":"请稍后","retryAfterMs":1000}}'
    const stream = chunks(new TextEncoder().encode(raw), [1, 1, 1, 2, 4, 9, 3, 1, 5])
    const lines = []; for await (const line of parseNdjson<{ name: string }>(stream)) lines.push(line)
    expect(lines).toHaveLength(2); expect(lines[0]?.items[0]?.name).toBe('中文歌曲'); expect(lines[1]?.error?.retryAfterMs).toBe(1000)
  })
  it('同一 chunk 内多个平台保留到达顺序与成功空页', async () => {
    const raw = '{"platform":"bb","items":[],"error":null}\n{"platform":"aa","items":[],"error":null}\n'
    const values = []; for await (const line of parseNdjson(chunks(new TextEncoder().encode(raw), []))) values.push(line.platform)
    expect(values).toEqual(['bb', 'aa'])
  })
  it('格式错误和数组信封明确报错，而非伪装成功空结果', async () => {
    for (const raw of ['[]\n', '{坏数据}\n', '{"platform":"a","items":{},"error":null}\n']) {
      const work = async () => { for await (const _line of parseNdjson(chunks(new TextEncoder().encode(raw), []))) { /* 读取完整流。 */ } }
      await expect(work()).rejects.toMatchObject({ code: 'invalid_response' })
    }
  })
  it('取消会关闭读取并返回 cancelled', async () => {
    const controller = new AbortController(); controller.abort()
    const work = async () => { for await (const _line of parseNdjson(chunks(new Uint8Array(), []), controller.signal)) { /* 不应读取。 */ } }
    await expect(work()).rejects.toMatchObject({ code: 'cancelled' })
  })
  it('无效 UTF-8 明确返回格式错误而不是网络错误', async () => {
    const work = async () => { for await (const _line of parseNdjson(chunks(new Uint8Array([0xff, 0x0a]), []))) { /* 读取完整流。 */ } }
    await expect(work()).rejects.toMatchObject({ code: 'invalid_response', message: '搜索流包含无效的 UTF-8 数据' })
  })
  it('超长完整行即使已经有换行也会拒绝', async () => {
    const raw = `{"platform":"a","items":[],"error":null,"ignored":"${'a'.repeat(32 * 1024 * 1024)}"}\n`
    const work = async () => { for await (const _line of parseNdjson(chunks(new TextEncoder().encode(raw), []))) { /* 超长行不可解析。 */ } }
    await expect(work()).rejects.toMatchObject({ code: 'limit_exceeded' })
  })
  it('逐行回调中取消，不继续发出同一 chunk 的其他平台', async () => {
    const controller = new AbortController()
    const raw = '{"platform":"a","items":[],"error":null}\n{"platform":"b","items":[],"error":null}\n'
    const values: string[] = []
    const work = async () => { for await (const line of parseNdjson(chunks(new TextEncoder().encode(raw), []), controller.signal)) { values.push(line.platform); controller.abort() } }
    await expect(work()).rejects.toMatchObject({ code: 'cancelled' })
    expect(values).toEqual(['a'])
  })
  it('真实客户端提交必填字段和 stream:true，逐平台回调', async () => {
    const raw = '{"platform":"aa","items":[{"name":"结果"}],"error":null}\n'
    const fetch = vi.fn().mockResolvedValue(new Response(chunks(new TextEncoder().encode(raw), [5, 7]), { headers: { 'Content-Type': 'application/x-ndjson' } })); vi.stubGlobal('fetch', fetch)
    const callback = vi.fn(); await searchStream('tracks', { query: '歌', platforms: ['aa'], page: 1, limit: 0 }, callback)
    expect(fetch.mock.calls[0]?.[0]).toBe('/web/api/catalog/search/tracks'); expect(JSON.parse(fetch.mock.calls[0]?.[1].body)).toEqual({ query: '歌', platforms: ['aa'], page: 1, limit: 0, stream: true }); expect(callback).toHaveBeenCalledTimes(1)
  })
})
