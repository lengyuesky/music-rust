import type { RuntimeSettings } from './types'
import { qualityOptions } from './utils/format'
import { safeExternalUrl } from './utils/urls'

export function pluginMirrorUrlError(input: string): string {
  const value = input.trim()
  const tooLong = '加速地址最长为 2048 字节'
  if (new TextEncoder().encode(value).length > 2048) return tooLong
  const authority = /^https?:\/\/([^/?#]+)/i.exec(value)?.[1]
  if (!authority || authority.endsWith(':') || /[\s\\{}]|%(?![\da-f]{2})/i.test(value)) {
    return '请输入有效的 HTTP(S) 加速地址'
  }
  if (authority.includes('@') || /[?#]/.test(value)) return '地址中不能包含账号、密码、查询参数或片段'
  const url = safeExternalUrl(value)
  if (!url || new URL(url).port === '0') return '请检查主机名和端口'
  return url.replace(/\/*$/, '/').length > 2048 ? tooLong : ''
}

export const settingDefaults: RuntimeSettings = {
  searchSources: ['wy', 'tx', 'kw', 'kg', 'mg'], streamMode: 'redirect', sourceSelection: 'quality', sourceConcurrency: 3,
  coverMode: 'redirect', customLyricsURL: 'https://api.lrc.cx/lyrics', customCoverURL: 'https://api.lrc.cx/cover', urlCacheTTL: 604800,
  searchCacheTTL: 600, defaultQuality: '320k', showBoards: true, boardSources: ['wy', 'tx', 'kw', 'kg', 'mg'], boardSelections: {},
  boardLimit: 3, boardTrackLimit: 30, artistSongLimit: 30, artistAlbumLimit: 12, searchLimit: 20, publicPlaylists: false, serverName: 'lxsc',
  pluginMirrorEnabled: false, pluginMirrorUrl: 'https://gh-proxy.org/',
  networkAllowPrivate: false, networkMaxConcurrent: 8, networkTimeoutMs: 60000, networkMaxBodyBytes: 67108864,
}
export interface SettingField { key: keyof RuntimeSettings; label: string; type: 'text' | 'number' | 'boolean' | 'select' | 'platforms' | 'boards'; help?: string; min?: number; max?: number; options?: { label: string; value: string | number }[] }
export interface SettingGroup { title: string; fields: SettingField[] }
export const settingGroups: SettingGroup[] = [
  { title: '基础与资料库', fields: [
    { key: 'serverName', label: '服务器名称', type: 'text', help: '最多 200 UTF-8 字节，不能全为空白' },
    { key: 'defaultQuality', label: '新用户默认音质', type: 'select', options: qualityOptions },
    { key: 'publicPlaylists', label: '新歌单默认公开', type: 'boolean' },
  ] },
  { title: '插件镜像代理', fields: [
    { key: 'pluginMirrorEnabled', label: '启用镜像加速', type: 'boolean', help: '仅加速 GitHub 上的插件索引和安装包，保存后全站生效。' },
    { key: 'pluginMirrorUrl', label: '自定义加速地址', type: 'text', help: '填写 HTTP(S) 前缀，支持子路径。下载时会在末尾拼接完整的 GitHub 地址。' },
  ] },
  { title: '搜索与歌手资料', fields: [
    { key: 'searchSources', label: '搜索平台与顺序', type: 'platforms', help: '可多选并调整顺序；显式保存空列表会关闭搜索平台' },
    { key: 'searchLimit', label: '每平台搜索数量', type: 'number', min: 1, max: 100 },
    { key: 'searchCacheTTL', label: '搜索缓存（秒）', type: 'number', min: 0, max: 9223372036, help: '0 关闭缓存' },
    { key: 'artistSongLimit', label: '歌手曲目展示偏好', type: 'number', min: 1, max: 100 },
    { key: 'artistAlbumLimit', label: '歌手专辑展示偏好', type: 'number', min: 1, max: 50 },
  ] },
  { title: '选源与音频交付', fields: [
    { key: 'sourceSelection', label: '选源模式', type: 'select', options: [{ label: '音质优先', value: 'quality' }, { label: '速度优先', value: 'speed' }] },
    { key: 'sourceConcurrency', label: '同时请求上限', type: 'number', min: 1, max: 10, help: '一次播放最多同时向几个主力音源取链；兜底始终逐个尝试' },
    { key: 'streamMode', label: '音频交付模式', type: 'select', options: [{ label: '自动直链 / 安全代理', value: 'redirect' }, { label: '强制直链（可能被 HTTPS 浏览器阻止）', value: 'force_redirect' }, { label: '全部宿主代理', value: 'proxy' }] },
    { key: 'urlCacheTTL', label: '直链缓存有效期', type: 'select', options: [{ label: '永久（-1）', value: -1 }, { label: '关闭（0）', value: 0 }, { label: '1 天', value: 86400 }, { label: '7 天', value: 604800 }, { label: '30 天', value: 2592000 }], help: '降档、QQ 与兜底结果仍受更严格的缓存上限约束' },
  ] },
  { title: '封面与歌词', fields: [
    { key: 'coverMode', label: '封面交付模式', type: 'select', options: [{ label: '优先跳转（需要校验时仍代理）', value: 'redirect' }, { label: '宿主代理', value: 'proxy' }] },
    { key: 'customLyricsURL', label: '自定义歌词模板', type: 'text', help: '留空关闭；最长 2048 字节，仅支持公网 HTTP(S) 模板' },
    { key: 'customCoverURL', label: '自定义封面模板', type: 'text', help: '可用 {title}、{artist}、{album}、{id}、{source}、{trackId}、{duration}；不得改变主机或查询键' },
  ] },
  { title: '榜单可见性', fields: [
    { key: 'showBoards', label: '展示榜单', type: 'boolean' },
    { key: 'boardSources', label: '榜单平台与顺序', type: 'platforms' },
    { key: 'boardSelections', label: '各平台可见榜单', type: 'boards', help: '未指定平台键表示全部可见，显式空列表表示全部隐藏' },
    { key: 'boardLimit', label: '榜单数量偏好（保留设置）', type: 'number', min: 1, max: 20, help: '此偏好不截断整榜快照' },
    { key: 'boardTrackLimit', label: '榜单曲目数量偏好（保留设置）', type: 'number', min: 1, max: 100, help: '此偏好不截断整榜快照' },
  ] },
  { title: '出站网络限制', fields: [
    { key: 'networkAllowPrivate', label: '允许私网目标', type: 'boolean', help: '用于插件与宿主出站请求（含封面、自定义歌词与流媒体），关闭时仅允许公网地址' },
    { key: 'networkMaxConcurrent', label: '最大出站并发', type: 'number', min: 1, max: 256 },
    { key: 'networkTimeoutMs', label: '出站超时（毫秒）', type: 'number', min: 1, max: 600000 },
    { key: 'networkMaxBodyBytes', label: '最大响应体（字节）', type: 'number', min: 1, max: 268435456 },
  ] },
]
