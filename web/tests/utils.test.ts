import { describe, expect, it, vi } from 'vitest'
import { activeLyric, combineLyrics, parseLrc } from '../src/utils/lrc'
import { coverTier, coverUrl, returnTarget, safeExternalUrl, serviceUrls, streamUrl } from '../src/utils/urls'
import { fieldDraft, isSecretSet, serializeFields, validateFields } from '../src/utils/fields'
import { shouldCheckPayloadUpdate } from '../src/utils/files'
import { addListeningInterval, beijingDay } from '../src/utils/progress'
import { settingDefaults, settingGroups } from '../src/settings'
import { compatibleVersions, dispatchActiveCount, dispatchCanMove, dispatchEntries, dispatchHighestQualities, dispatchInstanceParticipates, dispatchLanes, dispatchMatches, dispatchMoveInstances, dispatchMoveOptions, dispatchNextTier, dispatchParticipates, dispatchPlatformCounts, dispatchPlatforms, dispatchPluginHighestQualities, dispatchPreview, dispatchQualityShort, dispatchSameTarget, dispatchSaveMove, dispatchSummary, dispatchWithMove, instanceRole, instanceTier, installablePlugins, instanceSupportsPlatform, isPluginTransitioning, matchesCategory, matchingIndexPlugin, pluginCategory, pluginDetailPath, pluginHubPath, pluginStatus, pluginSummary, pluginTypeLabel, sourceCapabilityGroups, sourceInstanceMetadata, sourceInstanceNameDraft, sourceInstanceSummary, trackPlatformFromId } from '../src/utils/plugins'
import { label, platformName, playlistOptionLabel } from '../src/utils/format'
import type { FieldSpec, FieldValue, IndexPlugin, Playlist, PluginKind, SourceInstance, SourceManifest } from '../src/types'

describe('LRC 时间戳与多语言对齐', () => {
  it('解析分秒、三位毫秒、重复时间与小时', () => { expect(parseLrc('[01:02.3][00:02.025]同一句\n[1:02:03.45]另一句')).toEqual([{ at: 2025, text: '同一句' }, { at: 62300, text: '同一句' }, { at: 3723450, text: '另一句' }]) })
  it('保留偏移意义、过滤元信息和空标签', () => { expect(parseLrc('[ar:歌手]\n[offset:-500]\n[00:00.20]\n[00:00.30]开头\n[00:01.00]下一句')).toEqual([{ at: 0, text: '开头' }, { at: 500, text: '下一句' }]) })
  it('非法秒数不制造时间行', () => { expect(parseLrc('[00:99.00]非法')).toEqual([]); expect(parseLrc(null)).toEqual([]) })
  it('500ms 匹配窗口包含边界并排除超出边界的候选', () => { const lines = combineLyrics({ lyric: '[00:01.000]一\n[00:03.000]二\n[00:04.000]三', tlyric: '[00:00.499]过早\n[00:01.500]边界\n[00:02.501]超界', rlyric: null, lxlyric: null }); expect(lines.map(line => line.translation)).toEqual(['边界', '超界', undefined]) })
  it('合并原文、翻译和罗马音，按当前进度定位', () => { const lines = combineLyrics({ lyric: '[00:01.00]原文\n[00:03]下一句', tlyric: '[00:01.00]翻译', rlyric: '[00:01.10]罗马音', lxlyric: null }); expect(lines[0]).toMatchObject({ translation: '翻译', romanization: '罗马音' }); expect(activeLyric(lines, 999)).toBe(-1); expect(activeLyric(lines, 1000)).toBe(0); expect(activeLyric(lines, 4000)).toBe(1) })
})
describe('同源地址、封面目标与登录回跳', () => {
  it('实际路径段始终开放，根挂载关闭时不展示根路径', () => { expect(serviceUrls('https://music.invalid:8443/web/', { segment: 'subsonic', rootMount: false, rootPaths: ['/rest'] })).toEqual(['https://music.invalid:8443/subsonic']) })
  it('根挂载按清单拼接，去重并拒绝协议相对地址', () => { expect(serviceUrls('https://music.invalid', { segment: 'fnmusic', rootMount: true, rootPaths: ['/music', '/fnmusic', '//evil.invalid'] })).toEqual(['https://music.invalid/fnmusic', 'https://music.invalid/music']) })
  it('HTTPS 取流主动传 secure=1，音质按需发送', () => { expect(streamUrl('tr-aa-a/b', 'flac', 'https:')).toBe('/web/api/stream/tr-aa-a%2Fb?secure=1&quality=flac'); expect(streamUrl('tr-aa-id', '', 'http:')).toBe('/web/api/stream/tr-aa-id') })
  it('封面尺寸归入后端缓存友好的三档', () => { expect([20, 48, 49, 120, 121, 300, 4096].map(coverTier)).toEqual([48, 48, 96, 96, 300, 300, 300]) })
  it('封面 target 使用 URL 编码 JSON 而非手拼', () => { const url = coverUrl({ trackId: 'tr-aa-一&二' }, 64); const query = new URL(url, 'https://host.invalid').searchParams; expect(JSON.parse(query.get('target')!)).toEqual({ trackId: 'tr-aa-一&二' }); expect(query.get('size')).toBe('64') })
  it('回跳只接受应用内路径', () => { expect(returnTarget('/web/playlists/pl-x?tab=tracks')).toBe('/playlists/pl-x?tab=tracks'); for (const value of ['//evil.invalid', '/web//evil.invalid', 'https://evil.invalid', '/login', '/login#keys', '/web/login/extra', '/api/auth/me', '/api?token=x', '/\\evil.invalid', null]) expect(returnTarget(value)).toBe('/discover') })
})
const schema: FieldSpec[] = [{ key: 'secret', label: '密钥', type: 'secret', required: true, default: null }, { key: 'limit', label: '数量', type: 'number', required: false, default: 3, min: 1, max: 10 }, { key: 'enabled', label: '开关', type: 'boolean', required: false, default: true }, { key: 'mode', label: '模式', type: 'select', required: false, default: 'auto', options: [{ label: '自动', value: 'auto' }] }]
describe('动态表单 secret 补丁', () => {
  it('脱敏对象不进入可编辑明文，空密钥保留已有值', () => { const saved = { secret: { isSet: true }, limit: 4 }; const draft = fieldDraft(schema, saved); expect(draft.secret).toBe(''); expect(serializeFields(schema, draft, saved)).toEqual({}); expect(validateFields(schema, draft, saved, new Set())).toBeNull(); expect(isSecretSet(saved.secret)).toBe(true) })
  it('修改密钥提交字符串，清除必须提交 null，不回写 isSet', () => { const saved = { secret: { isSet: true } }; const draft = fieldDraft(schema, saved); draft.secret = '新密钥'; expect(serializeFields(schema, draft, saved)).toEqual({ secret: '新密钥' }); expect(serializeFields(schema, draft, saved, new Set(['secret']))).toEqual({ secret: null }) })
  it('必填未设置密钥提示缺失，显式清除仍交给宿主验证', () => { const draft = fieldDraft(schema, {}); expect(validateFields(schema, draft, {}, new Set())).toBe('请填写密钥'); expect(validateFields(schema, draft, { secret: { isSet: true } }, new Set(['secret']))).toBeNull() })
  it('布尔 false、数字变更和新建默认值保持正确类型', () => { const saved = { secret: { isSet: true } }; const draft = fieldDraft(schema, saved); draft.enabled = false; draft.limit = 5; expect(serializeFields(schema, draft, saved)).toEqual({ limit: 5, enabled: false }); expect(serializeFields(schema, fieldDraft(schema, {}), {}, new Set(), true)).toEqual({ limit: 3, enabled: true, mode: 'auto' }) })
  it('字段白名单与数值范围有效', () => { const draft: Record<string, FieldValue> = { ...fieldDraft(schema, { secret: { isSet: true } }), injected: '不能写入' }; draft.limit = 100; expect(validateFields(schema, draft, { secret: { isSet: true } }, new Set())).toContain('数量'); expect(serializeFields(schema, draft, { secret: { isSet: true } })).not.toHaveProperty('injected') })
})
describe('音源 URL 首配与更新检查', () => {
  it('空白唯一草稿和新实例直接采用宿主首配结果，已有主体才追加检查', () => {
    expect(shouldCheckPayloadUpdate(null, 'url')).toBe(false)
    expect(shouldCheckPayloadUpdate(undefined, 'url')).toBe(false)
    expect(shouldCheckPayloadUpdate(128, 'url')).toBe(true)
    expect(shouldCheckPayloadUpdate(128, 'file')).toBe(false)
    expect(shouldCheckPayloadUpdate(128, 'keep')).toBe(false)
  })
})
describe('实测收听分日与设置覆盖', () => {
  it('固定 UTC+8 跨午夜拆分累计，而非浏览器时区', () => { const from = Date.parse('2025-06-10T15:59:30Z'); const days: Record<string, number> = {}; addListeningInterval(days, from, from + 120000); expect(days).toEqual({ '2025-06-10': 30000, '2025-06-11': 90000 }); expect(beijingDay(from)).toBe('2025-06-10') })
  it('连续区间累加，暂停或逆序区间不增加时长', () => { const days: Record<string, number> = {}; const at = Date.parse('2025-06-11T00:00:00Z'); addListeningInterval(days, at, at + 1000); addListeningInterval(days, at + 5000, at + 6000); addListeningInterval(days, at + 7000, at); expect(days).toEqual({ '2025-06-11': 2000 }) })
  it('系统设置全部 24 项分组且没有遗漏或重复', () => { const keys = settingGroups.flatMap(group => group.fields.map(field => field.key)); expect(keys).toHaveLength(24); expect(new Set(keys).size).toBe(24); expect([...keys].sort()).toEqual(Object.keys(settingDefaults).sort()) })
})

const sourceManifest: SourceManifest = { role: 'normal', instances: 'multiple', instance: { payload: null, fields: [] } }
function indexed(id: string, kind: PluginKind, patch: Partial<IndexPlugin> = {}): IndexPlugin {
  return { id, kind, name: id, description: '', installed: false, installedVersion: null, installedKind: null, latestCompatibleVersion: '1.0.0', updateAvailable: false, versions: [{ version: '1.0.0', protocol: 1, url: 'https://plugins.invalid/package.tar.gz', sha256: '0'.repeat(64), size: 1024, compatible: true, updateAvailable: false }], ...patch }
}
describe('插件分类目录与详情路径', () => {
  it('音源与元数据归入音源目录，服务归入客户端目录', () => {
    expect(pluginCategory('source')).toBe('sources'); expect(pluginCategory('platform')).toBe('sources'); expect(pluginCategory('service')).toBe('clients')
    expect(pluginHubPath('sources')).toBe('/admin/sources'); expect(pluginHubPath('clients')).toBe('/admin/clients')
  })
  it('两个目录严格按插件 kind 分组，互不混入', () => {
    expect(['source', 'platform', 'service'].filter(kind => matchesCategory(kind as PluginKind, 'sources'))).toEqual(['source', 'platform'])
    expect(['source', 'platform', 'service'].filter(kind => matchesCategory(kind as PluginKind, 'clients'))).toEqual(['service'])
  })
  it('index 与 services 合法 ID 仍指向对应插件详情', () => {
    expect(pluginDetailPath({ id: 'index', kind: 'platform' })).toBe('/admin/sources/index')
    expect(pluginDetailPath({ id: 'services', kind: 'service' })).toBe('/admin/clients/services')
    expect(pluginDetailPath({ id: 'lx', kind: 'source' })).toBe('/admin/sources/lx')
  })
  it('详情 ID 按单一路径段编码，不能注入查询或其他路由', () => {
    expect(pluginDetailPath({ id: 'a/b?x#y', kind: 'service' })).toBe('/admin/clients/a%2Fb%3Fx%23y')
    expect(pluginDetailPath({ id: '音源', kind: 'source' })).toBe('/admin/sources/%E9%9F%B3%E6%BA%90')
  })
  it('已安装卡片区分普通音源、兜底音源、平台和客户端服务', () => {
    expect(pluginTypeLabel({ kind: 'source', source: sourceManifest })).toBe('普通音源')
    expect(pluginTypeLabel({ kind: 'source', source: { ...sourceManifest, role: 'fallback' } })).toBe('兜底音源')
    expect(pluginTypeLabel({ kind: 'platform', source: null })).toBe('元数据平台')
    expect(pluginTypeLabel({ kind: 'service', source: null })).toBe('客户端服务')
  })
  it('故障或清单损坏不能误显示为就绪，停用也不宣称可连接', () => {
    const plugin = { state: 'ready', enabled: true, fault: false, manifestMissing: false }
    expect(pluginStatus(plugin)).toBe('ready'); expect(pluginStatus({ ...plugin, enabled: false })).toBe('disabled')
    expect(pluginStatus({ ...plugin, fault: true })).toBe('fault'); expect(pluginStatus({ ...plugin, manifestMissing: true })).toBe('fault')
  })
  it('仅启动、退避和停止中的插件需要三秒轮询', () => {
    for (const state of ['starting', 'backoff', 'stopping']) expect(isPluginTransitioning(state)).toBe(true)
    for (const state of ['ready', 'disabled', 'fault']) expect(isPluginTransitioning(state)).toBe(false)
  })
})
describe('索引可安装与升级候选', () => {
  it('兼容版本选择器过滤不兼容版本且不修改原索引', () => {
    const plugin = indexed('lx', 'source'); plugin.versions.push({ ...plugin.versions[0]!, version: '2.0.0', compatible: false })
    expect(compatibleVersions(plugin).map(version => version.version)).toEqual(['1.0.0']); expect(plugin.versions).toHaveLength(2)
    expect(compatibleVersions(undefined)).toEqual([])
  })
  it('目录只显示本分类、尚未安装且有兼容版本的插件', () => {
    const plugins = [indexed('source-a', 'source'), indexed('platform-a', 'platform'), indexed('service-a', 'service'), indexed('installed', 'source', { installed: true }), indexed('incompatible', 'source', { versions: [] })]
    expect(installablePlugins(plugins, 'sources').map(plugin => plugin.id)).toEqual(['source-a', 'platform-a'])
    expect(installablePlugins(plugins, 'clients').map(plugin => plugin.id)).toEqual(['service-a'])
  })
  it('索引 installed 标记滞后时仍排除已安装同 ID，包括跨类型冲突', () => {
    const plugins = [indexed('collision', 'service'), indexed('new', 'service')]
    expect(installablePlugins(plugins, 'clients', [{ id: 'collision' }]).map(plugin => plugin.id)).toEqual(['new'])
    expect(plugins[0]?.installed).toBe(false)
  })
  it('更新徽标与升级只能匹配同 ID 且同 kind 的索引项', () => {
    const plugins = [indexed('same', 'service'), indexed('different', 'source')]
    expect(matchingIndexPlugin(plugins, { id: 'same', kind: 'source' })).toBeUndefined()
    expect(matchingIndexPlugin(plugins, { id: 'same', kind: 'service' })).toBe(plugins[0])
  })
})
describe('测试取链的平台识别与实例支持校验', () => {
  const instance: Pick<SourceInstance, 'capabilities'> = { capabilities: ['wy', 'tx', 'kg'].map(platform => ({ platform, actions: ['musicUrl'], qualities: [] })) }
  it('从宿主曲目 ID 识别五个常见平台', () => {
    for (const platform of ['wy', 'tx', 'kw', 'kg', 'mg']) expect(trackPlatformFromId(`tr-${platform}-123`)).toBe(platform)
  })
  it('支持合法自定义平台，曲目键里的连字符和下划线不影响识别', () => {
    expect(trackPlatformFromId('tr-ab12-A-b_C-9')).toBe('ab12')
    expect(trackPlatformFromId('tr-wy-a-b-c')).toBe('wy')
  })
  it('与表单提交一致，忽略曲目 ID 两端空白', () => {
    expect(trackPlatformFromId('  tr-tx-ABC123\n')).toBe('tx')
  })
  it('未知或损坏 ID 不制造平台不支持的误报', () => {
    for (const id of [null, undefined, '', '123', 'lb-wy-123', 'tr-wy', 'tr-wy-', 'tr-WY-1', 'tr-w-1', 'tr-123-1', 'tr-wy-a/b', 'tr-wy-a?b', 'tr-wy-a b']) expect(trackPlatformFromId(id)).toBeNull()
  })
  it('平台和曲目键长度边界与宿主一致', () => {
    expect(trackPlatformFromId(`tr-abcdefgh-${'A'.repeat(128)}`)).toBe('abcdefgh')
    expect(trackPlatformFromId('tr-abcdefghi-1')).toBeNull()
    expect(trackPlatformFromId(`tr-wy-${'A'.repeat(129)}`)).toBeNull()
  })
  it('仅按当前实例能力判断，ChKSz 不支持酷我和咪咕', () => {
    for (const platform of ['wy', 'tx', 'kg']) expect(instanceSupportsPlatform(instance, platform)).toBe(true)
    for (const platform of ['kw', 'mg', 'custom', 'WY']) expect(instanceSupportsPlatform(instance, platform)).toBe(false)
    expect(instance.capabilities.map(capability => capability.platform)).toEqual(['wy', 'tx', 'kg'])
  })
  it('未读取实例、空能力和未知曲目平台不被当作支持', () => {
    expect(instanceSupportsPlatform(null, 'wy')).toBe(false)
    expect(instanceSupportsPlatform(undefined, 'wy')).toBe(false)
    expect(instanceSupportsPlatform({ capabilities: [] }, 'wy')).toBe(false)
    for (const platform of [null, undefined, '']) expect(instanceSupportsPlatform(instance, platform)).toBe(false)
  })
})
describe('插件轻量摘要与中文能力', () => {
  it('音源实例摘要只聚合数量与就绪数量，空实例有清晰提示', () => {
    expect(sourceInstanceSummary([])).toBe('尚未配置实例')
    expect(sourceInstanceSummary([{ state: 'ready' }, { state: 'disabled' }])).toBe('2 个实例 · 1 就绪')
  })
  it('元数据摘要以中文展示提供的平台，未知平台保留声明名', () => {
    const plugin = { kind: 'platform' as const, platform: { platforms: ['wy', 'tx', 'kw', 'kg', 'mg'].map(id => ({ id, name: id, capabilities: [] })) }, service: null, segment: null, rootMount: false }
    expect(pluginSummary(plugin)).toBe('网易云 · QQ 音乐 · 酷我 · 酷狗 · 咪咕')
    expect(platformName('custom', '自定义平台')).toBe('自定义平台'); expect(platformName('custom')).toBe('custom')
  })
  it('服务摘要使用实际路径段，根路径关闭时不标记根地址', () => {
    const plugin = { kind: 'service' as const, platform: null, service: { segment: 'subsonic', rootPaths: ['/rest'], label: '' }, segment: 'custom', rootMount: true }
    expect(pluginSummary(plugin)).toBe('/custom · 根路径 /rest')
    expect(pluginSummary({ ...plugin, rootMount: false })).toBe('/custom · 仅路径段')
  })
  it('完整映射元数据能力，未认识的能力仍保留原文', () => {
    expect(['search.tracks', 'search.artists', 'search.albums', 'track', 'boards', 'songlists', 'artist', 'artist.albums', 'album', 'lyric', 'pic'].map(label)).toEqual(['歌曲搜索', '歌手搜索', '专辑搜索', '曲目详情', '排行榜', '歌单', '歌手详情', '歌手专辑', '专辑详情', '歌词', '封面图片'])
    expect(label('future.capability')).toBe('future.capability')
  })
})
describe('音源实例名称草稿与脚本元数据', () => {
  const scriptPlugin = { name: '洛雪音源', source: { ...sourceManifest, instance: { payload: { label: '脚本', accept: ['.js'], maxBytes: 1048576, urlImport: true }, fields: [] } } }
  it('带主体的新实例默认留空，已有实例保留名称及显式空串', () => {
    expect(sourceInstanceNameDraft(scriptPlugin)).toBe('')
    expect(sourceInstanceNameDraft(scriptPlugin, { name: '已识别音源' })).toBe('已识别音源')
    expect(sourceInstanceNameDraft(scriptPlugin, { name: '' })).toBe('')
  })
  it('没有主体的插件可以默认使用插件名称，编辑仍保留自定义名称', () => {
    const plugin = { name: 'ChKSz', source: sourceManifest }
    expect(sourceInstanceNameDraft(plugin)).toBe('ChKSz')
    expect(sourceInstanceNameDraft(plugin, { name: '个人兜底' })).toBe('个人兜底')
  })
  it('组合版本、作者与主体大小，自定义名称保留脚本名和简介', () => {
    const instance = { name: '我的常用音源', payloadBytes: 27 * 1024, meta: { name: '脚本音源', version: '1.3.0', author: 'SVIP', description: '脚本简介' } }
    expect(sourceInstanceMetadata(instance)).toEqual({ summary: 'v1.3.0 · SVIP · 27.0 KiB', scriptName: '脚本音源', description: '脚本简介' })
    expect(instance.meta.version).toBe('1.3.0')
  })
  it('自动识别名称不重复展示，已有 v 前缀与空白元数据正确处理', () => {
    expect(sourceInstanceMetadata({ name: '脚本音源', payloadBytes: 1024, meta: { name: ' 脚本音源 ', version: ' v1.3.0 ', author: ' ', description: ' 第一行\n  第二行 ' } })).toEqual({ summary: 'v1.3.0 · 1.0 KiB', scriptName: '', description: '第一行 第二行' })
  })
  it('元数据缺失时保持主体摘要，不制造空分隔符', () => {
    expect(sourceInstanceMetadata({ name: '待配置', payloadBytes: null, meta: {} })).toEqual({ summary: '无主体', scriptName: '', description: '' })
    expect(sourceInstanceMetadata({ name: '音源', payloadBytes: 0, meta: {} }).summary).toBe('0 B')
  })
  it('将平台能力按相同音质和附加动作合并，缩短实例卡片', () => {
    const groups = sourceCapabilityGroups([
      { platform: 'wy', actions: ['musicUrl'], qualities: ['flac', '320k'] },
      { platform: 'tx', actions: ['musicUrl'], qualities: ['320k', 'flac'] },
      { platform: 'kw', actions: ['musicUrl', 'lyric'], qualities: [] },
    ])
    expect(groups.map(({ platforms, qualities, actions }) => ({ platforms, qualities, actions }))).toEqual([
      { platforms: ['wy', 'tx'], qualities: ['320k', 'flac'], actions: [] },
      { platforms: ['kw'], qualities: [], actions: ['lyric'] },
    ])
  })
  it('任意 JSON 中的非字符串字段不误显示为对象或数字', () => {
    expect(sourceInstanceMetadata({ name: '音源', payloadBytes: 256, meta: { name: 123, version: false, author: { name: '作者' }, description: ['简介'] } })).toEqual({ summary: '256 B', scriptName: '', description: '' })
  })
  it('脚本提供的 HTML 字符串保留为纯文本，不解析或拼接成 HTML', () => {
    const description = '<img src=x onerror=alert(1)>'
    expect(sourceInstanceMetadata({ name: '音源', payloadBytes: null, meta: { description } }).description).toBe(description)
  })
})
describe('插件主页安全外链', () => {
  it('仅 HTTP(S) 完整外链可以点击，仍保留查询和片段', () => {
    expect(safeExternalUrl('https://plugins.invalid/docs?a=1#config')).toBe('https://plugins.invalid/docs?a=1#config')
    expect(safeExternalUrl('http://plugins.invalid')).toBe('http://plugins.invalid/')
  })
  it('脚本、协议相对、凭据和其他协议仅作为纯文本显示', () => {
    for (const value of ['javascript:alert(1)', 'data:text/html,test', '//plugins.invalid', '/docs', 'https://user:pass@plugins.invalid', 'file:///tmp/plugin', '', null, undefined]) expect(safeExternalUrl(value)).toBeNull()
  })
})
describe('音源播放调度预览', () => {
  function source(id: string, name: string, createdAt: number, patch: Partial<SourceInstance> = {}): SourceInstance {
    return { id, pluginId: 'lx', name, enabled: true, payloadBytes: null, fields: {}, fingerprint: 'f', meta: {}, capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['320k'] }], state: 'ready', error: null, url: null, autoUpdate: false, lastCheckedAt: null, updateResult: null, updateError: null, retryAt: null, nextCheckAt: null, createdAt, updatedAt: createdAt, ...patch }
  }
  function plugin(id: string, role: 'normal' | 'fallback', instances: SourceInstance[], patch: { enabled?: boolean; state?: string; name?: string } = {}) {
    return { id, name: id, enabled: true, state: 'ready', source: { ...sourceManifest, role }, instances: instances.map(instance => ({ ...instance, pluginId: id })), ...patch }
  }
  it('字段缺失或非法时按插件默认角色与第 1 层处理', () => {
    const fallback = { source: { ...sourceManifest, role: 'fallback' as const } }
    expect(instanceRole(fallback, {})).toBe('fallback'); expect(instanceRole(fallback, { role: 'normal' })).toBe('normal')
    expect(instanceRole(fallback, { role: 'other' as never })).toBe('fallback')
    for (const tier of [undefined, 0, 10, 1.5, Number.NaN]) expect(instanceTier({ tier })).toBe(1)
    expect(instanceTier({ tier: 9 })).toBe(9)
  })
  it('主力按层级合并，同层标注同时请求，之后跨平台换源再兜底', () => {
    const entries = dispatchEntries([
      plugin('lx', 'normal', [source('c', 'C', 3, { tier: 2 }), source('b', 'B', 2), source('a', 'A', 1)]),
      plugin('chksz', 'fallback', [source('k', 'ChKSz', 0)]),
    ])
    expect(entries.map(entry => entry.plugin.id)).toEqual(['lx', 'chksz'])
    expect(entries[0]).toMatchObject({ role: 'normal', tier: 1, mixed: true, createdAt: 1 })
    expect(entries[0]!.instances.map(item => item.instance.id)).toEqual(['a', 'b', 'c'])
    expect(dispatchPreview(entries)).toEqual({ text: '第 1 层（同时请求）：lx（2 个实例） → 第 2 层：lx（1 个实例） → 其他平台换源 → 兜底：chksz（1 个实例）', warning: null })
  })
  it('角色覆盖生效，兜底按层级再按创建时间依次尝试', () => {
    const entries = dispatchEntries([
      plugin('lx', 'normal', [source('a', 'A', 1), source('b', 'B', 2, { role: 'fallback', tier: 3 }), source('d', 'D', 4, { role: 'fallback', tier: 3 })]),
      plugin('chksz', 'fallback', [source('k', 'ChKSz', 5, { role: 'fallback', tier: 2 }), source('m', 'M', 0, { role: 'normal', tier: 4 })]),
    ])
    expect(entries.map(entry => `${entry.role}:${entry.plugin.id}`)).toEqual(['normal:lx', 'normal:chksz'])
    expect(dispatchPreview(entries).text).toBe('第 1 层：lx（1 个实例） → 第 4 层：chksz（1 个实例） → 其他平台换源 → 兜底（依次尝试）：chksz（1 个实例）、lx（2 个实例）')
  })
  it('停用、未就绪、插件不可用或无取链能力的实例不进入预览', () => {
    const entries = dispatchEntries([
      plugin('lx', 'normal', [source('a', 'A', 1), source('off', '停用', 2, { enabled: false }), source('bad', '失败', 3, { state: 'load_failed' }), source('meta', '仅歌词', 4, { capabilities: [{ platform: 'wy', actions: ['lyric'], qualities: [] }] })]),
      plugin('stopped', 'normal', [source('s', '插件停用', 5)], { enabled: false }),
      plugin('starting', 'normal', [source('t', '插件启动中', 6)], { state: 'starting' }),
    ])
    expect(entries.flatMap(entry => entry.instances.map(item => item.inactive))).toEqual([null, '实例已停用', '实例未就绪', '未声明取链能力', '插件已停用', '插件未就绪'])
    expect(dispatchPreview(entries).text).toBe('第 1 层：lx（1 个实例） → 其他平台换源')
  })
  it('按角色和层级生成泳道，平台视角只高亮声明取链能力的实例', () => {
    const entries = dispatchEntries([plugin('lx', 'normal', [source('a', '网易云音源', 2), source('b', 'QQ 音乐音源', 1, { capabilities: [{ platform: 'tx', actions: ['musicUrl'], qualities: ['flac', 'flac24bit'] }] }), source('off', '停用实例', 3, { enabled: false })]), plugin('chksz', 'fallback', [source('k', '兜底', 0, { role: 'fallback', tier: 2, capabilities: [{ platform: 'mg', actions: ['musicUrl'], qualities: ['320k'] }] })])])
    const lanes = dispatchLanes(entries, 'wy')
    expect(lanes.map(lane => ({ role: lane.role, tiers: lane.groups.map(group => [group.tier, group.entries.length, group.activeCount]), nextTier: lane.nextTier, activeCount: lane.activeCount }))).toEqual([
      { role: 'normal', tiers: [[1, 1, 1]], nextTier: 2, activeCount: 1 },
      { role: 'fallback', tiers: [[2, 1, 0]], nextTier: 3, activeCount: 0 },
    ])
    expect(dispatchPlatforms(entries)).toEqual(['wy', 'tx', 'mg'])
    const entry = entries.find(item => item.plugin.id === 'lx')!
    expect(dispatchParticipates(entry, 'wy')).toBe(true)
    expect(dispatchActiveCount(entry, 'wy')).toBe(1)
    expect(dispatchInstanceParticipates(entry.instances.find(item => item.instance.id === 'b')!, 'wy')).toBe(false)
    expect(dispatchInstanceParticipates(entry.instances.find(item => item.instance.id === 'off')!, 'wy')).toBe(false)
    expect(dispatchHighestQualities(entry.instances.find(item => item.instance.id === 'b')!.instance)).toEqual(['flac24bit'])
    expect(dispatchPluginHighestQualities(entry)).toEqual(['flac24bit'])
    expect(dispatchPluginHighestQualities(entry, 'wy')).toEqual(['320k'])
    const multiPlatform = source('multi', '双平台音源', 0, { capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['320k'] }, { platform: 'tx', actions: ['musicUrl'], qualities: ['master'] }] })
    expect(dispatchHighestQualities(multiPlatform, 'wy')).toEqual(['320k'])
    expect(dispatchHighestQualities(multiPlatform, 'tx')).toEqual(['master'])
    expect(dispatchSummary(entries)).toEqual({ total: 2, instances: 4, normal: 1, fallback: 1, inactive: 0 })
  })
  it('新层最多为第九层，菜单目标准确区分当前项和跨角色操作', () => {
    expect(dispatchNextTier([])).toBe(1)
    expect(dispatchNextTier([1, 4])).toBe(5)
    expect(dispatchNextTier([1, 9])).toBeNull()
    const entries = dispatchEntries([plugin('lx', 'normal', [source('a', '主力', 1, { tier: 2 })]), plugin('chksz', 'fallback', [source('k', '兜底', 0, { tier: 1 })])])
    const entry = entries.find(item => item.plugin.id === 'lx')!
    const moves = dispatchMoveOptions(entries, entry)
    expect(moves).toHaveLength(18)
    expect(moves.filter(option => option.current).map(option => option.target)).toEqual([{ role: 'normal', tier: 2 }])
    expect(moves.find(option => option.key === 'fallback:9')).toMatchObject({ label: '移到兜底 · 第 9 层', current: false, target: { role: 'fallback', tier: 9 } })
    expect(moves.find(option => option.key === 'normal:1')?.current).toBe(false)
    expect(dispatchSameTarget(entry, { role: 'normal', tier: 2 })).toBe(true)
    expect(dispatchSameTarget(entry, { role: 'fallback', tier: 2 })).toBe(false)
  })
  it('同层实例以创建时间和 ID 稳定排序，特殊音质共用最高档', () => {
    const entries = dispatchEntries([plugin('lx', 'normal', [source('z', '较晚 ID', 3, { capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['atmos', 'dolby'] }] }), source('a', '先创建', 1), source('b', '同时间按 ID', 1)])])
    expect(entries[0]!.instances.map(item => item.instance.id)).toEqual(['a', 'b', 'z'])
    expect(dispatchHighestQualities(entries[0]!.instances[2]!.instance)).toEqual(['atmos', 'dolby'])
  })
  it('归属优先参与实例，不受停用实例或平台筛选影响', () => {
    const entries = dispatchEntries([plugin('lx', 'normal', [
      source('off', '停用主力', 0, { enabled: false }),
      source('fallback', '可用兜底', 1, { role: 'fallback', tier: 3 }),
      source('normal', '可用主力', 4, { tier: 8 }),
    ])])
    expect(entries[0]).toMatchObject({ role: 'normal', tier: 8, createdAt: 4, mixed: true })
    expect(dispatchLanes(entries, 'tx')[0]!.groups[0]!.tier).toBe(8)
    const inactive = dispatchEntries([plugin('off', 'fallback', [source('later', '兜底', 0, { role: 'fallback', tier: 1 }), source('first', '主力', 9, { role: 'normal', tier: 9 })], { enabled: false })])[0]!
    expect(inactive).toMatchObject({ role: 'normal', tier: 9, createdAt: 9, mixed: true, inactive: '插件已停用' })
  })
  it('没有实例的插件也显示，但不能拖动或移动', () => {
    const entries = dispatchEntries([plugin('empty', 'fallback', [])])
    const entry = entries[0]!
    expect(entry).toMatchObject({ role: 'fallback', tier: 1, mixed: false, inactive: '尚未配置实例' })
    expect(dispatchParticipates(entry)).toBe(false)
    expect(dispatchCanMove(entry, { role: 'normal', tier: 2 })).toBe(false)
    expect(dispatchMoveOptions(entries, entry)).toEqual([])
    expect(dispatchPluginHighestQualities(entry)).toEqual([])
    expect(dispatchSummary(entries)).toEqual({ total: 1, instances: 0, normal: 0, fallback: 0, inactive: 1 })
  })
  it('插件同层按最靠前参与实例创建时间、插件 ID 稳定排序', () => {
    const entries = dispatchEntries([
      plugin('z', 'fallback', [source('a', '兜底', 1)]),
      plugin('b', 'normal', [source('a', '同时间', 2)]),
      plugin('a', 'normal', [source('z', '同时间', 2)]),
      plugin('first', 'normal', [source('later', '后创建', 8), source('first', '先创建', 1)]),
      plugin('empty', 'normal', []),
      plugin('tier2', 'normal', [source('a', '第二层', 0, { tier: 2 })]),
    ])
    expect(entries.map(entry => entry.plugin.id)).toEqual(['first', 'a', 'b', 'empty', 'tier2', 'z'])
    expect(entries.find(entry => entry.plugin.id === 'first')?.mixed).toBe(false)
    expect(dispatchLanes(entries)[0]!.groups.map(group => group.tier)).toEqual([1, 2])
  })
  it('区分插件不可用、所有实例停用、未就绪和没有取链能力', () => {
    const entries = dispatchEntries([
      plugin('off', 'normal', [source('off', '停用', 0, { enabled: false })]),
      plugin('waiting', 'normal', [source('wait', '等待', 0, { state: 'waiting_plugin' })]),
      plugin('meta', 'normal', [source('meta', '仅歌词', 0, { capabilities: [{ platform: 'wy', actions: ['lyric'], qualities: [] }] })]),
      plugin('starting', 'normal', [], { state: 'starting' }),
    ])
    expect(Object.fromEntries(entries.map(entry => [entry.plugin.id, entry.inactive]))).toEqual({ off: '全部实例已停用', waiting: '全部实例已停用 / 未就绪', meta: '未声明取链能力', starting: '插件未就绪' })
  })
  it('按插件名、ID、下属实例名搜索，并结合当前平台参与筛选', () => {
    const entries = dispatchEntries([plugin('LX', 'normal', [source('a', '网易云自建音源', 0)], { name: '洛雪插件' }), plugin('off', 'normal', [source('off', '停用音源', 1, { enabled: false })])])
    const entry = entries[0]!
    for (const query of ['洛雪', ' lx ', '网易云', '']) expect(dispatchMatches(entry, query)).toBe(true)
    expect(dispatchMatches(entry, '不存在')).toBe(false)
    expect(dispatchMatches(entry, '', true, 'wy')).toBe(true)
    expect(dispatchMatches(entry, '', true, 'tx')).toBe(false)
    expect(dispatchMatches(entries[1]!, '', true)).toBe(false)
    expect(dispatchMatches(entries[1]!, '停用')).toBe(true)
  })
  it('平台计数按插件去重，停用实例不提高参与数', () => {
    const entries = dispatchEntries([plugin('lx', 'normal', [source('a', 'A', 1), source('b', 'B', 2), source('off', '停用 QQ', 3, { enabled: false, capabilities: [{ platform: 'tx', actions: ['musicUrl'], qualities: ['master'] }] })])])
    expect(dispatchPlatformCounts(entries)).toEqual({ wy: 1 })
    expect(dispatchPlatforms(entries)).toEqual(['wy', 'tx'])
    expect(dispatchActiveCount(entries[0]!)).toBe(2)
  })
  it('最高音质优先可用实例，无可用实例时保留全部声明', () => {
    const plugins = [plugin('lx', 'normal', [source('a', '普通', 1), source('off', '停用母带', 2, { enabled: false, capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['master'] }] })])]
    expect(dispatchPluginHighestQualities(dispatchEntries(plugins)[0]!)).toEqual(['320k'])
    expect(dispatchPluginHighestQualities(dispatchEntries([{ ...plugins[0]!, enabled: false }])[0]!)).toEqual(['master'])
  })
  it('混合状态允许统一到当前层，只更新目标不一致的实例', () => {
    const entries = dispatchEntries([plugin('lx', 'normal', [source('a', '已在目标', 1), source('b', '其他层', 2, { tier: 2 }), source('c', '停用兜底', 3, { enabled: false, role: 'fallback', tier: 3 })])])
    const entry = entries[0]!; const target = { role: 'normal' as const, tier: 1 }
    expect(dispatchSameTarget(entry, target)).toBe(true)
    expect(dispatchCanMove(entry, target)).toBe(true)
    expect(dispatchMoveInstances(entry, target).map(instance => instance.id)).toEqual(['b', 'c'])
    expect(dispatchMoveOptions(entries, entry).find(option => option.key === 'normal:1')).toMatchObject({ label: '统一到当前层', current: false })
  })
  it('乐观移动以插件 ID 统一全部实例，不修改原始数据或其他插件', () => {
    const plugins = [plugin('lx', 'normal', [source('a', '主力', 1), source('b', '跨层', 2, { tier: 2 })]), plugin('other', 'normal', [source('c', '不动', 3)])]
    const entries = dispatchEntries(plugins)
    const moved = dispatchWithMove(entries, { id: 'lx', target: { role: 'fallback', tier: 9 } })
    expect(moved.map(entry => entry.plugin.id)).toEqual(['other', 'lx'])
    expect(moved[1]).toMatchObject({ role: 'fallback', tier: 9, mixed: false })
    expect(moved[1]!.instances.every(item => item.role === 'fallback' && item.tier === 9)).toBe(true)
    expect(entries[0]).toMatchObject({ role: 'normal', tier: 1, mixed: true })
    expect(plugins[0]!.instances[1]!.tier).toBe(2)
    expect(dispatchWithMove(entries, null)).toEqual(entries)
  })
  it('批量保存立即通知成功结果，局部失败后重试仅提交未达目标的实例', async () => {
    const installed = plugin('lx', 'normal', [source('a', '成功', 1), source('b', '失败', 2), source('c', '已在目标', 3, { role: 'fallback', tier: 2 })])
    const target = { role: 'fallback' as const, tier: 2 }
    let rejectSecond!: (cause: Error) => void
    const waiting = new Promise<SourceInstance>((_resolve, reject) => { rejectSecond = reject })
    const save = vi.fn((instance: SourceInstance) => instance.id === 'b' ? waiting : Promise.resolve({ ...instance, ...target }))
    const updated = vi.fn((instance: SourceInstance) => { installed.instances = installed.instances.map(item => item.id === instance.id ? instance : item) })
    const task = dispatchSaveMove(dispatchEntries([installed])[0]!, target, save, updated)
    await Promise.resolve(); await Promise.resolve()
    expect(updated).toHaveBeenCalledTimes(1)
    expect(updated.mock.calls[0]![0].id).toBe('a')
    rejectSecond(new Error('保存失败'))
    const result = await task
    expect(result.saved).toBe(1)
    expect(result.failures.map(item => item.instance.id)).toEqual(['b'])
    expect(save).toHaveBeenCalledTimes(2)
    const current = dispatchEntries([installed])[0]!
    expect(current.mixed).toBe(true)
    expect(dispatchMoveInstances(current, target).map(instance => instance.id)).toEqual(['b'])
    const retry = vi.fn(async (instance: SourceInstance) => ({ ...instance, ...target }))
    expect(await dispatchSaveMove(current, target, retry, updated)).toEqual({ saved: 1, failures: [] })
    expect(dispatchEntries([installed])[0]!.mixed).toBe(false)
  })
  it('批量保存限制为三个并发请求，全部失败也收集每个结果', async () => {
    const entry = dispatchEntries([plugin('lx', 'normal', Array.from({ length: 8 }, (_, index) => source(`i${index}`, '实例', index)))])[0]!
    let running = 0; let maximum = 0
    const save = vi.fn(async () => { running++; maximum = Math.max(maximum, running); await Promise.resolve(); running--; throw new Error('失败') })
    const updated = vi.fn()
    const result = await dispatchSaveMove(entry, { role: 'fallback', tier: 9 }, save, updated)
    expect(maximum).toBe(3)
    expect(save).toHaveBeenCalledTimes(8)
    expect(updated).not.toHaveBeenCalled()
    expect(result.saved).toBe(0)
    expect(result.failures).toHaveLength(8)
  })
  it('预览对空看板、仅兜底和空插件名称给出准确提示', () => {
    expect(dispatchPreview(dispatchEntries([plugin('empty', 'normal', [])]))).toEqual({ text: '', warning: '当前没有可参与取链的音源实例，播放将无法取得音频。' })
    expect(dispatchPreview(dispatchEntries([plugin('fallback', 'fallback', [source('k', '兜底', 0)], { name: '' })]))).toEqual({ text: '兜底：fallback（1 个实例）', warning: '没有可用的主力音源，播放只会依次尝试兜底音源。' })
  })
  it('统计各平台可用插件数并缩写音质徽标', () => {
    const entries = dispatchEntries([
      plugin('lx', 'normal', [
        source('a', 'A', 1, { capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['flac'] }, { platform: 'tx', actions: ['musicUrl'], qualities: ['master'] }] }),
        source('off', '停用', 2, { enabled: false, capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['320k'] }] }),
      ]),
      plugin('chksz', 'fallback', [source('k', '兜底', 0, { capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['flac24bit'] }] })]),
    ])
    expect(dispatchPlatformCounts(entries)).toEqual({ wy: 2, tx: 1 })
    expect(dispatchQualityShort('flac24bit')).toBe('24bit')
    expect(dispatchQualityShort('master')).toBe('母带')
    expect(dispatchQualityShort('flac')).toBe('FLAC')
    expect(dispatchQualityShort('320k')).toBe('320k')
    expect(dispatchQualityShort('atmos')).toBe('全景声')
    expect(dispatchQualityShort('dolby')).toBe('杜比')
  })
})
describe('管理员跨用户歌单选项标签', () => {
  const base: Playlist = { id: 'pl-1', ownerId: 2, ownerName: 'alice', name: '夜曲', comment: '', public: false, coverId: null, trackCount: 3, durationMs: 0, createdAt: 0, updatedAt: 0, revision: 1 }
  it('本人歌单只显示名称，他人歌单标明所属人与私有状态', () => {
    expect(playlistOptionLabel(base, 2)).toBe('夜曲')
    expect(playlistOptionLabel(base, 1)).toBe('夜曲（alice · 私有）')
    expect(playlistOptionLabel({ ...base, public: true }, 1)).toBe('夜曲（alice）')
  })
})
