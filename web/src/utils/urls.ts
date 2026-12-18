import type { CoverTarget, Quality, Service } from '../types'
export function coverTier(displaySize: number): 48 | 96 | 300 { return displaySize <= 48 ? 48 : displaySize <= 120 ? 96 : 300 }
export function coverUrl(target: CoverTarget, size = 300): string { return `/web/api/cover?${new URLSearchParams({ target: JSON.stringify(target), size: String(size) })}` }
export function streamUrl(id: string, quality?: Quality | '', protocol = window.location.protocol): string {
  const query = new URLSearchParams()
  if (protocol === 'https:') query.set('secure', '1')
  if (quality) query.set('quality', quality)
  return `/web/api/stream/${encodeURIComponent(id)}${query.size ? `?${query}` : ''}`
}
export function serviceUrls(origin: string, service: Pick<Service, 'segment' | 'rootMount' | 'rootPaths'>): string[] {
  const base = new URL(origin).origin
  const paths = [`/${encodeURIComponent(service.segment)}`, ...(service.rootMount ? service.rootPaths.filter(path => path.startsWith('/') && !path.startsWith('//')) : [])]
  return [...new Set(paths)].map(path => `${base}${path}`)
}
export function returnTarget(value: unknown): string {
  if (typeof value !== 'string' || !value.startsWith('/') || value.startsWith('//') || value.includes('\\')) return '/discover'
  const target = value.replace(/^\/web(?=\/|$)/, '') || '/discover'
  if (target.startsWith('//') || /^\/login(?:[/?#]|$)/.test(target) || /^\/api(?:[/?#]|$)/.test(target)) return '/discover'
  return target
}
export function safeExternalUrl(value: string | null | undefined): string | null {
  if (!value) return null
  try { const url = new URL(value); return ['http:', 'https:'].includes(url.protocol) && !url.username && !url.password ? url.href : null } catch { return null }
}
export async function copyText(text: string): Promise<void> {
  if (navigator.clipboard && window.isSecureContext) { await navigator.clipboard.writeText(text); return }
  const field = document.createElement('textarea'); field.value = text; field.style.position = 'fixed'; field.style.opacity = '0'
  document.body.append(field); field.select()
  const copied = document.execCommand('copy'); field.remove()
  if (!copied) throw new Error('浏览器不允许自动复制，请手动选中复制')
}
