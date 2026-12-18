import { afterEach, describe, expect, it, vi } from 'vitest'
import { isCacheableShellPath, registerPwaServiceWorker } from '../src/utils/pwa'
import shellPolicy from '../src/utils/pwa-shell.json'
import workerTemplate from '../service-worker.js?raw'

const allowed = ['/web/assets/index-Abc123.js', '/web/assets/index-Abc_123-.css', '/web/favicon.svg', '/web/manifest.webmanifest']
const queriedShellPaths = ['/web/favicon.svg?v=1', '/web/manifest.webmanifest?v=1', '/web/assets/index-Abc123.js?v=1']
const rejected = [...queriedShellPaths, '/web/api/stream/1', '/web/api/auth/login', '/web/api/cover?trackId=1', '/web/sw.js', '/web/', '/web/index.html', '/web/assets/x.js?foo=1', '/web/assets/index-Abc123.js?foo=1', '/web/assets/plain.js', '/web/assets/nested/index-Abc123.js', '/web/cover/1', '/favicon.svg']
afterEach(() => { vi.unstubAllGlobals(); vi.unstubAllEnvs(); vi.restoreAllMocks() })

describe('PWA 静态路径白名单', () => {
  it.each(allowed)('放行 %s', path => { expect(isCacheableShellPath(path)).toBe(true) })
  it.each(rejected)('拒绝 %s', path => {
    const url = new URL(path, 'https://music.test')
    expect(isCacheableShellPath(url.pathname, url.search)).toBe(false)
    expect(isCacheableShellPath(path)).toBe(false)
  })
  it.each(queriedShellPaths)('即使命中静态白名单也拒绝查询串：%s', path => {
    const url = new URL(path, 'https://music.test')
    expect(isCacheableShellPath(url.pathname, url.search)).toBe(false)
  })
})

interface WorkerEvent { request: Request; respondWith: ReturnType<typeof vi.fn>; waitUntil: ReturnType<typeof vi.fn> }
function worker(response = new Response('shell')) {
  Object.defineProperty(response, 'type', { value: 'basic', configurable: true })
  const cache = { match: vi.fn().mockResolvedValue(undefined), put: vi.fn().mockResolvedValue(undefined) }
  const caches = { open: vi.fn().mockResolvedValue(cache), keys: vi.fn().mockResolvedValue(['other-app', 'lxsc-shell-old', 'lxsc-shell-test']), delete: vi.fn().mockResolvedValue(true) }
  const fetch = vi.fn().mockResolvedValue(response)
  const handlers: Record<string, (event: WorkerEvent) => void> = {}
  const self = { location: { origin: 'https://music.test' }, addEventListener: (name: string, listener: (event: WorkerEvent) => void) => { handlers[name] = listener }, skipWaiting: vi.fn().mockResolvedValue(undefined), clients: { claim: vi.fn().mockResolvedValue(undefined) } }
  const source = workerTemplate.replace('__CACHE_VERSION__', JSON.stringify('lxsc-shell-test')).replace('__SHELL_POLICY__', JSON.stringify(shellPolicy))
  new Function('self', 'caches', 'fetch', source)(self, caches, fetch)
  function dispatch(path: string, init: RequestInit = {}): WorkerEvent {
    const event = { request: new Request(new URL(path, self.location.origin), init), respondWith: vi.fn(), waitUntil: vi.fn() }
    handlers.fetch!(event)
    return event
  }
  async function result(event: WorkerEvent): Promise<Response> { return await event.respondWith.mock.calls[0]?.[0] as Response }
  return { cache, caches, fetch, self, handlers, dispatch, result, response }
}

describe('生成的 Service Worker 安全边界', () => {
  it.each(rejected)('完全不接管 %s', path => {
    const sw = worker(); const event = sw.dispatch(path)
    expect(event.respondWith).not.toHaveBeenCalled(); expect(sw.caches.open).not.toHaveBeenCalled(); expect(sw.fetch).not.toHaveBeenCalled()
  })
  it.each(['POST', 'PUT', 'PATCH', 'DELETE', 'HEAD'])('完全不接管 %s 请求', method => {
    const sw = worker(); const event = sw.dispatch('/web/assets/index-Abc123.js', { method })
    expect(event.respondWith).not.toHaveBeenCalled()
  })
  it('跨源与 Range 请求直接放行，即使路径命中静态白名单', () => {
    const sw = worker()
    expect(sw.dispatch('https://other.test/web/favicon.svg').respondWith).not.toHaveBeenCalled()
    expect(sw.dispatch('/web/assets/index-Abc123.js', { headers: { Range: 'bytes=0-100' } }).respondWith).not.toHaveBeenCalled()
    expect(sw.dispatch('/web/favicon.svg', { headers: { Range: 'bytes=0-' } }).respondWith).not.toHaveBeenCalled()
  })
  it.each(allowed)('生成规则与纯函数一致，缓存 %s 的同源成功响应', async path => {
    const sw = worker(); const event = sw.dispatch(path)
    expect(await sw.result(event)).toBe(sw.response)
    expect(sw.caches.open).toHaveBeenCalledWith('lxsc-shell-test'); expect(sw.cache.put).toHaveBeenCalledTimes(1)
  })
  it('哈希资源 cache-first，命中时不访问网络', async () => {
    const sw = worker(); const cached = new Response('cached'); sw.cache.match.mockResolvedValue(cached)
    expect(await sw.result(sw.dispatch('/web/assets/index-Abc123.js'))).toBe(cached)
    expect(sw.fetch).not.toHaveBeenCalled()
  })
  it.each(['/web/favicon.svg', '/web/manifest.webmanifest'])('固定资源 %s 优先网络，离线退回缓存', async path => {
    const sw = worker(); const cached = new Response('cached'); sw.cache.match.mockResolvedValue(cached)
    expect(await sw.result(sw.dispatch(path))).toBe(sw.response)
    sw.fetch.mockRejectedValue(new TypeError('offline'))
    expect(await sw.result(sw.dispatch(path))).toBe(cached)
  })
  it.each([{ status: 500, type: 'basic' }, { status: 200, type: 'cors' }, { status: 200, type: 'opaque' }])('不缓存非成功或非 basic 响应：%j', async ({ status, type }) => {
    const sw = worker(new Response('body', { status })); Object.defineProperty(sw.response, 'type', { value: type })
    await sw.result(sw.dispatch('/web/assets/index-Abc123.js'))
    expect(sw.cache.put).not.toHaveBeenCalled()
  })
  it('Cache API 不可用或写入失败不影响网络资源读取', async () => {
    const sw = worker(); sw.cache.put.mockRejectedValue(new Error('quota'))
    expect(await sw.result(sw.dispatch('/web/assets/index-Abc123.js'))).toBe(sw.response)
    sw.caches.open.mockRejectedValue(new Error('disabled'))
    expect(await sw.result(sw.dispatch('/web/favicon.svg'))).toBe(sw.response)
  })
  it('安装立即接管，激活只清理自身旧版本缓存', async () => {
    const sw = worker(); const event = sw.dispatch('/web/')
    sw.handlers.install!(event); await event.waitUntil.mock.calls[0]?.[0]
    expect(sw.self.skipWaiting).toHaveBeenCalledOnce()
    event.waitUntil.mockClear(); sw.handlers.activate!(event); await event.waitUntil.mock.calls[0]?.[0]
    expect(sw.caches.delete).toHaveBeenCalledExactlyOnceWith('lxsc-shell-old'); expect(sw.self.clients.claim).toHaveBeenCalledOnce()
  })
})

describe('受控 PWA 注册', () => {
  it('开发环境不注册', () => {
    vi.stubEnv('PROD', false)
    const register = vi.fn(); vi.stubGlobal('window', { addEventListener: vi.fn() }); vi.stubGlobal('navigator', { serviceWorker: { register } })
    registerPwaServiceWorker(); expect(register).not.toHaveBeenCalled()
  })
  it('无 window 或不支持 Service Worker 时安全返回', () => {
    vi.stubEnv('PROD', true); vi.stubGlobal('window', undefined); expect(registerPwaServiceWorker).not.toThrow()
    vi.stubGlobal('window', { addEventListener: vi.fn() }); vi.stubGlobal('navigator', {}); expect(registerPwaServiceWorker).not.toThrow()
  })
  it('生产环境等待 load 后使用固定 scope 注册，失败静默降级', async () => {
    vi.stubEnv('PROD', true)
    const register = vi.fn().mockRejectedValue(new Error('unavailable')); const addEventListener = vi.fn()
    vi.stubGlobal('window', { addEventListener }); vi.stubGlobal('navigator', { serviceWorker: { register } }); vi.stubGlobal('document', { readyState: 'loading' })
    registerPwaServiceWorker(); expect(register).not.toHaveBeenCalled()
    expect(addEventListener).toHaveBeenCalledWith('load', expect.any(Function), { once: true })
    addEventListener.mock.calls[0]?.[1](); await Promise.resolve(); await Promise.resolve()
    expect(register).toHaveBeenCalledWith('/web/sw.js', { scope: '/web/', updateViaCache: 'none' })
  })
  it('页面已 load 时立即异步注册', () => {
    vi.stubEnv('PROD', true)
    const register = vi.fn().mockResolvedValue(undefined)
    vi.stubGlobal('window', { addEventListener: vi.fn() }); vi.stubGlobal('navigator', { serviceWorker: { register } }); vi.stubGlobal('document', { readyState: 'complete' })
    registerPwaServiceWorker(); expect(register).toHaveBeenCalledOnce()
  })
})
