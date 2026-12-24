// 由 build.mjs 注入确定性版本与共享静态白名单；不缓存导航或任何用户数据。
const CACHE_VERSION = "lxsc-shell-d5b128d7adf1"
const SHELL_POLICY = {"assetPathPattern":"^/web/assets/[A-Za-z0-9_.-]+-[A-Za-z0-9_-]{6,}\\.[A-Za-z0-9]+$","fixedPaths":["/web/favicon.svg","/web/manifest.webmanifest"]}
const hashedAssetPath = new RegExp(SHELL_POLICY.assetPathPattern)

self.addEventListener('install', event => { event.waitUntil(self.skipWaiting()) })
self.addEventListener('activate', event => {
  event.waitUntil((async () => {
    const keys = await caches.keys()
    await Promise.all(keys.filter(key => key.startsWith('lxsc-shell-') && key !== CACHE_VERSION).map(key => caches.delete(key)))
    await self.clients.claim()
  })())
})

async function fetchAndCache(request, cache) {
  const response = await fetch(request)
  if (response.ok && response.type === 'basic') {
    try { await cache.put(request, response.clone()) } catch { /* 配额不足不应阻断静态资源加载。 */ }
  }
  return response
}

self.addEventListener('fetch', event => {
  const request = event.request
  const url = new URL(request.url)
  if (request.method !== 'GET' || url.origin !== self.location.origin || request.headers.has('Range')) return
  if (url.search) return
  if (url.pathname.startsWith('/web/api/') || url.pathname === '/web/sw.js') return
  const hashed = hashedAssetPath.test(url.pathname)
  if (!hashed && !SHELL_POLICY.fixedPaths.includes(url.pathname)) return

  event.respondWith((async () => {
    let cache
    try { cache = await caches.open(CACHE_VERSION) } catch { return fetch(request) }
    if (hashed) {
      const cached = await cache.match(request)
      return cached || fetchAndCache(request, cache)
    }
    // 非哈希资源优先使用最新网络响应，仅在离线时退回已缓存的版本。
    try { return await fetchAndCache(request, cache) }
    catch (error) { const cached = await cache.match(request); if (cached) return cached; throw error }
  })())
})
