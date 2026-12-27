import { describe, expect, it } from 'vitest'
import { activeLyric, combineLyrics, parseLrc } from '../src/utils/lrc'
import { coverTier, coverUrl, returnTarget, safeExternalUrl, serviceUrls, streamUrl } from '../src/utils/urls'
import { fieldDraft, isSecretSet, serializeFields, validateFields } from '../src/utils/fields'
import { shouldCheckPayloadUpdate } from '../src/utils/files'
import { addListeningInterval, beijingDay } from '../src/utils/progress'
import { pluginMirrorUrlError, settingDefaults, settingGroups } from '../src/settings'
import { compatibleVersions, dispatchActions, dispatchAvailableCount, dispatchBatches, dispatchBatchTitle, dispatchExcludedReason, dispatchHighestQualities, dispatchOthers, dispatchPatchBody, dispatchPlatforms, dispatchRemaining, dispatchScope, dispatchScopeText, dispatchSlot, dispatchStatus, dispatchVisible, installablePlugins, instanceSupportsPlatform, isPluginTransitioning, matchesCategory, matchingIndexPlugin, pluginCategory, pluginDetailPath, pluginHubPath, pluginStatus, pluginSummary, pluginTypeLabel, pluginUpdateVersion, sourceCapabilityGroups, sourceInstanceMetadata, sourceInstanceNameDraft, sourceInstanceSummary, sourceMusicUrlNotices, sourceMusicUrlRate, trackPlatformFromId } from '../src/utils/plugins'
import { eventLabel, label, platformName, playbackResult, playlistOptionLabel, showEventElapsed } from '../src/utils/format'
import type { DispatchPlan, DispatchPlanItem, FieldSpec, FieldValue, IndexPlugin, Playlist, PluginKind, SourceInstance, SourceManifest } from '../src/types'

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
  it('系统设置分组与默认值一一对应，镜像开关和地址可一起保存', () => {
    const keys = settingGroups.flatMap(group => group.fields.map(field => field.key))
    expect([...keys].sort()).toEqual(Object.keys(settingDefaults).sort())
    const group = settingGroups.find(group => group.fields.some(field => field.key === 'pluginMirrorEnabled'))
    expect(group?.fields.map(field => field.key)).toContain('pluginMirrorUrl')
    expect(settingDefaults).toMatchObject({ pluginMirrorEnabled: false, pluginMirrorUrl: 'https://gh-proxy.org/' })
  })
  it('插件镜像支持带端口和子路径的前缀，拦截凭据、查询、片段及无效地址', () => {
    for (const url of [settingDefaults.pluginMirrorUrl, ' https://mirror.example/gh ', 'http://localhost:9000/a/b/']) {
      expect(pluginMirrorUrlError(url)).toBe('')
    }
    for (const url of ['', '/a', 'ftp://m.example', 'https:///path', 'http://m.example:0', 'https://user@m.example',
      'https://m.example?url=', 'https://m.example/#a', 'https://m.example/%xx', 'https://m.example/' + 'a'.repeat(2048)]) {
      expect(pluginMirrorUrlError(url)).not.toBe('')
    }
  })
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
  it('已安装卡片只区分音源、平台和客户端服务，不按清单角色标成兜底', () => {
    expect(pluginTypeLabel({ kind: 'source' })).toBe('音源')
    expect(pluginTypeLabel({ kind: 'platform' })).toBe('元数据平台')
    expect(pluginTypeLabel({ kind: 'service' })).toBe('客户端服务')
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
  it('一键更新只接受已安装版本匹配且宿主确认可升级的最新兼容版本', () => {
    for (const kind of ['source', 'platform', 'service'] as const) {
      const plugin = { id: 'example', kind, version: '0.9.0' }
      const entry = indexed(plugin.id, kind, { installed: true, installedKind: kind, installedVersion: plugin.version, updateAvailable: true })
      const target = { ...entry.versions[0]!, updateAvailable: true }
      entry.versions = [{ ...target, version: '2.0.0', compatible: false }, target]
      expect(pluginUpdateVersion(plugin, entry)).toBe('1.0.0')
      expect(pluginUpdateVersion(plugin)).toBeNull()
      const invalid: Partial<IndexPlugin>[] = [
        { id: 'different' }, { installed: false }, { installedKind: null }, { updateAvailable: false },
        { installedVersion: '0.8.0' }, { latestCompatibleVersion: '2.0.0' }, { versions: [] },
        { versions: [{ ...target, updateAvailable: false }] },
      ]
      for (const patch of invalid) expect(pluginUpdateVersion(plugin, { ...entry, ...patch })).toBeNull()
      expect(pluginUpdateVersion({ ...plugin, version: '1.0.0' }, { ...entry, installedVersion: '1.0.0' })).toBeNull()
    }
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
describe('实例取链成功率', () => {
  it('跨平台合并成功和失败次数，单列取消，排除歌词和封面调用', () => {
    expect(sourceMusicUrlRate([
      { platform: 'wy', action: 'musicUrl', success: 3, failed: 1, cancelled: 2 },
      { platform: 'tx', action: 'musicUrl', success: 1, failed: 1, cancelled: 3 },
      { platform: 'wy', action: 'lyric', success: 8, failed: 0, cancelled: 0 },
      { platform: 'tx', action: 'pic', success: 0, failed: 7, cancelled: 1 },
    ])).toBe('66.7% · 4/6 · 取消 5 次')
  })
  it('区分未读取、无取链、全部取消和全部失败', () => {
    expect(sourceMusicUrlRate(undefined)).toBe('—')
    expect(sourceMusicUrlRate([])).toBe('暂无取链')
    expect(sourceMusicUrlRate([{ platform: 'wy', action: 'pic', success: 1, failed: 0, cancelled: 1 }])).toBe('暂无取链')
    expect(sourceMusicUrlRate([{ platform: 'wy', action: 'musicUrl', success: 0, failed: 0, cancelled: 2 }])).toBe('全部取消（2 次）')
    expect(sourceMusicUrlRate([{ platform: 'wy', action: 'musicUrl', success: 0, failed: 2, cancelled: 0 }])).toBe('0.0% · 0/2')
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
describe('音源播放调度', () => {
  function source(id: string, patch: Partial<SourceInstance> = {}): SourceInstance {
    return { id, pluginId: 'lx', name: id, enabled: true, payloadBytes: null, fields: {}, fingerprint: 'f', meta: {}, capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['320k'] }], state: 'ready', error: null, url: null, autoUpdate: false, lastCheckedAt: null, updateResult: null, updateError: null, retryAt: null, nextCheckAt: null, createdAt: 0, updatedAt: 0, ...patch }
  }
  function plugin(instances: SourceInstance[], patch: { enabled?: boolean; state?: string } = {}) { return { id: 'lx', name: '洛雪', enabled: true, state: 'ready', instances, ...patch } }
  function item(instanceId: string, patch: Partial<DispatchPlanItem> = {}): DispatchPlanItem { return { instanceId, name: instanceId, startMs: 0, state: 'healthy', until: null, successRate: null, typicalMs: null, samples: 0, ...patch } }
  function plan(patch: Partial<DispatchPlan> = {}): DispatchPlan { return { platform: 'wy', quality: '320k', selection: 'quality', concurrency: 3, hedgeMs: 400, normal: [], paused: [], fallback: [], ...patch } }

  it('QQ 音乐单独一套设置，没有保存过设置的实例都是主力', () => {
    expect(['tx', 'wy', 'kw'].map(dispatchScope)).toEqual(['tx', 'default', 'default'])
    expect(dispatchScopeText('tx')).toBe('只影响 QQ 音乐'); expect(dispatchScopeText('default')).toBe('影响 QQ 音乐以外的所有平台')
    expect(dispatchSlot(source('a'), 'default')).toEqual({ enabled: true, role: 'normal' })
    const split = source('b', { dispatch: { default: { enabled: true, role: 'fallback' }, tx: { enabled: false, role: 'normal' } } })
    expect(dispatchSlot(split, 'default')).toEqual({ enabled: true, role: 'fallback' }); expect(dispatchSlot(split, 'tx')).toEqual({ enabled: false, role: 'normal' })
  })
  it('实例按平台显示取链暂停和冷却，到期切换或移除，忽略其他动作', () => {
    const instance = source('a', { capabilities: ['wy', 'tx'].map(platform => ({ platform, actions: ['musicUrl'], qualities: ['320k'] })) })
    const rows = [
      { platform: 'wy', action: 'musicUrl', retryUntil: 2000, coolingUntil: 4000 },
      { platform: 'tx', action: 'musicUrl', retryUntil: 0, coolingUntil: 1500 },
      { platform: 'wy', action: 'lyric', retryUntil: 6000, coolingUntil: 0 },
      { platform: 'tx', action: 'pic', retryUntil: 0, coolingUntil: 6000 },
    ]
    const notices = (now: number) => sourceMusicUrlNotices(plugin([instance]), instance, rows, now)
    expect(notices(1000)).toEqual([{ platform: 'wy', status: '暂停', until: 2000 }, { platform: 'tx', status: '冷却', until: 1500 }])
    expect(notices(2000)).toEqual([{ platform: 'wy', status: '冷却', until: 4000 }])
    expect(notices(4000)).toEqual([])
  })
  it('已改为兜底或停用的分区不显示旧取链暂停', () => {
    const instance = source('a', {
      capabilities: ['wy', 'tx'].map(platform => ({ platform, actions: ['musicUrl'], qualities: ['320k'] })),
      dispatch: { default: { enabled: true, role: 'fallback' }, tx: { enabled: false, role: 'normal' } },
    })
    const rows = ['wy', 'tx'].map(platform => ({ platform, action: 'musicUrl', retryUntil: 2000, coolingUntil: 0 }))
    expect(sourceMusicUrlNotices(plugin([instance]), instance, rows, 1000)).toEqual([])
  })
  it('按宿主给出的启动时刻分批，只归并相邻项，不改变先后', () => {
    const batches = dispatchBatches([item('b'), item('a'), item('c', { startMs: 400 }), item('e', { startMs: null }), item('d', { startMs: null })])
    expect(batches.map(batch => [dispatchBatchTitle(batch.startMs), batch.items.map(entry => `${entry.order}${entry.item.instanceId}`)])).toEqual([
      ['立即', ['1b', '2a']], ['0.4 秒后', ['3c']], ['等空位', ['4e', '5d']],
    ])
    expect(dispatchBatches([])).toEqual([])
    expect(dispatchBatchTitle(250)).toBe('0.25 秒后')
    expect([347, 800, 1000, 1240].map(dispatchBatchTitle)).toEqual(['0.347 秒后', '0.8 秒后', '1 秒后', '1.24 秒后'])
  })
  it('剩余时间向上取整，到点后不再显示倒计时', () => {
    expect([1, 40_000, 59_001, 61_000, 12 * 60_000, 3_600_000, 2 * 3_600_000 + 1].map(ms => dispatchRemaining(1000 + ms, 1000))).toEqual(['1 秒', '40 秒', '1 分', '2 分', '12 分', '1 小时', '2 小时 1 分'])
    expect(dispatchRemaining(1000, 1000)).toBeNull(); expect(dispatchRemaining(null, 1000)).toBeNull()
  })
  it('每种状态都有不同形状和文字，兜底不冒充健康状态', () => {
    const until = 41_000
    expect(dispatchStatus(item('a', { state: 'backoff', until }), 'normal', 1000)).toEqual({ tone: 'paused', text: '限流 40 秒' })
    expect(dispatchStatus(item('a', { state: 'quarantined', until: 721_000 }), 'normal', 1000)).toEqual({ tone: 'paused', text: '隔离 12 分' })
    expect(dispatchStatus(item('a', { state: 'quarantined', until }), 'normal', until).text).toBe('正在确认是否恢复')
    expect(dispatchStatus(item('a', { samples: 3 }), 'normal', 0)).toEqual({ tone: 'good', text: '正常' })
    expect(dispatchStatus(item('a'), 'normal', 0).tone).toBe('idle'); expect(dispatchStatus(item('a'), 'fallback', 0).tone).toBe('idle')
    expect(dispatchStatus(item('a', { state: 'degraded', samples: 3 }), 'normal', 0).tone).toBe('unstable'); expect(dispatchStatus(item('a', { state: 'halfOpen', samples: 3 }), 'normal', 0).tone).toBe('checking')
  })
  it('不参与的原因与宿主条件一致，QQ 音乐的排除不影响其他平台', () => {
    const both = source('a', { capabilities: ['wy', 'tx'].map(platform => ({ platform, actions: ['musicUrl'], qualities: ['320k'] })), dispatch: { default: { enabled: true, role: 'normal' }, tx: { enabled: false, role: 'normal' } } })
    const ready = plugin([both])
    expect(dispatchExcludedReason(ready, both, 'wy')).toBeNull(); expect(dispatchExcludedReason(ready, both, 'tx')).toBe('已设为不参与'); expect(dispatchExcludedReason(ready, both, 'kw')).toBe('不支持此平台')
    expect(dispatchExcludedReason(plugin([], { enabled: false }), both, 'wy')).toBe('插件已停用'); expect(dispatchExcludedReason(plugin([], { state: 'starting' }), both, 'wy')).toBe('插件未就绪')
    expect(dispatchExcludedReason(ready, source('a', { enabled: false }), 'wy')).toBe('实例已停用'); expect(dispatchExcludedReason(ready, source('a', { state: 'load_failed' }), 'wy')).toBe('实例未就绪')
    expect(dispatchAvailableCount([ready], 'wy')).toBe(1); expect(dispatchAvailableCount([ready], 'tx')).toBe(0)
  })
  it('没排进来的实例列出原因，与当前平台无关的不列', () => {
    const plugins = [plugin([
      source('planned'), source('off', { enabled: false }),
      source('hires', { capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['flac'] }] }),
      source('qq', { capabilities: [{ platform: 'tx', actions: ['musicUrl'], qualities: ['320k'] }] }),
      source('lyric', { capabilities: [{ platform: 'wy', actions: ['lyric'], qualities: [] }] }),
      source('draft', { capabilities: [], state: 'unconfigured' }),
    ])]
    expect(dispatchOthers(plugins, plan({ paused: [item('planned')] })).map(other => [other.instance.id, other.reason])).toEqual([['off', '实例已停用'], ['hires', '没有 320k 及以下的音质'], ['draft', '实例未就绪']])
    expect(dispatchPlatforms(plugins)).toEqual(['wy', 'tx'])
    expect(dispatchPlatforms([plugin([source('x', { capabilities: ['zz', 'mg', 'aa', 'kw'].map(platform => ({ platform, actions: ['musicUrl'], qualities: ['320k'] })) })])])).toEqual(['kw', 'mg', 'aa', 'zz'])
  })
  it('操作只有主力、兜底和是否参与，补丁只带当前这套设置且不含层级', () => {
    expect(dispatchActions({ enabled: true, role: 'normal' }, 'default').map(action => [action.label, action.slot, action.success])).toEqual([
      ['设为兜底', { enabled: true, role: 'fallback' }, '已设为兜底（QQ 音乐以外的平台）'], ['不参与', { enabled: false, role: 'normal' }, '已设为不参与（QQ 音乐以外的平台）'],
    ])
    expect(dispatchActions({ enabled: true, role: 'fallback' }, 'tx').map(action => action.label)).toEqual(['设为主力', '不参与'])
    expect(dispatchActions({ enabled: false, role: 'fallback' }, 'tx')).toEqual([{ key: 'restore', label: '恢复参与', slot: { enabled: true, role: 'fallback' }, success: '已恢复参与（QQ 音乐）' }])
    expect(dispatchPatchBody('tx', { enabled: true, role: 'fallback' })).toEqual({ dispatch: { tx: { enabled: true, role: 'fallback' } } })
  })
  it('标签过多才收起，只多一个时直接显示', () => {
    expect([8, 9, 10].map(total => dispatchVisible(total, 8, false))).toEqual([8, 9, 8]); expect(dispatchVisible(20, 8, true)).toBe(20)
  })
  it('最高音质只看当前平台，同档特殊音质全部列出', () => {
    const instance = source('a', { capabilities: [{ platform: 'wy', actions: ['musicUrl'], qualities: ['320k', 'atmos', 'dolby'] }, { platform: 'tx', actions: ['musicUrl'], qualities: ['flac'] }] })
    expect(dispatchHighestQualities(instance, 'wy')).toEqual(['atmos', 'dolby']); expect(dispatchHighestQualities(instance, 'tx')).toEqual(['flac']); expect(dispatchHighestQualities(instance, 'kw')).toEqual([])
  })
  it('时间线里的兜底是一个步骤，旧日志的换层记录仍能显示', () => {
    expect(eventLabel('fallback')).toBe('尝试兜底音源'); expect(label('fallback')).toBe('兜底音源')
    expect(['normal_timeout', 'source_paused', 'tier_advance'].map(eventLabel)).toEqual(['主力超时，转兜底', '音源暂停中，已跳过', '进入下一层'])
    expect(['proxy_response', 'proxy_first_frame', 'proxy_copy'].map(eventLabel)).toEqual(['代理响应头', '代理首帧', '代理传输'])
  })
})
describe('最近播放诊断', () => {
  it('直链跳转显示中性结果，兼容缺少交付方式或状态码的记录', () => {
    const redirected = { label: '已返回跳转', type: 'default' }
    expect(playbackResult({ outcome: 'success', delivery: 'redirect', status: '302' })).toEqual(redirected)
    expect(playbackResult({ outcome: 'success', delivery: null, status: '302' })).toEqual(redirected)
    expect(playbackResult({ outcome: 'success', delivery: 'redirect', status: null })).toEqual(redirected)
    expect(playbackResult({ outcome: 'success', delivery: 'proxy', status: '206' })).toEqual({ label: '成功', type: 'success' })
    expect(label('success')).toBe('成功')
  })
  it('直链准备、失败和中断保留实际状态', () => {
    expect(playbackResult({ outcome: 'prepared', delivery: 'redirect', status: '200' })).toEqual({ label: '已准备', type: 'default' })
    expect(playbackResult({ outcome: 'failed', delivery: 'redirect', status: '502' })).toEqual({ label: '失败', type: 'error' })
    expect(playbackResult({ outcome: 'interrupted', delivery: 'redirect', status: null })).toEqual({ label: '中断', type: 'default' })
  })
  it('时间线区分请求类型、重试和直链选择结果', () => {
    expect(label('redirect')).toBe('直链跳转')
    expect(['redirect_start', 'redirect_range', 'redirect'].map(eventLabel)).toEqual(['从头请求', '分段请求', '服务端返回跳转地址'])
    expect(['redirect_retry', 'redirect_alternative', 'redirect_reuse', 'redirect_resume'].map(eventLabel)).toEqual([
      '重复起播，尝试其他直链', '已选用备用直链', '未找到备用直链，沿用原地址', '沿用本次起播的备用直链',
    ])
  })
  it('显示跳转耗时，略过旧版跳转事件的零值占位', () => {
    expect(showEventElapsed({ stage: 'redirect', elapsedMs: 125 })).toBe(true)
    expect(showEventElapsed({ stage: 'redirect', elapsedMs: 0 })).toBe(false)
    expect(showEventElapsed({ stage: 'redirect', elapsedMs: null })).toBe(false)
    expect(showEventElapsed({ stage: 'media_probe', elapsedMs: 0 })).toBe(true)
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
