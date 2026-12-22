import { computed, reactive, shallowRef, watch } from 'vue'
import { api, asApiError, ApiError } from '../api'
import type { Queue, Quality, Track } from '../types'
import { coverUrl, streamUrl } from '../utils/urls'
import { addListeningInterval, beijingDay } from '../utils/progress'
import { createShuffleOrder, insertShuffleKey, nextShuffleKey, prepareShuffleNext, removeShuffleKey, selectShuffleKey, stepShuffle, type ShuffleOrder } from '../utils/shuffle'
import { onSessionReset } from './auth'

export type PlayMode = 'order' | 'repeat' | 'shuffle'
const preferencesKey = 'lxsc:player-prefs'
function readPreferences(): { volume: number; muted: boolean; mode: PlayMode; shortcutsEnabled: boolean; showTranslatedLyrics: boolean; showRomanizedLyrics: boolean } {
  const defaults = { volume: 0.8, muted: false, mode: 'order' as PlayMode, shortcutsEnabled: true, showTranslatedLyrics: true, showRomanizedLyrics: false }
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(preferencesKey) || 'null')
    if (!stored || typeof stored !== 'object') return defaults
    const value = stored as Record<string, unknown>
    return { volume: typeof value.volume === 'number' && Number.isFinite(value.volume) ? Math.max(0, Math.min(1, value.volume)) : defaults.volume, muted: typeof value.muted === 'boolean' ? value.muted : defaults.muted, mode: value.mode === 'order' || value.mode === 'repeat' || value.mode === 'shuffle' ? value.mode : defaults.mode, shortcutsEnabled: typeof value.shortcutsEnabled === 'boolean' ? value.shortcutsEnabled : defaults.shortcutsEnabled, showTranslatedLyrics: typeof value.showTranslatedLyrics === 'boolean' ? value.showTranslatedLyrics : defaults.showTranslatedLyrics, showRomanizedLyrics: typeof value.showRomanizedLyrics === 'boolean' ? value.showRomanizedLyrics : defaults.showRomanizedLyrics }
  } catch { return defaults }
}
export const player = reactive({ current: null as Track | null, trackIds: [] as string[], tracks: new Map<string, Track>(), index: -1, playing: false, loading: false, position: 0, duration: 0, ...readPreferences(), quality: '' as Quality | '', queueOpen: false, lyricsOpen: false, contextLabel: '', sleepTimerMode: 'off' as 'off' | 'track' | 'timed', sleepTimerEndsAt: null as number | null, sleepRemainingSec: 0 })
export const nowPlayingOpen = shallowRef(false)
watch(() => [player.volume, player.muted, player.mode, player.shortcutsEnabled, player.showTranslatedLyrics, player.showRomanizedLyrics], () => {
  try { localStorage.setItem(preferencesKey, JSON.stringify({ volume: player.volume, muted: player.muted, mode: player.mode, shortcutsEnabled: player.shortcutsEnabled, showTranslatedLyrics: player.showTranslatedLyrics, showRomanizedLyrics: player.showRomanizedLyrics })) } catch { /* 存储禁用时仍可播放。 */ }
}, { flush: 'sync' })
export const playbackError = shallowRef<ApiError | null>(null)
export const reportError = shallowRef<ApiError | null>(null)
export const queueSyncNotice = shallowRef(false)
export function dismissQueueSyncNotice(): void { queueSyncNotice.value = false }
const audio = new Audio()
audio.preload = 'none'
audio.volume = player.volume
audio.muted = player.muted
export const queueReplacedNotice = shallowRef<{ label: string; count: number } | null>(null)
interface QueueSnapshot { trackIds: string[]; tracks: Map<string, Track>; index: number; position: number; contextLabel: string; keys: number[]; shuffle: ShuffleOrder }
let previousQueue: QueueSnapshot | null = null
let noticeTimer: ReturnType<typeof setTimeout> | undefined
let seekTimer: ReturnType<typeof setTimeout> | undefined
function clearSeekTimer(): void { clearTimeout(seekTimer); seekTimer = undefined }
export function dismissQueueReplace(): void { clearTimeout(noticeTimer); noticeTimer = undefined; queueReplacedNotice.value = null; previousQueue = null }
function mediaSession(): MediaSession | null { return typeof navigator !== 'undefined' && 'mediaSession' in navigator ? navigator.mediaSession : null }
function updateMediaMetadata(): void {
  const media = mediaSession(); if (!media) return
  try {
    const track = player.current
    media.metadata = track && typeof MediaMetadata !== 'undefined' ? new MediaMetadata({ title: track.name, artist: track.artists.map(artist => artist.name).join(' / '), album: track.album?.name || '', artwork: [{ src: coverUrl({ trackId: track.id }, 300) }] }) : null
  } catch { /* 部分浏览器不支持媒体元数据。 */ }
}
function updateMediaPosition(): void {
  const media = mediaSession(); if (!media) return
  try { if (player.duration > 0) media.setPositionState({ duration: player.duration, playbackRate: 1, position: Math.max(0, Math.min(player.duration, player.position)) }); else media.setPositionState() } catch { /* 旧版浏览器可能未实现位置控制。 */ }
}
function updateMediaPlayback(): void { const media = mediaSession(); if (media) { try { media.playbackState = player.current ? player.playing ? 'playing' : 'paused' : 'none' } catch { /* 不影响音频播放。 */ } } }
watch(() => player.current, updateMediaMetadata, { flush: 'sync' })
watch(() => [player.playing, player.current], updateMediaPlayback, { flush: 'sync' })
interface ListeningSession { key: string; trackId: string; startedAt: number; days: Record<string, number>; reported: boolean }
let session: ListeningSession | null = null
let activeSince: number | null = null
let queueController = new AbortController()
let queueWork: Promise<void> = Promise.resolve()
let reportWork: Promise<void> = Promise.resolve()
let generation = 0
let playbackGeneration = 0
let queueVersion = 0
let restoredPosition = 0
let prefetchedForKey = ''
let prefetch: { controller: AbortController; trackId: string; quality: Quality | '' } | null = null
let queueKey = 0
let queueKeys: number[] = []
let shuffle = createShuffleOrder([], undefined)
function resetShuffle(index = player.index): void { shuffle = createShuffleOrder(queueKeys, queueKeys[index]) }
function replaceQueueKeys(index: number): void { queueKeys = player.trackIds.map(() => ++queueKey); resetShuffle(index) }
function prepareNextShuffle(): void {
  const currentId = player.trackIds[queueKeys.indexOf(shuffle.history[shuffle.cursor]!)]
  const avoid = queueKeys.filter((_, index) => player.trackIds[index] === currentId)
  shuffle = prepareShuffleNext(shuffle, queueKeys, Math.random, avoid)
}
function nextPrefetchIndex(): number {
  if (player.mode === 'repeat' || player.index < 0) return -1
  if (player.mode === 'order') return player.index + 1 < player.trackIds.length ? player.index + 1 : -1
  prepareNextShuffle(); return queueKeys.indexOf(nextShuffleKey(shuffle)!)
}
function prefetchKey(index: number): string { return index < 0 || !player.current ? '' : `${queueKeys[player.index]}:${queueKeys[index]}:${player.quality}` }
function abortPrefetch(): void { prefetch?.controller.abort(); prefetch = null; prefetchedForKey = '' }
function reconcilePrefetch(): void { if (prefetchedForKey && prefetchedForKey !== prefetchKey(nextPrefetchIndex())) abortPrefetch() }
watch(() => player.mode, () => { if (player.mode === 'shuffle') resetShuffle(); reconcilePrefetch() }, { flush: 'sync' })
watch(() => player.quality, reconcilePrefetch, { flush: 'sync' })
function maybePrefetchNext(): void {
  const current = player.current
  if (!current || !player.playing || player.duration <= 30 || player.duration - player.position > 28) return
  const index = nextPrefetchIndex(); const nextId = player.trackIds[index]
  if (!nextId) return
  const key = prefetchKey(index)
  if (key === prefetchedForKey) return
  abortPrefetch(); prefetchedForKey = key
  const controller = new AbortController(); prefetch = { controller, trackId: nextId, quality: player.quality }
  void api('/playback/prefetch', { method: 'POST', body: { trackId: nextId, quality: player.quality || undefined }, signal: controller.signal }).catch(() => undefined)
}
export function setSleepTimer(option: 'off' | 'track' | 15 | 30 | 60): void {
  if (option === 'off') { player.sleepTimerMode = 'off'; player.sleepTimerEndsAt = null; player.sleepRemainingSec = 0 }
  else if (option === 'track') { player.sleepTimerMode = 'track'; player.sleepTimerEndsAt = null; player.sleepRemainingSec = 0 }
  else { player.sleepTimerMode = 'timed'; player.sleepTimerEndsAt = Date.now() + option * 60000; player.sleepRemainingSec = option * 60 }
}
function clearSleepTimer(): void { setSleepTimer('off') }
export async function reorderQueue(fromIndex: number, toIndex: number): Promise<void> {
  if (!Number.isInteger(fromIndex) || !Number.isInteger(toIndex) || fromIndex < 0 || toIndex < 0 || fromIndex >= player.trackIds.length || toIndex >= player.trackIds.length || fromIndex === toIndex) return
  const [id] = player.trackIds.splice(fromIndex, 1); player.trackIds.splice(toIndex, 0, id!)
  const [key] = queueKeys.splice(fromIndex, 1); queueKeys.splice(toIndex, 0, key!)
  const ids = [...player.trackIds]
  const tracks = ids.map(value => player.tracks.get(value)).filter((track): track is Track => Boolean(track))
  player.tracks = new Map(tracks.map(track => [track.id, track]))
  if (player.index === fromIndex) player.index = toIndex
  else if (fromIndex < player.index && toIndex >= player.index) player.index--
  else if (fromIndex > player.index && toIndex <= player.index) player.index++
  reconcilePrefetch()
  await saveQueue()
}
function accrue(at = Date.now()): void {
  if (session && activeSince !== null) addListeningInterval(session.days, activeSince, at)
  if (activeSince !== null) activeSince = at
}
function stopAccruing(): void { accrue(); activeSince = null }
function newSession(): void {
  if (!player.current) return
  const now = Date.now()
  // 普通局域网 HTTP 没有 randomUUID，getRandomValues 不受安全上下文限制。
  const key = `web_${Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')}`
  session = { key, trackId: player.current.id, startedAt: now, days: { [beijingDay(now)]: 0 }, reported: false }
  void reportStarted(session)
}
async function reportStarted(current: ListeningSession): Promise<void> {
  const token = generation
  const signal = queueController.signal
  try { await api('/stats/report', { method: 'POST', body: { trackId: current.trackId, event: 'started', client: '网页播放器', sessionKey: current.key, playedAt: current.startedAt }, signal }) }
  catch (error) { if (token === generation && !signal.aborted) reportError.value = asApiError(error) }
}
function progress(current: ListeningSession, keepalive = false): Promise<void> {
  const body = { sessionKey: current.key, trackId: current.trackId, startedAt: current.startedAt, days: { ...current.days } }
  const token = generation
  const signal = queueController.signal
  const work = reportWork.catch(() => undefined).then(async () => {
    if (token !== generation || signal.aborted) return
    await api('/stats/progress', { method: 'POST', body, keepalive, signal })
    if (token === generation) reportError.value = null
  })
  reportWork = work.catch(error => { if (token === generation && !signal.aborted) reportError.value = asApiError(error) })
  return work
}
async function finish(current: ListeningSession | null, completed: boolean): Promise<void> {
  if (!current || current.reported) return
  // 在等待网络前占住完成上报，迟到或重复的回调不能再发一次 played。
  if (completed) current.reported = true
  const token = generation
  const signal = queueController.signal
  try {
    // 最终 progress 先到达，played 不再按整曲估算重复累计实际收听时长。
    await progress(current)
    if (completed && token === generation && !signal.aborted) {
      await api('/stats/report', { method: 'POST', body: { trackId: current.trackId, event: 'played', client: '网页播放器', sessionKey: current.key, playedAt: current.startedAt, durationMs: Object.values(current.days).reduce((sum, value) => sum + value, 0) }, signal })
    }
  } catch (error) { if (token === generation && !signal.aborted) reportError.value = asApiError(error) }
}
export function resetPlayer(): void {
  abortPrefetch(); clearSleepTimer(); nowPlayingOpen.value = false
  queueSyncNotice.value = false
  generation++
  clearSeekTimer(); dismissQueueReplace(); player.contextLabel = ''
  playbackGeneration++
  queueController.abort()
  queueController = new AbortController()
  session = null
  activeSince = null
  restoredPosition = 0
  audio.pause()
  audio.removeAttribute('src')
  audio.load()
  player.current = null; player.trackIds = []; player.tracks.clear(); player.index = -1; player.playing = false; player.loading = false; player.position = 0; player.duration = 0; player.quality = ''
  replaceQueueKeys(-1)
  playbackError.value = null; reportError.value = null; player.queueOpen = false; player.lyricsOpen = false
}
onSessionReset(resetPlayer)
export async function restoreQueue(): Promise<void> {
  queueSyncNotice.value = false
  const token = generation
  const version = queueVersion
  const response = await api<{ queue: Queue | null }>('/library/queue', { signal: queueController.signal })
  if (token !== generation || version !== queueVersion || !response.queue) return
  const queue = response.queue
  const metadata = queue.trackIds.length ? await api<{ items: Track[] }>('/catalog/tracks', { method: 'POST', body: { ids: queue.trackIds }, signal: queueController.signal }) : { items: [] }
  if (token !== generation || version !== queueVersion) return
  abortPrefetch(); clearSeekTimer(); playbackGeneration++
  stopAccruing(); const previous = session; session = null; void finish(previous, false)
  audio.pause(); audio.removeAttribute('src'); audio.load(); player.playing = false; player.loading = false
  player.trackIds = queue.trackIds; player.tracks = new Map(metadata.items.map(track => [track.id, track])); player.index = queue.currentId ? queue.trackIds.indexOf(queue.currentId) : -1
  player.current = queue.currentId ? player.tracks.get(queue.currentId) ?? null : null
  player.position = queue.positionMs / 1000; restoredPosition = player.position; player.duration = (player.current?.durationMs ?? 0) / 1000
  replaceQueueKeys(player.index)
}
export function saveQueue(): Promise<void> {
  queueSyncNotice.value = false
  queueVersion++
  const queue: Queue = { trackIds: [...player.trackIds], currentId: player.current && player.trackIds.includes(player.current.id) ? player.current.id : null, positionMs: Math.max(0, Math.floor(player.position * 1000)), changedAt: Date.now(), changedBy: '网页播放器' }
  const token = generation; const signal = queueController.signal
  const work = queueWork.catch(() => undefined).then(async () => { if (token === generation) await api('/library/queue', { method: 'PUT', body: { queue }, signal }) })
  queueWork = work.catch(error => { if (token === generation && !signal.aborted) playbackError.value = asApiError(error) })
  return work
}
export function saveQueuePosition(keepalive = false): Promise<void> {
  if (!player.current || !player.trackIds.length) return Promise.resolve()
  queueVersion++
  const body = { currentId: player.current.id, positionMs: Math.max(0, Math.floor(player.position * 1000)), changedBy: '网页播放器' }
  const token = generation; const signal = queueController.signal
  const work = queueWork.catch(() => undefined).then(async () => {
    if (token !== generation || signal.aborted) return
    const result = await api<{ updated: boolean }>('/library/queue/position', { method: 'PATCH', body, keepalive, signal })
    if (token === generation && !signal.aborted && result && result.updated === false) queueSyncNotice.value = true
  })
  queueWork = work.catch(error => { if (token === generation && !signal.aborted) playbackError.value = asApiError(error) })
  return work
}
export async function enqueue(track: Track, next = false): Promise<void> {
  if (player.trackIds.length >= 2000) throw new Error('播放队列最多 2000 首，请先移除部分曲目')
  player.tracks.set(track.id, track)
  const index = next && player.index >= 0 ? player.index + 1 : player.trackIds.length
  player.trackIds.splice(index, 0, track.id)
  const key = ++queueKey; queueKeys.splice(index, 0, key); shuffle = insertShuffleKey(shuffle, key, next)
  reconcilePrefetch()
  await saveQueue()
}
export async function playTrack(track: Track, index?: number, resumePosition = 0, autoplay = true): Promise<void> {
  // 同目标同音质的预取交给正式流请求接续，不再由后续队列变化取消。
  if (prefetch?.trackId === track.id && prefetch.quality === player.quality) { prefetch = null; prefetchedForKey = '' }
  else abortPrefetch()
  clearSeekTimer()
  if (index === undefined) {
    index = player.trackIds.indexOf(track.id)
    if (index < 0) {
      if (player.trackIds.length >= 2000) throw new Error('播放队列已满')
      player.trackIds.push(track.id); index = player.trackIds.length - 1
      const key = ++queueKey; queueKeys.push(key); shuffle = insertShuffleKey(shuffle, key, false)
    }
  }
  if (player.mode === 'shuffle' && queueKeys[index] !== undefined) shuffle = selectShuffleKey(shuffle, queueKeys[index]!)
  const token = ++playbackGeneration
  const userToken = generation
  stopAccruing(); const previous = session; session = null
  void finish(previous, false)
  restoredPosition = Math.max(0, resumePosition)
  player.tracks.set(track.id, track)
  player.index = index; player.current = track; player.position = restoredPosition; player.duration = track.durationMs / 1000; player.loading = autoplay; player.playing = false; playbackError.value = null
  audio.src = streamUrl(track.id, player.quality)
  audio.load()
  void saveQueue().catch(() => undefined)
  if (!autoplay) return
  try { await audio.play() }
  catch (error) {
    // 切歌、暂停或登出导致的旧 play Promise 中断，不能污染新曲目状态。
    if (token !== playbackGeneration || userToken !== generation) return
    player.loading = false
    if (error instanceof Error && error.name === 'AbortError') return
    playbackError.value = new ApiError({ code: error instanceof Error && error.name === 'NotAllowedError' ? 'autoplay_blocked' : 'media_error', message: error instanceof Error && error.name === 'NotAllowedError' ? '浏览器阻止自动播放，请点击播放按钮继续' : '无法播放此音频，请查看最近播放诊断' })
    throw playbackError.value
  }
}
export async function playQueueIndex(index: number): Promise<void> {
  const id = player.trackIds[index]; const key = queueKeys[index]; if (!id || key === undefined) return
  const token = ++playbackGeneration
  queueVersion++
  const userToken = generation
  let track = player.tracks.get(id)
  if (!track) {
    const response = await api<{ track: Track }>('/catalog/track', { method: 'POST', body: { id }, signal: queueController.signal })
    if (token !== playbackGeneration || userToken !== generation) return
    track = response.track
  }
  index = queueKeys.indexOf(key); if (index < 0) return
  await playTrack(track, index)
}
export async function playFromContext(tracks: Track[], startIndex: number, contextLabel = ''): Promise<void> {
  if (!tracks.length) return
  if (tracks.length > 2000) throw new Error('播放队列最多 2000 首')
  if (!Number.isInteger(startIndex) || startIndex < 0 || startIndex >= tracks.length) throw new Error('无效的播放位置')
  clearSeekTimer()
  const ids = tracks.map(track => track.id)
  const changed = ids.length !== player.trackIds.length || ids.some((id, index) => id !== player.trackIds[index])
  if (changed) {
    dismissQueueReplace()
    if (player.trackIds.length) {
      previousQueue = { trackIds: [...player.trackIds], tracks: new Map(player.tracks), index: player.index, position: player.position, contextLabel: player.contextLabel, keys: [...queueKeys], shuffle }
      queueReplacedNotice.value = { label: contextLabel || '新列表', count: ids.length }
      noticeTimer = setTimeout(dismissQueueReplace, 12000)
    }
  }
  player.trackIds = ids; player.tracks = new Map(tracks.map(track => [track.id, track])); player.contextLabel = contextLabel
  if (changed) replaceQueueKeys(startIndex)
  await playQueueIndex(startIndex)
}
export async function undoQueueReplace(): Promise<void> {
  const snapshot = previousQueue; if (!snapshot) return
  clearSeekTimer(); dismissQueueReplace()
  playbackGeneration++
  stopAccruing(); const previous = session; session = null; void finish(previous, false)
  audio.pause(); audio.removeAttribute('src'); audio.load()
  player.trackIds = snapshot.trackIds; player.tracks = snapshot.tracks; player.index = snapshot.index; player.contextLabel = snapshot.contextLabel
  queueKeys = snapshot.keys; shuffle = snapshot.shuffle
  if (player.mode === 'shuffle' && shuffle.history[shuffle.cursor] !== queueKeys[snapshot.index]) resetShuffle(snapshot.index)
  player.current = snapshot.index >= 0 ? snapshot.tracks.get(snapshot.trackIds[snapshot.index]!) ?? null : null
  player.position = snapshot.position; restoredPosition = snapshot.position; player.duration = (player.current?.durationMs ?? 0) / 1000; player.loading = false; player.playing = false
  if (player.current) await playTrack(player.current, snapshot.index, snapshot.position)
  else { abortPrefetch(); await saveQueue() }
}
export async function playSinglePreserveQueue(track: Track): Promise<void> {
  if (player.current?.id === track.id) { await playTrack(track, player.index); return }
  if (player.trackIds.length >= 2000) throw new Error('播放队列已满')
  const index = Math.max(0, player.index + 1)
  player.trackIds.splice(index, 0, track.id); player.tracks.set(track.id, track)
  const key = ++queueKey; queueKeys.splice(index, 0, key); shuffle = insertShuffleKey(shuffle, key, true)
  await playTrack(track, index)
}
export async function playAll(tracks: Track[]): Promise<void> { await playFromContext(tracks, 0) }
export async function togglePlay(): Promise<void> {
  if (!audio.paused) { audio.pause(); player.loading = false; return }
  if (!player.current) { await playQueueIndex(Math.max(0, player.index)); return }
  if (!audio.getAttribute('src')) {
    await playTrack(player.current, player.index, restoredPosition)
  } else { await audio.play() }
}
export async function nextTrack(direction = 1, ended = false): Promise<void> {
  if (!player.trackIds.length) return
  let next = player.index + direction
  if (ended && player.mode === 'repeat') next = player.index
  else if (player.mode === 'shuffle') {
    if (direction >= 0) prepareNextShuffle()
    const stepped = stepShuffle(shuffle, direction)
    if (stepped === shuffle) return
    shuffle = stepped; next = queueKeys.indexOf(shuffle.history[shuffle.cursor]!)
  } else if (ended && next >= player.trackIds.length) { player.playing = false; return }
  else next = (next + player.trackIds.length) % player.trackIds.length
  await playQueueIndex(next)
}
export async function removeQueue(index: number): Promise<void> {
  clearSeekTimer()
  if (!Number.isInteger(index) || index < 0 || index >= player.trackIds.length) return
  const playing = !audio.paused
  queueVersion++
  player.trackIds.splice(index, 1)
  const [key] = queueKeys.splice(index, 1); shuffle = removeShuffleKey(shuffle, key!)
  if (index === player.index) {
    playbackGeneration++
    stopAccruing(); const previous = session; session = null; void finish(previous, false)
    audio.pause(); audio.removeAttribute('src'); audio.load(); player.current = null; player.index = -1; player.position = 0; player.duration = 0; restoredPosition = 0
    if (playing && player.trackIds.length) {
      if (player.mode === 'shuffle') await nextTrack()
      else await playQueueIndex(Math.min(index, player.trackIds.length - 1))
    }
  } else if (index < player.index) player.index--
  reconcilePrefetch()
  await saveQueue()
}
export async function clearQueue(): Promise<void> {
  abortPrefetch(); clearSleepTimer()
  queueSyncNotice.value = false
  clearSeekTimer(); dismissQueueReplace(); player.contextLabel = ''
  playbackGeneration++
  stopAccruing(); const previous = session; session = null; void finish(previous, false)
  audio.pause(); audio.removeAttribute('src'); audio.load(); player.current = null; player.trackIds = []; player.index = -1; player.position = 0; player.duration = 0; player.loading = false; restoredPosition = 0
  replaceQueueKeys(-1)
  await saveQueue()
}
export function seek(position: number): void {
  if (!Number.isFinite(position) || !audio.getAttribute('src')) return
  stopAccruing(); audio.currentTime = Math.max(0, Math.min(position, player.duration)); player.position = audio.currentTime
  clearSeekTimer(); seekTimer = setTimeout(() => { seekTimer = undefined; void saveQueuePosition().catch(() => undefined) }, 600)
  updateMediaPosition()
}
export function setVolume(volume: number): void { if (!Number.isFinite(volume)) return; player.volume = Math.max(0, Math.min(1, volume)); audio.volume = player.volume }
export function setMuted(value: boolean): void { player.muted = value; audio.muted = value }
export async function setQuality(value: Quality | ''): Promise<void> {
  player.quality = value
  if (player.current && audio.getAttribute('src')) await playTrack(player.current, player.index, player.position, !audio.paused)
}
export const queueTracks = computed(() => player.trackIds.map(id => player.tracks.get(id)))
audio.addEventListener('playing', () => { if (!player.current || audio.paused) return; player.playing = true; player.loading = false; if (!session) newSession(); accrue(); activeSince = Date.now() })
audio.addEventListener('pause', () => { stopAccruing(); player.playing = false; player.loading = false; if (session) void progress(session).catch(() => undefined) })
audio.addEventListener('waiting', () => { if (audio.paused) return; stopAccruing(); player.loading = true })
audio.addEventListener('seeking', () => { stopAccruing() })
audio.addEventListener('seeked', () => { updateMediaPosition(); if (!audio.paused && !audio.ended && !player.loading) activeSince = Date.now() })
audio.addEventListener('loadedmetadata', () => {
  if (!player.current) return
  player.duration = Number.isFinite(audio.duration) ? audio.duration : player.current.durationMs / 1000
  if (restoredPosition > 0) { audio.currentTime = Math.min(restoredPosition, player.duration); player.position = audio.currentTime; restoredPosition = 0 }
  updateMediaPosition()
})
audio.addEventListener('error', () => {
  if (!audio.getAttribute('src') || !player.current) return
  stopAccruing(); player.loading = false; player.playing = false
  playbackError.value = new ApiError({ code: 'media_error', message: '音频加载失败，请尝试切换音质，或在“最近播放诊断”查看音源与交付原因' })
})
audio.addEventListener('ended', () => {
  stopAccruing(); player.playing = false; player.loading = false; const current = session; session = null
  void finish(current, true)
  if (player.sleepTimerMode === 'track') { clearSleepTimer(); audio.pause(); return }
  // 在 ended 的同步调用链内启动下一首，网络上报不占用移动端的播放时机。
  const switching = nextTrack(1, true); const token = playbackGeneration; const userToken = generation
  void switching.catch(error => { if (token === playbackGeneration && userToken === generation) playbackError.value = asApiError(error) })
})
const mediaActions: Partial<Record<MediaSessionAction, MediaSessionActionHandler>> = {
  play: () => { if (audio.paused) void togglePlay().catch(error => { playbackError.value = asApiError(error) }) },
  pause: () => { audio.pause(); player.loading = false },
  previoustrack: () => { void nextTrack(-1).catch(error => { playbackError.value = asApiError(error) }) },
  nexttrack: () => { void nextTrack().catch(error => { playbackError.value = asApiError(error) }) },
  seekto: details => { if (details.seekTime !== undefined) seek(details.seekTime) },
  seekbackward: details => seek(player.position - (details.seekOffset ?? 10)),
  seekforward: details => seek(player.position + (details.seekOffset ?? 10)),
}
for (const [action, handler] of Object.entries(mediaActions)) { try { mediaSession()?.setActionHandler(action as MediaSessionAction, handler) } catch { /* 单项不支持不阻断其他控制。 */ } }
setInterval(() => {
  if (player.sleepTimerMode === 'timed' && player.sleepTimerEndsAt !== null) {
    player.sleepRemainingSec = Math.max(0, Math.ceil((player.sleepTimerEndsAt - Date.now()) / 1000))
    if (player.sleepRemainingSec === 0) { audio.pause(); clearSleepTimer() }
  }
  if (!player.playing) return
  accrue(); if (!restoredPosition && Number.isFinite(audio.currentTime) && audio.getAttribute('src')) player.position = audio.currentTime
  updateMediaPosition(); maybePrefetchNext()
}, 500)
setInterval(() => { accrue(); if (session) void progress(session).catch(() => undefined) }, 15000)
setInterval(() => { if (player.current && player.playing) void saveQueuePosition().catch(() => undefined) }, 30000)
setInterval(() => { if (session && player.playing) void reportStarted(session) }, 240000)
window.addEventListener('pagehide', () => { clearSeekTimer(); void saveQueuePosition(true).catch(() => undefined); accrue(); if (session) void progress(session, true).catch(() => undefined) })
