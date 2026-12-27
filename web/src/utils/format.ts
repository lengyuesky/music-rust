import type { ArtistRef, AlbumRef, PlaybackEvent, PlaybackLog, Playlist, Quality, Track } from '../types'
export const qualityOptions: { label: string; value: Quality }[] = [
  { label: '128k · 标准', value: '128k' }, { label: '192k · 较高', value: '192k' }, { label: '320k · 高品质', value: '320k' },
  { label: 'FLAC · 无损', value: 'flac' }, { label: '24 bit · 高解析', value: 'flac24bit' }, { label: '母带', value: 'master' },
  { label: '全景声', value: 'atmos' }, { label: '全景声增强', value: 'atmos_plus' }, { label: '杜比', value: 'dolby' },
]
export function duration(ms: number): string { const seconds = Math.max(0, Math.floor(ms / 1000)); return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}` }
export function listeningTime(ms: number): string { const minutes = Math.floor(ms / 60000); return minutes >= 60 ? `${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分` : `${minutes} 分钟` }
export function dateTime(at?: number | null): string { return at ? new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' }).format(at) : '—' }
export function size(bytes: number): string { return bytes >= 1073741824 ? `${(bytes / 1073741824).toFixed(2)} GiB` : bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MiB` : bytes >= 1024 ? `${(bytes / 1024).toFixed(1)} KiB` : `${bytes} B` }
export function artists(track: Track): string { return track.artists.map(artist => artist.name).join(' / ') }
export function artistRef(track: Track, index = 0): ArtistRef { const artist = track.artists[index] ?? { name: '未知歌手' }; return { platform: track.platform, ...artist } }
export function albumRef(track: Track): AlbumRef | null { return track.album ? { platform: track.platform, ...track.album, artist: artists(track), cover: track.cover ?? null } : null }
const labels: Record<string, string> = { ready: '就绪', disabled: '停用', starting: '启动中', backoff: '退避重试', fault: '故障锁定', stopping: '停止中', unconfigured: '待配置', waiting_plugin: '等待插件', load_failed: '装载失败', source: '音源插件', platform: '元数据平台', service: '客户端服务', normal: '主力音源', fallback: '兜底音源', index: '索引', url: 'URL', upload: '上传', local: '本地', unchanged: '内容未变', updated: '已更新', failed: '失败', checking: '检查中', cancelled: '已取消', preparing: '准备中', prepared: '已准备', success: '成功', interrupted: '中断', expired: '已过期', redirect: '直链跳转', proxy: '宿主代理', metadata: '读取元数据', music_url_start: '开始选源取链', music_url: '音源返回', media_probe_start: '开始媒体探测', media_probe: '媒体验证', cross_search: '换平台检索', cross_hedge: '同时尝试其他平台', tier_advance: '进入下一层', normal_timeout: '主力超时，转兜底', source_paused: '音源暂停中，已跳过', source_replaced: '取链较慢，已换用其他音源', quality_check: '核对音质', attempt: '单次尝试', failure_cache: '刚失败过，暂不重试', home_failure_cache: '本平台刚失败过，直接换平台', substitute_cache: '沿用上次换源结果', url_cache_invalidated: '缓存作废', proxy_response: '代理响应头', proxy_first_frame: '代理首帧', prepare: '播放准备', head: '头信息', range: '范围验证', proxy_copy: '代理传输', ticket_expired: '票据过期' }
const capabilityLabels: Record<string, string> = {
  'search.tracks': '歌曲搜索', 'search.artists': '歌手搜索', 'search.albums': '专辑搜索',
  track: '曲目详情', boards: '排行榜', songlists: '歌单', artist: '歌手详情',
  'artist.albums': '歌手专辑', album: '专辑详情', lyric: '歌词', pic: '封面图片', musicUrl: '音乐取链',
}
const platformNames: Record<string, string> = { wy: '网易云', tx: 'QQ 音乐', kw: '酷我', kg: '酷狗', mg: '咪咕' }
export function platformName(id: string, name?: string): string { return platformNames[id] ?? (name || id) }
export function label(value: string | null | undefined): string { return value ? capabilityLabels[value] ?? labels[value] ?? value : '—' }
const eventLabels: Record<string, string> = {
  fallback: '尝试兜底音源',
  redirect: '服务端返回跳转地址',
  redirect_start: '从头请求',
  redirect_range: '分段请求',
  redirect_retry: '重复起播，尝试其他直链',
  redirect_alternative: '已选用备用直链',
  redirect_reuse: '未找到备用直链，沿用原地址',
  redirect_resume: '沿用本次起播的备用直链',
}
export function eventLabel(stage: string): string { return eventLabels[stage] ?? label(stage) }
export function showEventElapsed(event: Pick<PlaybackEvent, 'stage' | 'elapsedMs'>): boolean {
  // 旧版宿主用 0 占位，未测量返回跳转地址的耗时。
  return event.elapsedMs !== null && !(event.stage === 'redirect' && event.elapsedMs === 0)
}
export function statusType(state: string | null | undefined): 'success' | 'warning' | 'error' | 'default' { return state === 'ready' || state === 'success' || state === 'updated' ? 'success' : ['fault', 'failed', 'load_failed'].includes(state ?? '') ? 'error' : ['starting', 'backoff', 'stopping', 'waiting_plugin', 'checking', 'unconfigured', 'preparing'].includes(state ?? '') ? 'warning' : 'default' }
export function playbackResult(log: Pick<PlaybackLog, 'delivery' | 'outcome' | 'status'>): { label: string; type: ReturnType<typeof statusType> } {
  if (log.outcome === 'success' && (log.delivery === 'redirect' || log.status === '302')) {
    return { label: '已返回跳转', type: 'default' }
  }
  return { label: label(log.outcome), type: statusType(log.outcome) }
}
export function playlistOptionLabel(playlist: Playlist, currentUserId?: number): string {
  if (currentUserId && playlist.ownerId === currentUserId) return playlist.name
  return `${playlist.name}（${playlist.ownerName}${playlist.public ? '' : ' · 私有'}）`
}
