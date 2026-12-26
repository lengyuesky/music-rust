import type { ErrorDetail, IndexView, Page, Plugin, SearchLine } from './types'

const fallbackMessages: Record<string, string> = {
  unauthorized: '登录状态已失效，请重新登录', wrong_credentials: '用户名或口令不正确', forbidden: '没有权限执行此操作',
  conflict: '内容已被其他请求修改，请刷新后重试', not_found: '请求的内容不存在', rate_limited: '请求过于频繁，请稍后重试',
  busy: '服务繁忙，请稍后重试', unavailable: '服务暂不可用', upstream: '上游服务未能返回有效结果', timeout: '请求超时，请稍后重试',
  limit_exceeded: '内容超过允许的大小或数量', bad_request: '请检查提交的内容', internal: '服务器处理失败',
}
export class ApiError extends Error {
  readonly code: string
  readonly status: number
  readonly retryAfterMs: number
  readonly retryAt: number
  readonly reason?: string
  constructor(detail: ErrorDetail, status = 0, now = Date.now()) {
    super(detail.message || fallbackMessages[detail.code] || '请求失败，请稍后重试')
    this.name = 'ApiError'; this.code = detail.code; this.status = status
    this.retryAfterMs = Number.isFinite(detail.retryAfterMs) ? Math.max(0, detail.retryAfterMs ?? 0) : 0
    // 倒计时显示按间隔刷新。没有等待要求时，上一帧的时间也应允许立即重试。
    this.retryAt = this.retryAfterMs > 0 ? now + this.retryAfterMs : 0
    this.reason = detail.reason
  }
}
export function isRecord(value: unknown): value is Record<string, unknown> { return typeof value === 'object' && value !== null && !Array.isArray(value) }
export function errorDetail(value: unknown): ErrorDetail | null {
  if (!isRecord(value) || typeof value.code !== 'string') return null
  const retry = typeof value.retryAfterMs === 'number' && Number.isFinite(value.retryAfterMs) ? Math.max(0, value.retryAfterMs) : undefined
  return { code: value.code, message: typeof value.message === 'string' ? value.message : (fallbackMessages[value.code] ?? '请求失败'), retryAfterMs: retry, reason: typeof value.reason === 'string' ? value.reason : undefined }
}
export function parseApiError(payload: unknown, status: number, retryHeader: string | null = null, now = Date.now()): ApiError {
  const detail = isRecord(payload) ? errorDetail(payload.error) : null
  const result = detail ?? { code: status === 401 ? 'unauthorized' : 'invalid_response', message: status === 401 ? fallbackMessages.unauthorized! : `服务器返回了无法解析的响应（HTTP ${status}）` }
  if (!result.retryAfterMs && retryHeader) {
    const seconds = Number(retryHeader)
    const duration = Number.isFinite(seconds) ? seconds * 1000 : Date.parse(retryHeader) - now
    if (Number.isFinite(duration) && duration > 0) result.retryAfterMs = duration
  }
  return new ApiError(result, status, now)
}
export function asApiError(error: unknown): ApiError {
  if (error instanceof ApiError) return error
  if (error instanceof Error && error.name === 'AbortError') return new ApiError({ code: 'cancelled', message: '请求已取消' })
  if (error instanceof DOMException) return new ApiError({ code: error.name === 'NotAllowedError' ? 'autoplay_blocked' : 'browser_error', message: error.name === 'NotAllowedError' ? '浏览器阻止自动播放，请点击播放按钮继续' : error.name === 'NotSupportedError' ? '浏览器无法播放此音频，请尝试切换音质或查看播放诊断' : '浏览器未能完成此操作，请检查权限后重试' })
  return new ApiError({ code: 'network', message: error instanceof TypeError ? '网络连接失败，请检查连接后重试' : error instanceof Error ? error.message : '操作失败，请稍后重试' })
}
let onUnauthorized: (() => void) | null = null
let authEpoch = 0
export function invalidateApiRequests(): void { authEpoch++ }
export function setUnauthorizedHandler(handler: () => void): void { onUnauthorized = handler }
export interface ApiOptions { method?: 'GET' | 'HEAD' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'; body?: unknown; raw?: Blob; contentType?: string; signal?: AbortSignal; keepalive?: boolean }
async function send(path: string, options: ApiOptions = {}, accept = 'application/json'): Promise<Response> {
  if (!path.startsWith('/') || path.startsWith('//')) throw new ApiError({ code: 'bad_request', message: '接口路径必须为同源相对路径' })
  const method = options.method ?? 'GET'
  const token = authEpoch
  const read = method === 'GET' || method === 'HEAD'
  const headers: Record<string, string> = { Accept: accept }
  if (!read) headers['Content-Type'] = options.raw ? (options.contentType ?? 'application/gzip') : 'application/json'
  let response: Response
  try {
    response = await fetch(`/web/api${path}`, { method, credentials: 'same-origin', cache: 'no-store', headers, body: options.raw ?? (read ? undefined : JSON.stringify(options.body ?? {})), signal: options.signal, keepalive: options.keepalive })
  } catch (error) { throw asApiError(error) }
  if (!response.ok) {
    let payload: unknown = null
    try { payload = await response.json() } catch { /* 非 JSON 拒绝也转换为中文提示。 */ }
    const error = parseApiError(payload, response.status, response.headers.get('Retry-After'))
    if (token === authEpoch && response.status === 401 && error.code !== 'wrong_credentials') onUnauthorized?.()
    throw error
  }
  return response
}
export async function api<T>(path: string, options: ApiOptions = {}): Promise<T> {
  const response = await send(path, options)
  if (response.status === 204 || options.method === 'HEAD') return undefined as T
  try { return await response.json() as T } catch { throw new ApiError({ code: 'invalid_response', message: '服务器没有返回有效的 JSON 数据' }) }
}
export function fetchPluginIndex(indexUrl = ''): Promise<IndexView> {
  const url = indexUrl.trim()
  return api<IndexView>(url ? `/plugins/index?${new URLSearchParams({ url })}` : '/plugins/index')
}
export async function upgradeIndexPlugin(request: { indexUrl: string; id: string; version: string; expectedVersion: string }): Promise<Plugin> {
  const { plugin } = await api<{ plugin: Plugin }>('/plugins/install/index', {
    method: 'POST', body: { ...request, upgrade: true },
  })
  if (plugin.id !== request.id || plugin.version !== request.version) {
    throw new ApiError({ code: 'conflict', message: '插件版本已变化，请刷新后检查' })
  }
  return plugin
}
export async function* parseNdjson<T>(stream: ReadableStream<Uint8Array>, signal?: AbortSignal): AsyncGenerator<SearchLine<T>> {
  const reader = stream.getReader()
  const decoder = new TextDecoder('utf-8', { fatal: true })
  let buffer = ''
  function parse(line: string): SearchLine<T> {
    let value: unknown
    try { value = JSON.parse(line) } catch { throw new ApiError({ code: 'invalid_response', message: '搜索流包含无效的 JSON 行' }) }
    if (!isRecord(value) || typeof value.platform !== 'string' || !Array.isArray(value.items) || (value.error !== null && !errorDetail(value.error))) {
      throw new ApiError({ code: 'invalid_response', message: '搜索流响应格式不符合接口契约' })
    }
    return { platform: value.platform, items: value.items as T[], error: errorDetail(value.error) }
  }
  const abort = () => { void reader.cancel().catch(() => undefined) }
  signal?.addEventListener('abort', abort, { once: true })
  try {
    while (true) {
      if (signal?.aborted) throw new DOMException('请求已取消', 'AbortError')
      const { value, done } = await reader.read()
      let decoded: string
      try { decoded = decoder.decode(value, { stream: !done }) } catch { throw new ApiError({ code: 'invalid_response', message: '搜索流包含无效的 UTF-8 数据' }) }
      buffer += decoded
      let newline: number
      while ((newline = buffer.indexOf('\n')) >= 0) {
        if (signal?.aborted) throw new DOMException('请求已取消', 'AbortError')
        if (newline > 32 * 1024 * 1024) throw new ApiError({ code: 'limit_exceeded', message: '搜索流单行过大，已停止读取' })
        const line = buffer.slice(0, newline).trim(); buffer = buffer.slice(newline + 1)
        if (line) yield parse(line)
      }
      if (buffer.length > 32 * 1024 * 1024) throw new ApiError({ code: 'limit_exceeded', message: '搜索流单行过大，已停止读取' })
      if (done) { if (buffer.trim()) yield parse(buffer.trim()); break }
    }
  } catch (error) { throw asApiError(error) } finally {
    signal?.removeEventListener('abort', abort)
    await reader.cancel().catch(() => undefined); reader.releaseLock()
  }
}
export async function searchStream<T>(kind: 'tracks' | 'artists' | 'albums', body: { query: string; platforms?: string[]; page: number; limit: number }, onLine: (line: SearchLine<T>) => void, signal?: AbortSignal): Promise<void> {
  const response = await send(`/catalog/search/${kind}`, { method: 'POST', body: { ...body, stream: true }, signal }, 'application/x-ndjson')
  if (!response.body || !response.headers.get('Content-Type')?.includes('application/x-ndjson')) throw new ApiError({ code: 'invalid_response', message: '服务器未返回 NDJSON 搜索流' })
  for await (const line of parseNdjson<T>(response.body, signal)) onLine(line)
}
export async function allPages<T>(path: string, signal?: AbortSignal): Promise<T[]> {
  const result: T[] = []
  for (let page = 1; page <= 1000; page++) {
    const response = await api<Page<T>>(`${path}${path.includes('?') ? '&' : '?'}page=${page}&limit=200`, { signal })
    result.push(...response.items)
    if (!response.hasMore) return result
  }
  throw new ApiError({ code: 'limit_exceeded', message: '列表页数超出安全限制' })
}
