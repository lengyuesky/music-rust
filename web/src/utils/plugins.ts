import type { DispatchPlan, DispatchPlanItem, DispatchScope, IndexPlugin, IndexVersion, Plugin, PluginKind, Quality, Schedule, SourceDispatchSlot, SourceInstance, SourcePlugin, SourceRole, SourceStatistics } from '../types'
import { platformName, qualityOptions, size } from './format'

export type PluginCategory = 'sources' | 'clients'

export function pluginCategory(kind: PluginKind): PluginCategory { return kind === 'service' ? 'clients' : 'sources' }
export function matchesCategory(kind: PluginKind, category: PluginCategory): boolean { return pluginCategory(kind) === category }
export function pluginHubPath(category: PluginCategory): string { return `/admin/${category}` }
export function pluginDetailPath(plugin: Pick<Plugin, 'id' | 'kind'>): string { return `${pluginHubPath(pluginCategory(plugin.kind))}/${encodeURIComponent(plugin.id)}` }

export function pluginTypeLabel(plugin: Pick<Plugin, 'kind'>): string {
  // 主力还是兜底由管理员按实例指定，不是插件的属性。
  if (plugin.kind === 'source') return '音源'
  return plugin.kind === 'platform' ? '元数据平台' : '客户端服务'
}
export function pluginStatus(plugin: Pick<Plugin, 'state' | 'enabled' | 'fault' | 'manifestMissing'>): string {
  if (plugin.fault || plugin.manifestMissing) return 'fault'
  return plugin.enabled ? plugin.state : 'disabled'
}
export function isPluginTransitioning(state: string): boolean { return ['starting', 'backoff', 'stopping'].includes(state) }
export function trackPlatformFromId(trackId: string | null | undefined): string | null {
  // 与宿主一致：平台为 2–8 位小写 ID；曲目键可含连字符，不按所有连字符拆分。
  return /^tr-([a-z][a-z0-9]{1,7})-[A-Za-z0-9_-]{1,128}$/.exec(trackId?.trim() ?? '')?.[1] ?? null
}
export function instanceSupportsPlatform(instance: Pick<SourceInstance, 'capabilities'> | null | undefined, platform: string | null | undefined): boolean {
  return Boolean(platform && instance?.capabilities.some(capability => capability.platform === platform))
}
export function sourceInstanceNameDraft(plugin: Pick<SourcePlugin, 'name' | 'source'>, instance: Pick<SourceInstance, 'name'> | null = null): string {
  return instance?.name ?? (plugin.source.instance.payload ? '' : plugin.name)
}
function metadataText(value: unknown): string { return typeof value === 'string' ? value.trim().replace(/\s+/g, ' ') : '' }
export function sourceInstanceMetadata(instance: Pick<SourceInstance, 'name' | 'meta' | 'payloadBytes'>): { summary: string; scriptName: string; description: string } {
  // meta 是插件提供的任意 JSON；只读取字符串，交给模板以纯文本渲染。
  const version = metadataText(instance.meta.version)
  const author = metadataText(instance.meta.author)
  const scriptName = metadataText(instance.meta.name)
  return {
    summary: [version ? `v${version.replace(/^v/i, '')}` : '', author, instance.payloadBytes === null ? '无主体' : size(instance.payloadBytes)].filter(Boolean).join(' · '),
    scriptName: scriptName !== metadataText(instance.name) ? scriptName : '',
    description: metadataText(instance.meta.description),
  }
}
export function sourceInstanceSummary(instances: readonly Pick<SourceInstance, 'state'>[]): string {
  return instances.length ? `${instances.length} 个实例 · ${instances.filter(instance => instance.state === 'ready').length} 就绪` : '尚未配置实例'
}
type SourceCallGroup = Pick<SourceStatistics['groups'][number], 'platform' | 'action' | 'success' | 'failed' | 'cancelled'>
export function sourceMusicUrlRate(groups: readonly SourceCallGroup[] | undefined): string {
  if (!groups) return '—'
  let success = 0
  let failed = 0
  let cancelled = 0
  for (const group of groups) {
    if (group.action !== 'musicUrl') continue
    success += group.success
    failed += group.failed
    cancelled += group.cancelled
  }
  const completed = success + failed
  if (!completed) return cancelled ? `全部取消（${cancelled} 次）` : '暂无取链'
  const rate = `${(success / completed * 100).toFixed(1)}% · ${success}/${completed}`
  return cancelled ? `${rate} · 取消 ${cancelled} 次` : rate
}
export interface SourceCapabilityGroup { key: string; platforms: string[]; qualities: Quality[]; actions: string[] }
export function sourceCapabilityGroups(capabilities: readonly SourceInstance['capabilities'][number][]): SourceCapabilityGroup[] {
  const groups = new Map<string, SourceCapabilityGroup>()
  for (const capability of capabilities) {
    const qualities = qualityOptions.map(option => option.value).filter(quality => capability.qualities.includes(quality))
    const actions = [...new Set(capability.actions.filter(action => action !== 'musicUrl'))].sort()
    const key = JSON.stringify([qualities, actions])
    const group = groups.get(key)
    if (group) group.platforms.push(capability.platform)
    else groups.set(key, { key, platforms: [capability.platform], qualities, actions })
  }
  return [...groups.values()]
}
export function pluginSummary(plugin: Pick<Plugin, 'kind' | 'platform' | 'service' | 'segment' | 'rootMount'>, instances: readonly Pick<SourceInstance, 'state'>[] = []): string {
  if (plugin.kind === 'source') return sourceInstanceSummary(instances)
  if (plugin.kind === 'platform') return plugin.platform?.platforms.map(platform => platformName(platform.id, platform.name)).join(' · ') || '尚未声明元数据平台'
  const segment = plugin.segment || plugin.service?.segment
  if (!segment) return '尚未配置服务挂载'
  const roots = plugin.service?.rootPaths ?? []
  return `/${segment} · ${plugin.rootMount && roots.length ? `根路径 ${roots.join('、')}` : '仅路径段'}`
}

export function compatibleVersions(plugin: Pick<IndexPlugin, 'versions'> | null | undefined): IndexVersion[] { return plugin?.versions.filter(version => version.compatible) ?? [] }
export function matchingIndexPlugin(plugins: readonly IndexPlugin[], plugin: Pick<Plugin, 'id' | 'kind'>): IndexPlugin | undefined { return plugins.find(item => item.id === plugin.id && item.kind === plugin.kind) }
export function pluginUpdateVersion(plugin: Pick<Plugin, 'id' | 'kind' | 'version'>, entry?: IndexPlugin): string | null {
  // 宿主按 SemVer 比较版本。索引与已安装列表来自两次读取，版本不一致时等待重新检查。
  if (!entry?.installed || !entry.updateAvailable || entry.id !== plugin.id || entry.kind !== plugin.kind) return null
  if (entry.installedKind !== plugin.kind || entry.installedVersion !== plugin.version) return null
  const latest = entry.latestCompatibleVersion
  if (!latest || latest === plugin.version) return null
  return entry.versions.some(item => item.version === latest && item.compatible && item.updateAvailable) ? latest : null
}
export function installablePlugins(plugins: readonly IndexPlugin[], category: PluginCategory, installed: readonly Pick<Plugin, 'id'>[] = []): IndexPlugin[] {
  // 同时核对已安装列表，避免旧索引的 installed 标记滞后时再次安装同 ID。
  const installedIds = new Set(installed.map(plugin => plugin.id))
  return plugins.filter(plugin => matchesCategory(plugin.kind, category) && !plugin.installed && !installedIds.has(plugin.id) && compatibleVersions(plugin).length > 0)
}

// 播放调度：QQ 音乐（tx）单独一套设置，其余平台共用一套（default）；谁先谁后只看宿主返回的结果。
export type DispatchPlugin = Pick<SourcePlugin, 'id' | 'name' | 'enabled' | 'state'> & { instances: readonly SourceInstance[] }
type DispatchPluginState = Pick<SourcePlugin, 'enabled' | 'state'>
type DispatchInstance = Pick<SourceInstance, 'enabled' | 'state' | 'capabilities' | 'dispatch'>
export function dispatchScope(platform: string): DispatchScope { return platform === 'tx' ? 'tx' : 'default' }
export function dispatchScopeText(scope: DispatchScope): string { return scope === 'tx' ? '只影响 QQ 音乐' : '影响 QQ 音乐以外的所有平台' }
/** 没有保存过设置的实例都是主力；兜底只能由管理员指定，不看插件清单。 */
export function dispatchSlot(instance: Pick<SourceInstance, 'dispatch'>, scope: DispatchScope): SourceDispatchSlot {
  const slot = instance.dispatch?.[scope]
  return { enabled: slot?.enabled ?? true, role: slot?.role ?? 'normal' }
}
export function dispatchSupports(instance: Pick<SourceInstance, 'capabilities'>, platform: string): boolean {
  return instance.capabilities.some(capability => capability.platform === platform && capability.actions.includes('musicUrl'))
}
/** 没有参与当前平台取链的原因；能参与时返回 null。 */
export function dispatchExcludedReason(plugin: DispatchPluginState, instance: DispatchInstance, platform: string): string | null {
  if (!plugin.enabled) return '插件已停用'
  if (plugin.state !== 'ready') return '插件未就绪'
  if (!instance.enabled) return '实例已停用'
  if (instance.state !== 'ready') return '实例未就绪'
  if (!dispatchSlot(instance, dispatchScope(platform)).enabled) return '已设为不参与'
  return dispatchSupports(instance, platform) ? null : '不支持此平台'
}
type SourceSchedule = Pick<Schedule, 'platform' | 'action' | 'retryUntil' | 'coolingUntil'>
export function sourceMusicUrlNotices(plugin: DispatchPluginState, instance: DispatchInstance, schedules: readonly SourceSchedule[], now: number) {
  const notices: { platform: string; status: string; until: number }[] = []
  for (const { platform, action, retryUntil, coolingUntil } of schedules) {
    if (action !== 'musicUrl' || dispatchExcludedReason(plugin, instance, platform)) continue
    if (dispatchSlot(instance, dispatchScope(platform)).role !== 'normal') continue
    // 硬暂停期间优先显示暂停，期满后再显示仍有效的软冷却。
    if (retryUntil > now) notices.push({ platform, status: '暂停', until: retryUntil })
    else if (coolingUntil > now) notices.push({ platform, status: '冷却', until: coolingUntil })
  }
  return notices
}
const knownPlatforms = ['wy', 'tx', 'kw', 'kg', 'mg']
export function dispatchPlatforms(plugins: readonly DispatchPlugin[]): string[] {
  const rank = (id: string) => { const index = knownPlatforms.indexOf(id); return index < 0 ? knownPlatforms.length : index }
  return [...new Set(plugins.flatMap(plugin => plugin.instances.flatMap(instance => instance.capabilities.filter(capability => capability.actions.includes('musicUrl')).map(capability => capability.platform))))]
    .sort((a, b) => rank(a) - rank(b) || (a < b ? -1 : a > b ? 1 : 0))
}
export function dispatchAvailableCount(plugins: readonly DispatchPlugin[], platform: string): number {
  return plugins.reduce((count, plugin) => count + plugin.instances.filter(instance => dispatchExcludedReason(plugin, instance, platform) === null).length, 0)
}
export interface DispatchOther { plugin: DispatchPlugin; instance: SourceInstance; reason: string }
/** 宿主没有排进来的实例。声明过取链能力但与此平台无关的实例不列出，免得干扰。 */
export function dispatchOthers(plugins: readonly DispatchPlugin[], plan: DispatchPlan): DispatchOther[] {
  const planned = new Set([...plan.normal, ...plan.paused, ...plan.fallback].map(item => item.instanceId))
  return plugins.flatMap(plugin => plugin.instances.flatMap(instance => {
    if (planned.has(instance.id)) return []
    const declared = instance.capabilities.some(capability => capability.actions.includes('musicUrl'))
    if (!dispatchSupports(instance, plan.platform) && (declared || instance.state === 'ready')) return []
    const reason = dispatchExcludedReason(plugin, instance, plan.platform) ?? `没有 ${qualityName(plan.quality)} 及以下的音质`
    return [{ plugin, instance, reason }]
  }))
}
export interface DispatchBatch { startMs: number | null; items: { item: DispatchPlanItem; order: number }[] }
/** 把相同启动时刻的相邻音源归为一批，保持宿主给出的先后。 */
export function dispatchBatches(items: readonly DispatchPlanItem[]): DispatchBatch[] {
  const batches: DispatchBatch[] = []
  items.forEach((item, index) => {
    const last = batches.at(-1)
    const entry = { item, order: index + 1 }
    if (last && last.startMs === item.startMs) last.items.push(entry)
    else batches.push({ startMs: item.startMs, items: [entry] })
  })
  return batches
}
function secondsText(ms: number): string { return String(ms / 1000) }
export function dispatchBatchTitle(startMs: number | null): string {
  return startMs === null ? '等空位' : startMs <= 0 ? '立即' : `${secondsText(startMs)} 秒后`
}
export function dispatchBatchHint(startMs: number | null): string {
  return startMs === null ? '等待前面的请求释放名额' : startMs <= 0 ? '首批请求' : `若前面的音源一直未返回地址，预计在 ${secondsText(startMs)} 秒后请求。前面失败时可提前补位`
}
/** 剩余时间向上取整；已经到点返回 null。 */
export function dispatchRemaining(until: number | null, now: number): string | null {
  const seconds = Math.ceil(((until ?? 0) - now) / 1000)
  if (seconds <= 0) return null
  if (seconds < 60) return `${seconds} 秒`
  const minutes = Math.ceil(seconds / 60)
  if (minutes < 60) return `${minutes} 分`
  return minutes % 60 ? `${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分` : `${minutes / 60} 小时`
}
export type DispatchTone = 'good' | 'idle' | 'unstable' | 'checking' | 'paused' | 'off'
/** 状态同时给出形状和文字，不只靠颜色区分。 */
export function dispatchStatus(item: DispatchPlanItem, role: SourceRole, now: number): { tone: DispatchTone; text: string } {
  if (item.state === 'backoff' || item.state === 'quarantined') {
    const remaining = dispatchRemaining(item.until, now)
    return { tone: 'paused', text: remaining ? `${item.state === 'backoff' ? '限流' : '隔离'} ${remaining}` : '正在确认是否恢复' }
  }
  if (role === 'fallback') return { tone: 'idle', text: '主力拿不到时才会用' }
  if (item.state === 'degraded') return { tone: 'unstable', text: '最近失败较多，先排在后面' }
  if (item.state === 'halfOpen') return { tone: 'checking', text: '暂停刚结束，先试一次再恢复' }
  return item.samples ? { tone: 'good', text: '正常' } : { tone: 'idle', text: '还没有播放记录' }
}
function scopePlace(scope: DispatchScope): string { return scope === 'tx' ? 'QQ 音乐' : 'QQ 音乐以外的平台' }
export function dispatchRoleSaved(role: SourceRole, scope: DispatchScope): string { return `已设为${role === 'fallback' ? '兜底' : '主力'}（${scopePlace(scope)}）` }
export interface DispatchAction { key: string; label: string; slot: SourceDispatchSlot; success: string }
export function dispatchActions(slot: SourceDispatchSlot, scope: DispatchScope): DispatchAction[] {
  if (!slot.enabled) return [{ key: 'restore', label: '恢复参与', slot: { ...slot, enabled: true }, success: `已恢复参与（${scopePlace(scope)}）` }]
  const role: SourceRole = slot.role === 'normal' ? 'fallback' : 'normal'
  return [
    { key: role, label: role === 'fallback' ? '设为兜底' : '设为主力', slot: { enabled: true, role }, success: dispatchRoleSaved(role, scope) },
    { key: 'exclude', label: '不参与', slot: { ...slot, enabled: false }, success: `已设为不参与（${scopePlace(scope)}）` },
  ]
}
export function dispatchPatchBody(scope: DispatchScope, slot: SourceDispatchSlot): { dispatch: Partial<Record<DispatchScope, SourceDispatchSlot>> } {
  return { dispatch: { [scope]: { enabled: slot.enabled, role: slot.role } } }
}
/** 只多出一个时直接显示，不用“+1”占同样的位置。 */
export function dispatchVisible(total: number, limit: number, expanded: boolean): number { return expanded || total <= limit + 1 ? total : limit }
const qualityRanks: Record<Quality, number> = { '128k': 1, '192k': 2, '320k': 3, flac: 4, flac24bit: 5, master: 6, atmos: 6, atmos_plus: 6, dolby: 6 }
export function qualityName(quality: Quality): string { return qualityOptions.find(option => option.value === quality)?.label.split(' · ')[0] ?? quality }
/** 实例在某平台声明的最高音质；母带、全景声等同档并列时全部列出。 */
export function dispatchHighestQualities(instance: Pick<SourceInstance, 'capabilities'>, platform: string): Quality[] {
  const declared = new Set(instance.capabilities
    .filter(capability => capability.platform === platform && capability.actions.includes('musicUrl'))
    .flatMap(capability => capability.qualities))
  const highest = Math.max(0, ...[...declared].map(quality => qualityRanks[quality]))
  return qualityOptions.map(option => option.value).filter(quality => declared.has(quality) && qualityRanks[quality] === highest)
}
