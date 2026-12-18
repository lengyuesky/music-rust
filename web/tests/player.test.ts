import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Queue, Track } from '../src/types'

class MockAudio extends EventTarget {
  static current: MockAudio
  static stall = false
  paused = true
  ended = false
  duration = 180
  volume = 1
  muted = false
  preload = ''
  private position = 0
  private attributes = new Map<string, string>()
  private pending: { resolve: () => void; reject: (error: Error) => void } | null = null
  constructor() { super(); MockAudio.current = this }
  get src(): string { return this.attributes.get('src') || '' }
  set src(value: string) { this.attributes.set('src', value) }
  get currentTime(): number { return this.position }
  set currentTime(value: number) {
    this.dispatchEvent(new Event('seeking'))
    this.position = value
    this.dispatchEvent(new Event('seeked'))
  }
  getAttribute(name: string): string | null { return this.attributes.get(name) ?? null }
  removeAttribute(name: string): void { this.attributes.delete(name) }
  load(): void {
    this.pending?.reject(new DOMException('切换音频', 'AbortError'))
    this.pending = null
    this.paused = true
    this.ended = false
    this.position = 0
    if (this.src) this.dispatchEvent(new Event('loadedmetadata'))
  }
  play(): Promise<void> {
    this.paused = false
    this.ended = false
    if (MockAudio.stall) return new Promise((resolve, reject) => { this.pending = { resolve, reject } })
    this.dispatchEvent(new Event('playing'))
    return Promise.resolve()
  }
  pause(): void {
    if (this.paused) return
    this.paused = true
    this.pending?.reject(new DOMException('暂停音频', 'AbortError'))
    this.pending = null
    this.dispatchEvent(new Event('pause'))
  }
  finish(): void { this.paused = true; this.ended = true; this.dispatchEvent(new Event('ended')) }
}
const one: Track = { id: 'tr-aa-one', platform: 'aa', key: 'one', name: '测试曲目一', artists: [{ name: '测试歌手' }], durationMs: 180000 }
const two: Track = { ...one, id: 'tr-aa-two', key: 'two', name: '测试曲目二' }
const three: Track = { ...one, id: 'tr-aa-three', key: 'three', name: '测试曲目三' }
type Request = { path: string; method: string; body: Record<string, unknown> }
const requests: Request[] = []
const response = (value: unknown) => new Response(JSON.stringify(value), { headers: { 'Content-Type': 'application/json' } })
async function flush(): Promise<void> { for (let index = 0; index < 40; index++) await Promise.resolve() }
function reports(event: string): Request[] { return requests.filter(request => request.path.endsWith('/stats/report') && request.body.event === event) }
function latestProgress(): Record<string, number> { return requests.filter(request => request.path.endsWith('/stats/progress')).at(-1)?.body.days as Record<string, number> }

beforeEach(() => {
  vi.resetModules()
  vi.useFakeTimers()
  vi.setSystemTime(Date.parse('2025-06-10T15:59:59Z'))
  requests.length = 0
  MockAudio.stall = false
  vi.stubGlobal('Audio', MockAudio)
  vi.stubGlobal('window', { location: { protocol: 'https:' }, addEventListener: vi.fn() })
  vi.stubGlobal('fetch', vi.fn(async (path: string, options: RequestInit = {}) => {
    requests.push({ path, method: options.method || 'GET', body: typeof options.body === 'string' ? JSON.parse(options.body) as Record<string, unknown> : {} })
    if (path.endsWith('/catalog/tracks')) return response({ items: [one, two, three] })
    return response({})
  }))
})
afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); vi.unstubAllGlobals(); vi.restoreAllMocks() })

describe('路由外单例播放器与实际收听上报', () => {
  it('音量限制在有效范围，静音状态同步到真实播放器', async () => {
    const state = await import('../src/state/player')
    state.setVolume(0.42)
    state.setVolume(Number.NaN)
    state.setVolume(Number.POSITIVE_INFINITY)
    expect(state.player.volume).toBe(0.42)
    expect(MockAudio.current.volume).toBe(0.42)
    state.setVolume(-1)
    expect(MockAudio.current.volume).toBe(0)
    state.setVolume(2)
    expect(state.player.volume).toBe(1)
    expect(MockAudio.current.volume).toBe(1)
    state.setMuted(true)
    expect(state.player.muted).toBe(true)
    expect(MockAudio.current.muted).toBe(true)
    state.setMuted(false)
    expect(MockAudio.current.muted).toBe(false)
  })
  it('普通 HTTP 没有 randomUUID 时仍可生成安全会话键并开始上报', async () => {
    vi.stubGlobal('window', { location: { protocol: 'http:' }, addEventListener: vi.fn() })
    vi.stubGlobal('crypto', { getRandomValues: (value: Uint8Array) => { value.fill(7); return value } })
    const state = await import('../src/state/player')
    await state.playTrack(one)
    await flush()
    expect(MockAudio.current.src).not.toContain('secure=1')
    expect(state.player.playing).toBe(true)
    expect(reports('started')[0]?.body.sessionKey).toBe(`web_${'07'.repeat(16)}`)
  })
  it('暂停、等待与拖动不增加虚假收听，跨北京时间午夜累计毫秒', async () => {
    const state = await import('../src/state/player')
    await state.playTrack(one)
    expect(MockAudio.current.src).toContain('secure=1')
    vi.advanceTimersByTime(2000)
    state.seek(120)
    await state.togglePlay()
    await flush()
    expect(latestProgress()).toEqual({ '2025-06-10': 1000, '2025-06-11': 1000 })
    vi.advanceTimersByTime(10000)
    await state.togglePlay()
    MockAudio.current.dispatchEvent(new Event('waiting'))
    vi.advanceTimersByTime(5000)
    MockAudio.current.dispatchEvent(new Event('seeked'))
    vi.advanceTimersByTime(2000)
    MockAudio.current.dispatchEvent(new Event('playing'))
    vi.advanceTimersByTime(3000)
    await state.togglePlay()
    await flush()
    expect(latestProgress()).toEqual({ '2025-06-10': 1000, '2025-06-11': 4000 })
    expect(reports('started')).toHaveLength(1)
    expect(reports('played')).toHaveLength(0)
  })
  it('恢复队列位置后开始播放，暂停切换音质仍保持暂停及位置', async () => {
    const queue: Queue = { trackIds: [one.id], currentId: one.id, positionMs: 67000, changedAt: Date.now(), changedBy: '测试客户端' }
    vi.stubGlobal('fetch', vi.fn(async (path: string, options: RequestInit = {}) => {
      requests.push({ path, method: options.method || 'GET', body: typeof options.body === 'string' ? JSON.parse(options.body) as Record<string, unknown> : {} })
      return response(path.endsWith('/catalog/tracks') ? { items: [one] } : options.method === 'GET' ? { queue } : {})
    }))
    const state = await import('../src/state/player')
    await state.restoreQueue()
    expect(state.player.position).toBe(67)
    await state.togglePlay()
    expect(MockAudio.current.currentTime).toBe(67)
    await state.togglePlay()
    await state.setQuality('flac')
    expect(MockAudio.current.paused).toBe(true)
    expect(state.player.playing).toBe(false)
    expect(state.player.position).toBe(67)
    expect(MockAudio.current.src).toContain('quality=flac')
    await state.togglePlay()
    expect(MockAudio.current.currentTime).toBe(67)
  })
  it('下一首插入、移除及清空按序保存完整 Queue，移除当前曲目清除旧资源', async () => {
    const state = await import('../src/state/player')
    await state.playAll([one, three])
    await state.enqueue(two, true)
    expect(state.player.trackIds).toEqual([one.id, two.id, three.id])
    await state.togglePlay()
    await state.removeQueue(0)
    expect(state.player.current).toBeNull()
    expect(MockAudio.current.src).toBe('')
    expect(state.player.duration).toBe(0)
    await state.clearQueue()
    await flush()
    const writes = requests.filter(request => request.method === 'PUT' && request.path.endsWith('/library/queue'))
    expect(writes.at(-1)?.body.queue).toMatchObject({ trackIds: [], currentId: null, positionMs: 0, changedBy: '网页播放器' })
    expect(writes.map(request => (request.body.queue as Queue).trackIds)).toContainEqual([one.id, two.id, three.id])
  })
  it('加载中可暂停，主动中断不会变成媒体错误', async () => {
    MockAudio.stall = true
    const state = await import('../src/state/player')
    const starting = state.playTrack(one)
    expect(state.player.loading).toBe(true)
    await state.togglePlay()
    await starting
    expect(state.player.loading).toBe(false)
    expect(state.playbackError.value).toBeNull()
    expect(MockAudio.current.paused).toBe(true)
  })
  it('完成先发送最终累计 progress，再用相同起点和唯一 sessionKey 报 played', async () => {
    const state = await import('../src/state/player')
    await state.playTrack(one)
    vi.advanceTimersByTime(3500)
    MockAudio.current.finish()
    await flush()
    const started = reports('started')[0]?.body
    const played = reports('played')[0]?.body
    expect(played).toMatchObject({ sessionKey: started?.sessionKey, playedAt: started?.playedAt, durationMs: 3500 })
    const progressIndex = requests.findIndex(request => request.path.endsWith('/stats/progress'))
    const playedIndex = requests.findIndex(request => request.body.event === 'played')
    expect(progressIndex).toBeLessThan(playedIndex)
    await state.playTrack(one)
    await flush()
    expect(reports('started')[1]?.body.sessionKey).not.toBe(started?.sessionKey)
  })
  it('拖动进度防抖为轻量 PATCH，暂停时不做 30 秒队列同步', async () => {
    const state = await import('../src/state/player')
    await state.playTrack(one)
    state.seek(20); state.seek(30); state.seek(45)
    vi.advanceTimersByTime(599)
    expect(requests.some(request => request.method === 'PATCH')).toBe(false)
    vi.advanceTimersByTime(1)
    await flush()
    const patch = requests.find(request => request.method === 'PATCH' && request.path.endsWith('/library/queue/position'))
    expect(patch?.body).toMatchObject({ currentId: one.id, positionMs: 45000, changedBy: '网页播放器' })
    vi.advanceTimersByTime(30000)
    await flush()
    expect(requests.filter(request => request.method === 'PATCH' && request.path.endsWith('/library/queue/position'))).toHaveLength(2)
    await state.togglePlay()
    vi.advanceTimersByTime(30000)
    await flush()
    expect(requests.filter(request => request.method === 'PATCH' && request.path.endsWith('/library/queue/position'))).toHaveLength(2)
  })
  it('队列进度被服务端拒绝时提示同步，不重试覆盖，恢复最新队列后清零', async () => {
    const queue: Queue = { trackIds: [two.id], currentId: two.id, positionMs: 12000, changedAt: Date.now(), changedBy: '其他窗口' }
    vi.stubGlobal('fetch', vi.fn(async (path: string, options: RequestInit = {}) => {
      requests.push({ path, method: options.method || 'GET', body: typeof options.body === 'string' ? JSON.parse(options.body) as Record<string, unknown> : {} })
      if (path.endsWith('/library/queue/position')) return response({ updated: false })
      if (path.endsWith('/library/queue') && (options.method || 'GET') === 'GET') return response({ queue })
      if (path.endsWith('/catalog/tracks')) return response({ items: [two] })
      return response({})
    }))
    const state = await import('../src/state/player')
    await state.playTrack(one)
    await flush()
    requests.length = 0
    expect(state.queueSyncNotice.value).toBe(false)
    await state.saveQueuePosition()
    expect(state.queueSyncNotice.value).toBe(true)
    expect(requests.map(request => request.method)).toEqual(['PATCH'])
    expect(state.player.current?.id).toBe(one.id)
    await state.restoreQueue()
    expect(state.queueSyncNotice.value).toBe(false)
    expect(state.player.trackIds).toEqual([two.id])
    expect(state.player.position).toBe(12)
    await state.saveQueuePosition()
    state.dismissQueueSyncNotice()
    expect(state.queueSyncNotice.value).toBe(false)
    for (const action of [state.saveQueue, state.clearQueue, state.resetPlayer]) {
      state.queueSyncNotice.value = true
      await action()
      expect(state.queueSyncNotice.value).toBe(false)
    }
  })
  it('登出后迟到的队列进度拒绝响应不会置位新会话同步提示', async () => {
    let resolvePosition: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(async (path: string) => path.endsWith('/library/queue/position') ? new Promise<Response>(resolve => { resolvePosition = resolve }) : response({})))
    const state = await import('../src/state/player')
    await state.playTrack(one)
    const saving = state.saveQueuePosition()
    await flush()
    state.resetPlayer()
    resolvePosition(response({ updated: false }))
    await saving
    expect(state.queueSyncNotice.value).toBe(false)
  })
  it('播放偏好从本地恢复并在修改时安全写回', async () => {
    const data = new Map<string, string>([['lxsc:player-prefs', JSON.stringify({ volume: 0.3, muted: true, mode: 'shuffle' })]])
    vi.stubGlobal('localStorage', { getItem: (key: string) => data.get(key) ?? null, setItem: (key: string, value: string) => data.set(key, value) })
    const state = await import('../src/state/player')
    expect(state.player).toMatchObject({ volume: 0.3, muted: true, mode: 'shuffle' })
    expect(MockAudio.current.volume).toBe(0.3)
    expect(MockAudio.current.muted).toBe(true)
    state.setVolume(0.6)
    expect(JSON.parse(data.get('lxsc:player-prefs') || '{}')).toMatchObject({ volume: 0.6, muted: true, mode: 'shuffle' })
  })
  it('上下文列表替换可撤销，搜索单曲插入正在播放曲目之后保留后续队列', async () => {
    const state = await import('../src/state/player')
    await state.playFromContext([one, two], 0, '旧列表')
    await state.playFromContext([three], 0, '新列表')
    expect(state.player.contextLabel).toBe('新列表')
    expect(state.queueReplacedNotice.value).toMatchObject({ label: '新列表', count: 1 })
    await state.undoQueueReplace()
    expect(state.player.trackIds).toEqual([one.id, two.id])
    expect(state.player.contextLabel).toBe('旧列表')
    await state.playSinglePreserveQueue(three)
    expect(state.player.trackIds).toEqual([one.id, three.id, two.id])
    expect(state.player.current?.id).toBe(three.id)
  })
  it('登出后迟到的最终进度响应不能给新会话上报旧 played 或自动切歌', async () => {
    let resolveProgress: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(async (path: string, options: RequestInit = {}) => {
      requests.push({ path, method: options.method || 'GET', body: typeof options.body === 'string' ? JSON.parse(options.body) as Record<string, unknown> : {} })
      if (path.endsWith('/stats/progress')) return new Promise<Response>(resolve => { resolveProgress = resolve })
      return response({})
    }))
    const state = await import('../src/state/player')
    await state.playAll([one, two])
    MockAudio.current.finish()
    await flush()
    expect(requests.some(request => request.path.endsWith('/stats/progress'))).toBe(true)
    state.resetPlayer()
    await state.playTrack(three)
    resolveProgress(response({}))
    await flush()
    expect(reports('played')).toHaveLength(0)
    expect(state.player.current?.id).toBe(three.id)
  })
  it('下一首预取按条件仅发送一次且失败静默吞掉', async () => {
    const state = await import('../src/state/player')
    await state.playAll([one, two])
    MockAudio.current.currentTime = 153
    await vi.advanceTimersByTimeAsync(500)
    await vi.advanceTimersByTimeAsync(500)
    expect(requests.filter(request => request.path.endsWith('/playback/prefetch'))).toHaveLength(1)
    expect(state.playbackError.value).toBeNull()
  })
  it('单曲循环不预取，预取接口失败不污染播放错误', async () => {
    vi.stubGlobal('fetch', vi.fn(async (path: string, options: RequestInit = {}) => {
      requests.push({ path, method: options.method || 'GET', body: typeof options.body === 'string' ? JSON.parse(options.body) as Record<string, unknown> : {} })
      if (path.endsWith('/playback/prefetch')) return new Response('{}', { status: 500 })
      return response({})
    }))
    const state = await import('../src/state/player')
    await state.playAll([one, two]); state.player.mode = 'repeat'; MockAudio.current.currentTime = 153
    await vi.advanceTimersByTimeAsync(500)
    expect(requests.some(request => request.path.endsWith('/playback/prefetch'))).toBe(false)
    state.player.mode = 'order'; await vi.advanceTimersByTimeAsync(500); await flush()
    expect(state.playbackError.value).toBeNull()
  })
  it('睡眠定时器到零自动暂停并复位，播完本曲时拦截自动切歌', async () => {
    const state = await import('../src/state/player')
    await state.playAll([one, two]); state.setSleepTimer(15)
    vi.setSystemTime(Date.now() + 15 * 60_000); await vi.advanceTimersByTimeAsync(500)
    expect(state.player.sleepTimerMode).toBe('off'); expect(state.player.sleepRemainingSec).toBe(0); expect(state.player.playing).toBe(false)
    await state.playAll([one, two]); state.setSleepTimer('track'); MockAudio.current.finish(); await flush()
    expect(state.player.index).toBe(0); expect(state.player.sleepTimerMode).toBe('off'); expect(state.player.playing).toBe(false)
  })
  it('reorderQueue 更新顺序、当前索引并保存队列', async () => {
    const state = await import('../src/state/player')
    await state.playAll([one, two, three]); await state.reorderQueue(0, 2)
    expect(state.player.trackIds).toEqual([two.id, three.id, one.id])
    expect(state.player.index).toBe(2)
    expect(requests.some(request => request.path.endsWith('/library/queue') && request.method === 'PUT')).toBe(true)
  })
})
