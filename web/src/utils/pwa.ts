import shellPolicy from './pwa-shell.json'

const hashedAssetPath = new RegExp(shellPolicy.assetPathPattern)
export function isCacheableShellPath(pathname: string, search = ''): boolean {
  if (search || pathname.startsWith('/web/api/') || pathname === '/web/sw.js') return false
  return shellPolicy.fixedPaths.includes(pathname) || hashedAssetPath.test(pathname)
}

export function registerPwaServiceWorker(): void {
  if (!import.meta.env.PROD || typeof window === 'undefined' || typeof navigator === 'undefined' || !('serviceWorker' in navigator)) return
  const register = async (): Promise<void> => {
    try { await navigator.serviceWorker.register('/web/sw.js', { scope: '/web/', updateViaCache: 'none' }) }
    catch { /* 安装能力为可选增强，不能影响登录或音乐播放。 */ }
  }
  if (document.readyState === 'complete') void register()
  else window.addEventListener('load', () => { void register() }, { once: true })
}
