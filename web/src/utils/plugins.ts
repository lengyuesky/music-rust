import type { DispatchScope, IndexPlugin, IndexVersion, Plugin, PluginKind, Quality, SourceDispatchSlot, SourceInstance, SourcePlugin, SourceRole } from '../types'
import { platformName, qualityOptions, size } from './format'

export type PluginCategory = 'sources' | 'clients'

export function pluginCategory(kind: PluginKind): PluginCategory { return kind === 'service' ? 'clients' : 'sources' }
export function matchesCategory(kind: PluginKind, category: PluginCategory): boolean { return pluginCategory(kind) === category }
export function pluginHubPath(category: PluginCategory): string { return `/admin/${category}` }
export function pluginDetailPath(plugin: Pick<Plugin, 'id' | 'kind'>): string { return `${pluginHubPath(pluginCategory(plugin.kind))}/${encodeURIComponent(plugin.id)}` }

export function pluginTypeLabel(plugin: Pick<Plugin, 'kind' | 'source'>): string {
  if (plugin.kind === 'source') return plugin.source?.role === 'fallback' ? '兜底音源' : '普通音源'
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
export function installablePlugins(plugins: readonly IndexPlugin[], category: PluginCategory, installed: readonly Pick<Plugin, 'id'>[] = []): IndexPlugin[] {
  // 同时核对已安装列表，避免旧索引的 installed 标记滞后时再次安装同 ID。
  const installedIds = new Set(installed.map(plugin => plugin.id))
  return plugins.filter(plugin => matchesCategory(plugin.kind, category) && !plugin.installed && !installedIds.has(plugin.id) && compatibleVersions(plugin).length > 0)
}

// 播放调度：按「其他平台（default）」与「QQ 音乐（tx）」两份独立编排；缺失字段时兼容旧宿主按全局角色/第 1 层回退。
export const dispatchTiers = 9
export function instanceRole(plugin: Pick<SourcePlugin, 'source'>, instance: Partial<Pick<SourceInstance, 'role'>>): SourceRole {
  return instance.role === 'normal' || instance.role === 'fallback' ? instance.role : plugin.source.role
}
export function instanceTier(instance: Partial<Pick<SourceInstance, 'tier'>>): number {
  const tier = instance.tier
  return typeof tier === 'number' && Number.isInteger(tier) && tier >= 1 && tier <= dispatchTiers ? tier : 1
}
export function dispatchScopeSlot(plugin: Pick<SourcePlugin, 'source'>, instance: Partial<Pick<SourceInstance, 'role' | 'tier' | 'dispatch'>>, scope: DispatchScope = 'default'): SourceDispatchSlot {
  const slot = instance.dispatch?.[scope]
  if (slot) {
    return {
      enabled: typeof slot.enabled === 'boolean' ? slot.enabled : true,
      role: slot.role === 'normal' || slot.role === 'fallback' ? slot.role : instanceRole(plugin, instance),
      tier: typeof slot.tier === 'number' && Number.isInteger(slot.tier) && slot.tier >= 1 && slot.tier <= dispatchTiers ? slot.tier : instanceTier(instance),
    }
  }
  return { enabled: true, role: instanceRole(plugin, instance), tier: instanceTier(instance) }
}
export function dispatchPlatformInScope(platform: string, scope: DispatchScope): boolean {
  return scope === 'tx' ? platform === 'tx' : platform !== 'tx'
}
export function dispatchInstanceInScope(instance: Pick<SourceInstance, 'capabilities'>, scope: DispatchScope): boolean {
  const musicPlatforms = instance.capabilities.filter(capability => capability.actions.includes('musicUrl')).map(capability => capability.platform)
  if (scope === 'tx') return musicPlatforms.includes('tx')
  // 其他平台分区包含声明了任意非 tx 平台的实例，以及尚未声明取链能力的草稿/未就绪实例。
  return !musicPlatforms.length || musicPlatforms.some(id => id !== 'tx')
}
export type DispatchPlugin = Pick<SourcePlugin, 'id' | 'name' | 'enabled' | 'state' | 'source'> & { instances: readonly SourceInstance[] }
export interface DispatchEntry { plugin: DispatchPlugin; instance: SourceInstance; scope: DispatchScope; scopeEnabled: boolean; role: SourceRole; tier: number; inactive: string | null }
/** 不参与取链调度的原因；与宿主候选条件一致：插件与实例均启用且就绪、当前分区未排除，并声明对应分区取链能力。 */
export function dispatchInactiveReason(plugin: Pick<SourcePlugin, 'enabled' | 'state'>, instance: Pick<SourceInstance, 'enabled' | 'state' | 'capabilities'>, scope: DispatchScope = 'default', scopeEnabled = true): string | null {
  if (!plugin.enabled) return '插件已停用'
  if (plugin.state !== 'ready') return '插件未就绪'
  if (!instance.enabled) return '实例已停用'
  if (instance.state !== 'ready') return '实例未就绪'
  if (!scopeEnabled) return scope === 'tx' ? 'QQ 音乐不参与' : '其他平台不参与'
  if (!instance.capabilities.some(capability => capability.actions.includes('musicUrl') && dispatchPlatformInScope(capability.platform, scope))) return '未声明取链能力'
  return null
}
function compareDispatchEntries(a: DispatchEntry, b: DispatchEntry): number {
  return Number(!a.scopeEnabled) - Number(!b.scopeEnabled) || Number(a.role === 'fallback') - Number(b.role === 'fallback') || a.tier - b.tier || a.instance.createdAt - b.instance.createdAt || (a.instance.id < b.instance.id ? -1 : a.instance.id > b.instance.id ? 1 : 0)
}
/** 按分区展开音源实例；主力按层级展示，兜底严格按创建时间与 ID 排序。 */
export function dispatchEntries(plugins: readonly DispatchPlugin[], scope: DispatchScope = 'default'): DispatchEntry[] {
  return plugins.flatMap(plugin => plugin.instances
    .filter(instance => dispatchInstanceInScope(instance, scope))
    .map(instance => {
      const slot = dispatchScopeSlot(plugin, instance, scope)
      return {
        plugin,
        instance,
        scope,
        scopeEnabled: slot.enabled,
        role: slot.role,
        tier: slot.tier,
        inactive: dispatchInactiveReason(plugin, instance, scope, slot.enabled),
      }
    }))
    .sort(compareDispatchEntries)
}
export interface DispatchTarget { role: SourceRole; tier: number; enabled?: boolean }
export interface DispatchTierGroup { tier: number; entries: DispatchEntry[]; activeCount: number }
export interface DispatchLane { role: SourceRole; groups: DispatchTierGroup[]; nextTier: number | null; activeCount: number }
export interface DispatchMoveOption { key: string; label: string; target: DispatchTarget; current: boolean; group: 'tier' | 'role' | 'exclude' }
export function dispatchNextTier(tiers: readonly number[]): number | null {
  const next = Math.max(0, ...tiers) + 1
  return next <= dispatchTiers ? next : null
}
export function dispatchSupportsPlatform(instance: Pick<SourceInstance, 'capabilities'>, platform: string | null = null, scope: DispatchScope = 'default'): boolean {
  return instance.capabilities.some(capability => capability.actions.includes('musicUrl') && (platform ? capability.platform === platform : dispatchPlatformInScope(capability.platform, scope)))
}
export function dispatchParticipates(entry: DispatchEntry, platform: string | null = null): boolean { return !entry.inactive && dispatchSupportsPlatform(entry.instance, platform, entry.scope) }
export function dispatchPlatforms(entries: readonly DispatchEntry[], scope?: DispatchScope): string[] {
  const known = ['wy', 'tx', 'kw', 'kg', 'mg']
  const effectiveScope = scope ?? entries[0]?.scope
  const platforms = [...new Set(entries.flatMap(entry => entry.instance.capabilities
    .filter(capability => capability.actions.includes('musicUrl') && (!effectiveScope || dispatchPlatformInScope(capability.platform, effectiveScope)))
    .map(capability => capability.platform)))]
  return platforms.sort((a, b) => (known.includes(a) ? known.indexOf(a) : known.length) - (known.includes(b) ? known.indexOf(b) : known.length) || (a < b ? -1 : a > b ? 1 : 0))
}
export function dispatchPlatformCounts(entries: readonly DispatchEntry[], scope?: DispatchScope): Record<string, number> {
  const counts: Record<string, number> = {}
  const effectiveScope = scope ?? entries[0]?.scope
  for (const entry of entries) {
    if (entry.inactive) continue
    const supported = new Set(entry.instance.capabilities
      .filter(capability => capability.actions.includes('musicUrl') && (!effectiveScope || dispatchPlatformInScope(capability.platform, effectiveScope)))
      .map(capability => capability.platform))
    for (const id of supported) counts[id] = (counts[id] ?? 0) + 1
  }
  return counts
}
const shortQualityLabels: Record<Quality, string> = {
  '128k': '128k', '192k': '192k', '320k': '320k',
  flac: 'FLAC', flac24bit: '24bit', master: '母带',
  atmos: '全景声', atmos_plus: '全景声+', dolby: '杜比',
}
export function dispatchQualityShort(quality: Quality): string { return shortQualityLabels[quality] ?? quality }
export function dispatchHighestQualities(instance: Pick<SourceInstance, 'capabilities'>, platform: string | null = null, scope: DispatchScope = 'default'): Quality[] {
  const declared = new Set(instance.capabilities
    .filter(capability => capability.actions.includes('musicUrl') && (platform ? capability.platform === platform : dispatchPlatformInScope(capability.platform, scope)))
    .flatMap(capability => capability.qualities))
  const ranks: Record<Quality, number> = { '128k': 1, '192k': 2, '320k': 3, flac: 4, flac24bit: 5, master: 6, atmos: 6, atmos_plus: 6, dolby: 6 }
  const highest = Math.max(0, ...[...declared].map(quality => ranks[quality]))
  return qualityOptions.filter(option => declared.has(option.value) && ranks[option.value] === highest).map(option => option.value)
}
export function dispatchExcluded(entries: readonly DispatchEntry[]): DispatchEntry[] {
  return entries.filter(entry => !entry.scopeEnabled).sort(compareDispatchEntries)
}
export function dispatchLanes(entries: readonly DispatchEntry[], platform: string | null = null): DispatchLane[] {
  const included = entries.filter(entry => entry.scopeEnabled)
  return (['normal', 'fallback'] as const).map(role => {
    const lane = included.filter(entry => entry.role === role).sort(compareDispatchEntries)
    const tiers = [...new Set(lane.map(entry => entry.tier))]
    const groups = tiers.map(tier => {
      const items = lane.filter(entry => entry.tier === tier)
      return { tier, entries: items, activeCount: items.filter(entry => dispatchParticipates(entry, platform)).length }
    })
    return { role, groups, nextTier: dispatchNextTier(tiers), activeCount: groups.reduce((count, group) => count + group.activeCount, 0) }
  })
}
export function dispatchSummary(entries: readonly DispatchEntry[]): { total: number; normal: number; fallback: number; excluded: number; inactive: number } {
  return {
    total: entries.length,
    normal: entries.filter(entry => entry.scopeEnabled && entry.role === 'normal' && !entry.inactive).length,
    fallback: entries.filter(entry => entry.scopeEnabled && entry.role === 'fallback' && !entry.inactive).length,
    excluded: entries.filter(entry => !entry.scopeEnabled).length,
    inactive: entries.filter(entry => entry.inactive).length,
  }
}
export function dispatchSameTarget(entry: Pick<DispatchEntry, 'role' | 'tier' | 'scopeEnabled'> | DispatchTarget, target: DispatchTarget): boolean {
  const entryEnabled = 'scopeEnabled' in entry ? entry.scopeEnabled : (entry.enabled ?? true)
  const targetEnabled = target.enabled ?? true
  if (entryEnabled !== targetEnabled) return false
  if (!targetEnabled) return true
  return entry.role === target.role && entry.tier === target.tier
}
export function dispatchMoveOptions(entries: readonly DispatchEntry[], entry: DispatchEntry): DispatchMoveOption[] {
  if (!entry.scopeEnabled) {
    const restoreRoleLabel = entry.role === 'normal' ? `主力第 ${entry.tier} 层` : `兜底第 ${entry.tier} 层`
    const altRole: SourceRole = entry.role === 'normal' ? 'fallback' : 'normal'
    return [
      { key: `restore:${entry.role}:${entry.tier}`, label: `恢复参与（${restoreRoleLabel}）`, target: { role: entry.role, tier: entry.tier, enabled: true }, current: false, group: 'exclude' },
      { key: `restore:${altRole}:1`, label: altRole === 'normal' ? '恢复为主力第 1 层' : '恢复为兜底第 1 层', target: { role: altRole, tier: 1, enabled: true }, current: false, group: 'role' },
    ]
  }
  const activeEntries = entries.filter(item => item.scopeEnabled)
  const tiers = [...new Set(activeEntries.filter(item => item.role === entry.role).map(item => item.tier))].sort((a, b) => a - b)
  const next = dispatchNextTier(tiers)
  if (next !== null) tiers.push(next)
  const tierOptions: DispatchMoveOption[] = tiers.map(tier => {
    const target: DispatchTarget = { role: entry.role, tier, enabled: true }
    return { key: `${target.role}:${target.tier}`, label: `移到第 ${target.tier} 层`, target, current: dispatchSameTarget(entry, target), group: 'tier' }
  })
  const roleTarget: DispatchTarget = { role: entry.role === 'normal' ? 'fallback' : 'normal', tier: entry.tier, enabled: true }
  const excludeLabel = entry.scope === 'tx' ? '在 QQ 音乐中不参与' : '在其他平台中不参与'
  return [
    ...tierOptions,
    { key: `${roleTarget.role}:${roleTarget.tier}`, label: roleTarget.role === 'normal' ? '改为主力' : '改为兜底', target: roleTarget, current: false, group: 'role' },
    { key: 'exclude', label: excludeLabel, target: { role: entry.role, tier: entry.tier, enabled: false }, current: false, group: 'exclude' },
  ]
}
export function dispatchWithMove(entries: readonly DispatchEntry[], move: { id: string; scope: DispatchScope; target: DispatchTarget } | null): DispatchEntry[] {
  if (!move) return [...entries]
  return entries.map(entry => {
    if (entry.instance.id !== move.id || entry.scope !== move.scope) return entry
    const scopeEnabled = move.target.enabled ?? true
    return {
      ...entry,
      scopeEnabled,
      role: move.target.role,
      tier: move.target.tier,
      inactive: dispatchInactiveReason(entry.plugin, entry.instance, entry.scope, scopeEnabled),
    }
  }).sort(compareDispatchEntries)
}
export function dispatchPatchBody(scope: DispatchScope, target: DispatchTarget): { dispatch: Partial<Record<DispatchScope, SourceDispatchSlot>> } {
  return { dispatch: { [scope]: { enabled: target.enabled ?? true, role: target.role, tier: target.tier } } }
}
export function dispatchPreview(entries: readonly DispatchEntry[]): { text: string; warning: string | null } {
  const scope = entries[0]?.scope ?? 'default'
  const active = entries.filter(entry => !entry.inactive)
  const normal = active.filter(entry => entry.role === 'normal')
  const fallback = active.filter(entry => entry.role === 'fallback')
  const steps: string[] = []
  for (const tier of [...new Set(normal.map(entry => entry.tier))].sort((a, b) => a - b)) {
    const names = normal.filter(entry => entry.tier === tier).map(entry => entry.instance.name)
    steps.push(`第 ${tier} 层${names.length > 1 ? '（同时请求）' : ''}：${names.join('、')}`)
  }
  if (normal.length) steps.push('其他平台换源')
  if (fallback.length) steps.push(`兜底${fallback.length > 1 ? '（依次尝试）' : ''}：${fallback.map(entry => entry.instance.name).join('、')}`)
  const scopeText = scope === 'tx' ? ' QQ 音乐' : ''
  const warning = !active.length ? `当前没有可参与${scopeText}取链的音源实例，播放将无法取得音频。` : !normal.length ? `没有可用的${scopeText}主力音源，播放只会依次尝试兜底音源。` : null
  return { text: steps.join(' → '), warning }
}
