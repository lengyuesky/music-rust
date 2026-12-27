<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { NAlert, NButton, NCard, NCheckbox, NDrawer, NDrawerContent, NForm, NFormItem, NInput, NModal, NSelect, NSpace, NSwitch, NTabPane, NTabs, NTable, NTag } from 'naive-ui'
import { api, asApiError, ApiError } from '../api'
import type { FieldValue, Media, Plugin, Schedule, SourceInstance, SourcePlugin, SourceStatistics, Track } from '../types'
import { auth } from '../state/auth'
import { player } from '../state/player'
import { notify, useDrawerWidth, useTask } from '../state/tasks'
import { fieldDraft, serializeFields, validateFields } from '../utils/fields'
import { fileBase64, shouldCheckPayloadUpdate, validatePayload } from '../utils/files'
import { dateTime, label, platformName, qualityOptions, size, statusType } from '../utils/format'
import { instanceSupportsPlatform, sourceCapabilityGroups, sourceInstanceMetadata, sourceInstanceNameDraft, sourceMusicUrlNotices, sourceMusicUrlRate, trackPlatformFromId } from '../utils/plugins'
import ErrorNotice from './ErrorNotice.vue'
import DynamicFields from './DynamicFields.vue'

const props = defineProps<{ plugin: Plugin }>()
const { run, busy, error } = useTask()
// 每个弹窗 / 抽屉单独持有任务，弹窗失败不会污染实例卡片的错误条。
const { run: runEdit, busy: editBusy, error: editError } = useTask()
const { run: runTest, busy: testBusy, error: testError, retrySeconds: testRetrySeconds } = useTask()
const { run: runStatistics, busy: statisticsBusy, error: statisticsError, retrySeconds: statisticsRetrySeconds } = useTask()
const { run: runDelete, busy: deleteBusy, error: deleteError } = useTask()
const drawerWidth = useDrawerWidth(920)
const sourcePlugin = ref<SourcePlugin | null>(null)
const loaded = ref(false)
const instances = computed(() => sourcePlugin.value?.instances ?? [])
const instanceQuery = ref('')
const instanceRows = computed(() => instances.value.map(instance => ({ instance, script: sourceInstanceMetadata(instance), capabilityGroups: sourceCapabilityGroups(instance.capabilities) })))
const visibleInstanceRows = computed(() => {
  const query = instanceQuery.value.trim().toLocaleLowerCase()
  if (!query) return instanceRows.value
  return instanceRows.value.filter(({ instance, script, capabilityGroups }) => [
    instance.name, instance.state, label(instance.state), script.summary, script.scriptName, script.description, instance.updateResult, label(instance.updateResult), instance.updateError,
    ...capabilityGroups.flatMap(group => [
      ...group.platforms.flatMap(id => [id, platformName(id)]),
      ...group.qualities.flatMap(quality => [quality, qualityOptions.find(option => option.value === quality)?.label ?? quality]),
      ...group.actions.flatMap(action => [action, label(action)]),
    ]),
  ].join(' ').toLocaleLowerCase().includes(query))
})
const statistics = ref(new Map<string, SourceStatistics>())
const schedules = ref(new Map<string, Schedule[]>())
const scheduleClock = ref(Date.now())
const scheduleNotices = computed(() => new Map(instances.value.map(instance => {
  const rows = schedules.value.get(instance.id) ?? []
  return [instance.id, sourceMusicUrlNotices(props.plugin, instance, rows, scheduleClock.value)] as const
})))
// 只在最近一项到期时更新提示，切换实例或卸载组件时清理定时器。
watch(scheduleNotices, (notices, _, onCleanup) => {
  const next = Math.min(...Array.from(notices.values()).flat().map(item => item.until))
  if (!Number.isFinite(next)) return
  const timer = setTimeout(() => { scheduleClock.value = Date.now() }, Math.max(0, next - Date.now()))
  onCleanup(() => clearTimeout(timer))
})
const scheduleDate = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'medium' })
const detailErrors = ref(new Map<string, string>())
const editingPlugin = ref<SourcePlugin | null>(null)
const editing = ref<SourceInstance | null>(null)
const name = ref(''); const enabled = ref(true)
const fields = ref<Record<string, FieldValue>>({}); const cleared = ref(new Set<string>())
const payloadMode = ref('keep'); const file = ref<File | null>(null); const url = ref(''); const autoUpdate = ref(false); const clearUrl = ref(false)
const testing = ref<SourceInstance | null>(null)
const testId = ref(''); const testQuery = ref(''); const testTracks = ref<Track[]>([])
const testQuality = ref(auth.user?.quality || '320k')
const testResult = ref<{ track: Track; media: Media } | null>(null); const testElapsed = ref(0)
const testPlatform = computed(() => {
  const id = testId.value.trim()
  return testTracks.value.find(track => track.id === id)?.platform || (player.current?.id === id ? player.current.platform : null) || trackPlatformFromId(id)
})
const testPlatformWarning = computed(() => {
  const instance = testing.value; const platform = testPlatform.value
  if (!instance || !platform || instanceSupportsPlatform(instance, platform)) return ''
  const supported = [...new Set(instance.capabilities.map(capability => capability.platform))].map(id => platformName(id)).join('、')
  return `${supported ? `当前实例仅支持 ${supported}` : '当前实例尚未声明支持的平台'}，所选曲目属于 ${platformName(platform)}，测试将会失败。`
})
const statisticsInstance = ref<SourceInstance | null>(null); const hours = ref(1)
const currentStats = ref<SourceStatistics | null>(null); const currentSchedules = ref<Schedule[]>([])
const deleting = ref<SourceInstance | null>(null)

async function load(): Promise<void> {
  const response = await api<{ items: SourcePlugin[] }>('/sources')
  sourcePlugin.value = response.items.find(plugin => plugin.id === props.plugin.id) ?? null; loaded.value = true
  const current = instances.value
  let next = 0
  await Promise.all(Array.from({ length: Math.min(4, current.length) }, async () => {
    while (next < current.length) { const instance = current[next++]; if (!instance) return; await metadata(instance) }
  }))
}
async function fetchMetadata(instance: SourceInstance, window = 1): Promise<{ summary: SourceStatistics; schedule: Schedule[] }> {
  const path = `/sources/instances/${encodeURIComponent(instance.id)}`
  const [summary, detail] = await Promise.all([api<SourceStatistics>(`${path}/statistics?hours=${window}`), api<SourceInstance & { schedule: Schedule[] }>(path)])
  return { summary, schedule: detail.schedule }
}
async function metadata(instance: SourceInstance): Promise<void> {
  try {
    const detail = await fetchMetadata(instance)
    statistics.value.set(instance.id, detail.summary)
    schedules.value.set(instance.id, detail.schedule)
    detailErrors.value.delete(instance.id)
  } catch (cause) {
    statistics.value.delete(instance.id)
    schedules.value.delete(instance.id)
    detailErrors.value.set(instance.id, '统计和调度刷新失败，数据已失效。' + asApiError(cause).message)
  }
}
function applyInstance(instance: SourceInstance): void {
  if (!sourcePlugin.value) return
  const list = sourcePlugin.value.instances
  const index = list.findIndex(item => item.id === instance.id)
  if (index < 0) list.push(instance); else list[index] = instance
}
function edit(instance: SourceInstance | null): void {
  const plugin = sourcePlugin.value; if (!plugin) return
  editError.value = null; editingPlugin.value = plugin; editing.value = instance
  name.value = sourceInstanceNameDraft(plugin, instance); enabled.value = instance?.enabled ?? true
  fields.value = fieldDraft(plugin.source.instance.fields, instance?.fields || {}); cleared.value = new Set()
  payloadMode.value = !plugin.source.instance.payload || (instance && instance.payloadBytes !== null) ? 'keep' : 'file'
  file.value = null; url.value = instance?.url || ''; autoUpdate.value = instance?.autoUpdate ?? false; clearUrl.value = false
}
function closeEdit(force = false): void {
  if (editBusy.value && !force) return
  editingPlugin.value = null; editing.value = null; fields.value = {}; cleared.value = new Set(); file.value = null; editError.value = null
}
function chooseFile(event: Event): void { file.value = (event.target as HTMLInputElement).files?.[0] ?? null }
async function save(): Promise<void> {
  const plugin = editingPlugin.value; if (!plugin) return
  const invalid = validateFields(plugin.source.instance.fields, fields.value, editing.value?.fields || {}, cleared.value); if (invalid) throw new Error(invalid)
  const existing = editing.value
  // 空串明确要求宿主自动识别；编辑时也必须提交 name，不能省略清空操作。
  const body: Record<string, unknown> = { name: name.value.trim(), enabled: enabled.value, fields: serializeFields(plugin.source.instance.fields, fields.value, existing?.fields || {}, cleared.value, !existing) }
  if (!existing) body.pluginId = plugin.id
  const payload = plugin.source.instance.payload
  if (payload && payloadMode.value === 'file') {
    if (!file.value) throw new Error(`请选择${payload.label}`)
    validatePayload(file.value, payload)
    if (Math.ceil(file.value.size / 3) * 4 + 65536 > 64 * 1048576) throw new Error('主体的 Base64 JSON 超过音源接口 64 MiB 上限')
    body.payloadB64 = await fileBase64(file.value); body.autoUpdate = false; if (existing) body.url = ''
  } else if (payload && payloadMode.value === 'url') {
    if (!payload.urlImport) throw new Error('此插件未声明 URL 导入能力')
    let parsed: URL; try { parsed = new URL(url.value.trim()) } catch { throw new Error('请填写完整 HTTP(S) 来源 URL') }
    if (!['http:', 'https:'].includes(parsed.protocol) || parsed.username || parsed.password || parsed.hash || url.value.length > 4096) throw new Error('来源 URL 不允许凭据、片段或非 HTTP(S) 协议')
    body.url = url.value.trim(); body.autoUpdate = autoUpdate.value
  } else {
    if (!existing && payload) throw new Error('新实例必须提供主体文件或来源 URL')
    if (clearUrl.value) { body.url = ''; body.autoUpdate = false }
    else { if (autoUpdate.value && !existing?.url) throw new Error('每日自动更新需要已有来源 URL'); body.autoUpdate = autoUpdate.value }
  }
  const checkUrl = Boolean(payload && shouldCheckPayloadUpdate(existing?.payloadBytes, payloadMode.value))
  let saved = await api<SourceInstance>(existing ? `/sources/instances/${encodeURIComponent(existing.id)}` : '/sources/instances', { method: existing ? 'PATCH' : 'POST', body })
  // 空白草稿由 PATCH 直接下载并验证，已有主体才追加显式更新检查。
  // 检查失败时保留弹窗并回显已落库值，避免错误消失或再次创建同一实例。
  try { if (checkUrl) saved = await api<SourceInstance>(`/sources/instances/${encodeURIComponent(saved.id)}/check-update`, { method: 'POST' }) }
  finally {
    applyInstance(saved); editing.value = saved; fields.value = fieldDraft(plugin.source.instance.fields, saved.fields); cleared.value = new Set(); file.value = null
    url.value = saved.url || ''; autoUpdate.value = saved.autoUpdate; clearUrl.value = false
    await load().catch(() => undefined)
  }
  if (checkUrl && saved.updateResult === 'failed') throw new ApiError({ code: 'upstream', message: `来源与字段已保存，但主体更新失败：${saved.updateError || '请查看音源更新状态并重新检查'}` })
  closeEdit(true)
  notify(checkUrl ? `来源已保存，主体更新检查：${label(saved.updateResult)}` : '音源实例已保存并验证')
}
async function setEnabled(instance: SourceInstance, value: boolean): Promise<void> { applyInstance(await api<SourceInstance>(`/sources/instances/${encodeURIComponent(instance.id)}`, { method: 'PATCH', body: { enabled: value } })); await load() }
async function update(instance: SourceInstance): Promise<void> {
  const response = await api<SourceInstance>(`/sources/instances/${encodeURIComponent(instance.id)}/check-update`, { method: 'POST' })
  applyInstance(response); await load(); notify(`更新检查：${label(response.updateResult)}`, response.updateResult === 'failed' ? 'error' : 'success')
}
async function reset(instance: SourceInstance): Promise<void> { await api(`/sources/instances/${encodeURIComponent(instance.id)}/reset-schedule`, { method: 'POST' }); await metadata(instance) }
function askDelete(instance: SourceInstance): void { deleting.value = instance; deleteError.value = null }
function closeDelete(force = false): void { if (deleteBusy.value && !force) return; deleting.value = null; deleteError.value = null }
async function remove(): Promise<void> {
  const instance = deleting.value; if (!instance) return
  await api(`/sources/instances/${encodeURIComponent(instance.id)}`, { method: 'DELETE' })
  if (sourcePlugin.value) sourcePlugin.value.instances = sourcePlugin.value.instances.filter(item => item.id !== instance.id)
  statistics.value.delete(instance.id); schedules.value.delete(instance.id); detailErrors.value.delete(instance.id)
  await load().catch(() => undefined); closeDelete(true)
}
function openTest(instance: SourceInstance): void { testError.value = null; testing.value = instance; testId.value = player.current?.id || ''; testQuery.value = ''; testTracks.value = []; testResult.value = null; testElapsed.value = 0 }
function closeTest(): void { if (testBusy.value) return; testing.value = null; testTracks.value = []; testResult.value = null; testError.value = null }
async function searchTest(): Promise<void> {
  if (!testQuery.value.trim()) throw new Error('请填写测试曲目的搜索词')
  const response = await api<{ items: Track[]; failed: string[] }>('/catalog/search/tracks', { method: 'POST', body: { query: testQuery.value, page: 1, limit: 10, stream: false } }); testTracks.value = response.items
}
async function test(): Promise<void> {
  const instance = testing.value
  testElapsed.value = 0
  testResult.value = null
  if (!instance || !testId.value.trim()) throw new Error('请输入或选择已浏览的曲目 ID')
  const at = Date.now()
  try {
    testResult.value = await api<{ track: Track; media: Media }>(`/sources/instances/${encodeURIComponent(instance.id)}/test`, {
      method: 'POST', body: { trackId: testId.value.trim(), quality: testQuality.value },
    })
  } finally {
    testElapsed.value = Date.now() - at
    await metadata(instance)
  }
}
function openStatistics(instance: SourceInstance): void { statisticsError.value = null; statisticsInstance.value = instance; hours.value = 1; currentStats.value = null; currentSchedules.value = []; void runStatistics(loadStatistics) }
function closeStatistics(): void { if (statisticsBusy.value) return; statisticsInstance.value = null; currentStats.value = null; currentSchedules.value = []; statisticsError.value = null }
async function loadStatistics(windowHours = hours.value): Promise<void> {
  const instance = statisticsInstance.value; if (!instance) return
  const detail = await fetchMetadata(instance, windowHours)
  // 读取成功后一起切换窗口和数据，失败时保留原窗口。
  hours.value = windowHours
  currentStats.value = detail.summary; currentSchedules.value = detail.schedule
  schedules.value.set(instance.id, detail.schedule)
  // 抽屉的 24 小时窗口不覆盖实例表的「近 1 小时」成功率。
  if (windowHours === 1) { statistics.value.set(instance.id, detail.summary); detailErrors.value.delete(instance.id) }
}
function refresh(): Promise<void | undefined> { return run(load) }
defineExpose({ refresh })
onMounted(() => { void refresh() })
watch(() => `${props.plugin.id}:${props.plugin.state}:${props.plugin.version}`, () => { void refresh() })
</script>

<template>
  <n-card title="音源实例管理" :bordered="false" class="section-card">
    <template #header-extra><n-space align="center"><small v-if="plugin.source?.instances === 'single'" class="muted">宿主自动创建唯一实例</small><n-button v-else-if="plugin.source?.instances === 'multiple'" type="primary" size="small" :disabled="!sourcePlugin || plugin.state !== 'ready' || busy || editBusy" @click="edit(null)">新建实例</n-button><n-button size="small" :loading="busy" @click="refresh">刷新实例</n-button></n-space></template>
    <p class="muted">配置、测试与调度仅作用于当前插件的实例；表单字段和主体格式来自插件清单。</p>
    <error-notice :error="error" />
    <n-alert v-if="loaded && !sourcePlugin" type="info">尚未读取到此插件的音源实例，请先启用或修复插件后刷新。</n-alert>
    <div v-else class="source-instance-layout">
      <div v-if="instances.length" class="source-instance-toolbar">
        <span class="muted">{{ instanceQuery ? `显示 ${visibleInstanceRows.length} / ${instances.length} 个实例` : `${instances.length} 个实例 · ${instances.filter(instance => instance.state === 'ready').length} 个就绪` }}</span>
        <n-input v-model:value="instanceQuery" clearable size="small" class="source-instance-search" placeholder="搜索名称、平台或状态" aria-label="筛选音源实例" />
      </div>
      <div v-if="visibleInstanceRows.length" class="source-instance-grid" role="list" aria-label="音源实例列表">
        <article v-for="{ instance, script, capabilityGroups } in visibleInstanceRows" :key="instance.id" class="source-instance-card" role="listitem">
          <header class="source-instance-card-header">
            <div class="source-instance-card-main">
              <div class="source-instance-card-title-row">
                <n-tag size="small" :type="statusType(instance.state)">{{ label(instance.state) }}</n-tag>
                <strong class="source-instance-card-title" :title="instance.name">{{ instance.name || '未命名实例' }}</strong>
              </div>
              <small class="muted">{{ script.summary || '无附加信息' }}</small>
              <small v-if="script.scriptName" class="muted">脚本：{{ script.scriptName }}</small>
            </div>
            <n-switch :value="instance.enabled" :disabled="busy || editBusy || deleteBusy" :aria-label="`启用 ${instance.name}`" @update:value="value => run(() => setEnabled(instance, value), '实例启停已保存')" />
          </header>

          <p v-if="script.description" class="source-instance-description muted" :title="script.description">{{ script.description }}</p>
          <p v-if="instance.error" class="source-instance-error">{{ instance.error }}</p>

          <div v-if="capabilityGroups.length" class="capability-groups" aria-label="声明的能力">
            <div v-for="group in capabilityGroups" :key="group.key" class="capability-group">
              <span class="capability-platforms">{{ group.platforms.map(id => platformName(id)).join(' · ') }}</span>
              <span class="capability-qualities" :title="group.qualities.map(quality => qualityOptions.find(option => option.value === quality)?.label ?? quality).join('、')">{{ group.qualities.map(quality => qualityOptions.find(option => option.value === quality)?.label.split(' · ')[0] ?? quality).join(' / ') || '音质未知' }}</span>
              <span v-if="group.actions.length" class="capability-actions">{{ group.actions.map(label).join(' / ') }}</span>
            </div>
          </div>
          <p v-else class="source-instance-no-capability muted">未声明可用能力</p>

          <div class="source-instance-facts">
            <div>
              <small class="source-instance-fact-label">近 1 小时取链成功率（不含取消）</small>
              <strong>{{ sourceMusicUrlRate(statistics.get(instance.id)?.groups) }}</strong>
              <small v-for="notice in scheduleNotices.get(instance.id) ?? []" :key="notice.platform" class="danger-text">{{ platformName(notice.platform) }}{{ notice.status }}至 {{ scheduleDate.format(notice.until) }}</small>
              <small v-if="detailErrors.get(instance.id)" class="danger-text">{{ detailErrors.get(instance.id) }}</small>
            </div>
            <div>
              <small class="source-instance-fact-label">{{ instance.autoUpdate ? '每日自动更新' : '手动更新' }} · {{ label(instance.updateResult) }}</small>
              <strong>{{ instance.updateError ? '更新异常' : instance.url ? '来源已配置' : '无更新来源' }}</strong>
              <small class="muted">检查 {{ dateTime(instance.lastCheckedAt) }}</small>
              <small v-if="instance.nextCheckAt" class="muted">下次 {{ dateTime(instance.nextCheckAt) }}</small>
              <small v-if="instance.retryAt" class="danger-text">重试 {{ dateTime(instance.retryAt) }}</small>
              <small v-if="instance.updateError" class="danger-text">{{ instance.updateError }}</small>
            </div>
          </div>

          <div class="source-instance-actions" :aria-label="`${instance.name} 操作`">
            <n-button size="small" :disabled="editBusy || busy || deleteBusy" @click="edit(instance)">编辑</n-button>
            <n-button size="small" :disabled="testBusy || busy" @click="openTest(instance)">测试取链</n-button>
            <n-button size="small" :disabled="!instance.url || busy || editBusy" @click="run(() => update(instance))">检查更新</n-button>
            <n-button size="small" :disabled="statisticsBusy" @click="openStatistics(instance)">统计</n-button>
            <n-button size="small" :disabled="busy" @click="run(() => reset(instance), '调度状态已重置')">重置调度</n-button>
            <n-button size="small" quaternary type="error" :disabled="busy || editBusy || deleteBusy" @click="askDelete(instance)">删除</n-button>
          </div>
        </article>
      </div>
      <p v-else-if="loaded && instances.length" class="source-instance-empty muted" role="status">没有匹配「{{ instanceQuery }}」的实例。<n-button text type="primary" @click="instanceQuery = ''">清除筛选</n-button></p>
      <p v-else-if="loaded && sourcePlugin" class="source-instance-empty muted">暂无实例。{{ plugin.source?.instances === 'multiple' ? '点击右上角「新建实例」开始配置。' : '宿主会在插件就绪后自动创建唯一实例。' }}</p>
    </div>
  </n-card>

  <n-modal :show="editingPlugin !== null" preset="card" :title="`${editing ? '编辑' : '新建'}音源实例 · ${editingPlugin?.name || ''}`" class="form-modal wide-modal" :closable="!editBusy" :mask-closable="!editBusy" :close-on-esc="!editBusy" @update:show="value => { if (!value) closeEdit() }">
    <error-notice :error="editError" />
    <n-form v-if="editingPlugin" label-placement="top" :disabled="editBusy" @submit.prevent="runEdit(save)">
      <n-form-item :label="editingPlugin.source.instance.payload ? '实例名称（可选，留空自动识别）' : '实例名称（可选）'">
        <div class="field-control"><n-input v-model:value="name" :placeholder="editingPlugin.source.instance.payload ? '留空将自动识别脚本声明的名称（@name）' : '留空使用插件名称'" /><small v-if="editing" class="muted">{{ editingPlugin.source.instance.payload ? '清空名称保存将恢复使用脚本自动识别的名称' : '清空名称保存将恢复使用插件名称' }}</small></div>
      </n-form-item>
      <n-checkbox v-model:checked="enabled">启用此实例</n-checkbox>
      <template v-if="editingPlugin.source.instance.payload">
        <h3 class="section-toolbar">{{ editingPlugin.source.instance.payload.label }}</h3>
        <n-tabs v-model:value="payloadMode" type="segment">
          <n-tab-pane v-if="editing && editing.payloadBytes !== null" name="keep" tab="保持现有主体" :disabled="editBusy">
            <p class="muted">已有主体 {{ size(editing.payloadBytes) }}，编辑字段不会回读或暴露主体。</p><p v-if="editing.url" class="break-url muted">来源：{{ editing.url }}</p><n-checkbox v-if="editing.url" v-model:checked="clearUrl">清除来源 URL 并关闭自动更新</n-checkbox>
          </n-tab-pane>
          <n-tab-pane name="file" tab="文件上传" :disabled="editBusy">
            <label class="file-picker"><input type="file" :accept="editingPlugin.source.instance.payload.accept.join(',')" :disabled="editBusy" @change="chooseFile" /><span>{{ file ? `${file.name} · ${size(file.size)}` : `选择${editingPlugin.source.instance.payload.label}` }}</span></label><small class="muted">支持 {{ editingPlugin.source.instance.payload.accept.join('、') || '任意文件' }}，最大 {{ size(editingPlugin.source.instance.payload.maxBytes) }}。上传新主体时清除来源 URL 与自动更新。</small>
          </n-tab-pane>
          <n-tab-pane v-if="editingPlugin.source.instance.payload.urlImport" name="url" tab="URL 导入" :disabled="editBusy">
            <p v-if="editing?.payloadBytes === null" class="muted">空白唯一实例由宿主下载、验证并完成首配；失败时保留草稿。</p><p v-else class="muted">新实例由宿主下载并验证；已有实例先保存来源，再立即检查主体更新。失败时来源仍已保存。</p><n-form-item label="完整 HTTP(S) 来源 URL"><n-input v-model:value="url" :maxlength="4096" /></n-form-item>
          </n-tab-pane>
        </n-tabs>
        <n-checkbox v-model:checked="autoUpdate" :disabled="editBusy || payloadMode === 'file' || clearUrl || (payloadMode === 'keep' && !editing?.url)">每日自动检查来源更新（北京时间 03:00）</n-checkbox>
      </template>
      <h3 class="section-toolbar">实例字段</h3>
      <dynamic-fields v-model="fields" v-model:cleared="cleared" :schema="editingPlugin.source.instance.fields" :saved="editing?.fields || {}" />
      <n-space justify="end"><n-button :disabled="editBusy" @click="closeEdit()">取消</n-button><n-button type="primary" attr-type="submit" :loading="editBusy">验证并保存</n-button></n-space>
    </n-form>
  </n-modal>

  <n-modal :show="testing !== null" preset="card" :title="`测试取链 · ${testing?.name || ''}`" class="form-modal wide-modal" :closable="!testBusy" :mask-closable="!testBusy" :close-on-esc="!testBusy" @update:show="value => { if (!value) closeTest() }">
    <error-notice :error="testError" hide-reason />
    <small class="muted">音源返回地址即计为取链成功。测试还会验证音频，验证结果会影响主力音源的调度。</small>
    <p v-if="testing && detailErrors.has(testing.id)" class="danger-text">{{ detailErrors.get(testing.id) }}</p>
    <n-form label-placement="top" :disabled="testBusy || testRetrySeconds > 0" @submit.prevent="runTest(test)">
      <div class="inline-row section-toolbar"><n-input v-model:value="testQuery" placeholder="搜索测试曲目以取得可用 ID" /><n-button :loading="testBusy" :disabled="testRetrySeconds > 0" @click="runTest(searchTest)">搜曲目</n-button></div>
      <n-form-item v-if="testTracks.length" label="选择搜索结果"><n-select v-model:value="testId" :options="testTracks.map(track => ({ label: `[${platformName(track.platform)}] ${track.name} · ${track.artists.map(artist => artist.name).join(' / ')}`, value: track.id }))" /></n-form-item>
      <n-form-item label="曲目 ID（须已浏览 / 已落库）"><n-input v-model:value="testId" placeholder="tr-平台-曲目键" /></n-form-item>
      <n-alert v-if="testPlatformWarning" type="warning" class="section-toolbar">{{ testPlatformWarning }}</n-alert>
      <n-form-item label="请求音质"><n-select v-model:value="testQuality" :options="qualityOptions" /></n-form-item>
      <n-button type="primary" attr-type="submit" :loading="testBusy" :disabled="testRetrySeconds > 0">取链并进行真实媒体验证</n-button>
    </n-form>
    <p v-if="testElapsed" class="muted section-toolbar">总耗时 {{ testElapsed }} 毫秒</p>
    <n-alert v-if="testResult" type="success" class="section-toolbar">音频验证通过 · {{ testResult.track.name }} · 实际音质 {{ testResult.media.quality }} · {{ testResult.media.contentType }} · {{ testResult.media.length !== null ? size(testResult.media.length) : '长度未知' }}</n-alert>
  </n-modal>

  <n-modal :show="deleting !== null" preset="card" title="确认删除音源实例" class="form-modal" :closable="!deleteBusy" :mask-closable="!deleteBusy" :close-on-esc="!deleteBusy" @update:show="value => { if (!value) closeDelete() }">
    <error-notice :error="deleteError" /><p>删除「{{ deleting?.name }}」及其调度记录？唯一实例删除后可随插件重启自动重建草稿。</p>
    <template #footer><n-space justify="end"><n-button :disabled="deleteBusy" @click="closeDelete()">取消</n-button><n-button type="error" :loading="deleteBusy" @click="runDelete(remove, '实例已删除')">确认删除</n-button></n-space></template>
  </n-modal>

  <n-drawer :show="statisticsInstance !== null" :width="drawerWidth" :mask-closable="!statisticsBusy" :close-on-esc="!statisticsBusy" @update:show="value => { if (!value) closeStatistics() }">
    <n-drawer-content :title="`调用统计 · ${statisticsInstance?.name || ''}`" :closable="!statisticsBusy">
      <error-notice :error="statisticsError" />
      <n-space align="center" class="section-toolbar">
        <n-select :value="hours" :disabled="statisticsBusy || statisticsRetrySeconds > 0" :options="[{ label: '近 1 小时', value: 1 }, { label: '近 24 小时', value: 24 }]" style="width: 180px" @update:value="value => runStatistics(() => loadStatistics(value))" />
        <n-button :loading="statisticsBusy" :disabled="statisticsRetrySeconds > 0" @click="runStatistics(loadStatistics)">刷新统计</n-button>
      </n-space>
      <template v-if="currentStats">
        <div class="metric-row"><div><small>调用 / 成功 / 失败</small><strong>{{ currentStats.summary.calls }} / {{ currentStats.summary.success }} / {{ currentStats.summary.failed }}</strong></div><div><small>平均 / 最大耗时</small><strong>{{ currentStats.summary.averageMs }} / {{ currentStats.summary.maxMs }} 毫秒</strong></div><div><small>取消 / 降档 / 尝试</small><strong>{{ currentStats.summary.cancelled }} / {{ currentStats.summary.downgrades }} / {{ currentStats.summary.attempts }}</strong></div><div><small>正在调用</small><strong>{{ currentStats.inFlight }}</strong></div></div>
        <p class="muted">本实例自 {{ dateTime(currentStats.since) }} 起累计调用 {{ currentStats.total.calls }} 次，成功 {{ currentStats.total.success }} 次。首次调用或查询统计时开始计数，宿主重启后清零。</p>
        <h3>平台 / 动作分组</h3>
        <div class="table-scroll"><n-table :bordered="false"><thead><tr><th>平台 / 动作</th><th>调用</th><th>成功 / 失败</th><th>平均耗时</th><th>错误类别</th></tr></thead><tbody><tr v-for="group in currentStats.groups" :key="`${group.platform}-${group.action}`"><td>{{ platformName(group.platform) }} / {{ label(group.action) }}</td><td>{{ group.calls }}</td><td>{{ group.success }} / {{ group.failed }}</td><td>{{ group.averageMs }} 毫秒</td><td>{{ Object.entries(group.errors).map(([key, count]) => `${key}: ${count}`).join('；') || '—' }}</td></tr><tr v-if="!currentStats.groups.length"><td colspan="5" class="muted">当前窗口暂无调用分组。</td></tr></tbody></n-table></div>
        <h3 class="section-toolbar">调度与冷却</h3>
        <p class="muted">主力音源按平台和动作分别保留近 7 天内最多 32 个评分样本，宿主重启后可恢复。取链评分包含媒体验证。</p>
        <div class="table-scroll"><n-table :bordered="false"><thead><tr><th>平台 / 动作</th><th>评分</th><th>样本 / 连续失败</th><th>冷却 / 暂停</th><th>p50 / p95 / p99</th></tr></thead><tbody><tr v-for="schedule in currentSchedules" :key="`${schedule.platform}-${schedule.action}`"><td>{{ platformName(schedule.platform) }} / {{ label(schedule.action) }}</td><td>{{ schedule.score.toFixed(2) }}</td><td>{{ schedule.samples }} / {{ schedule.consecutiveFailures }}</td><td>{{ dateTime(schedule.coolingUntil) }} / {{ dateTime(schedule.retryUntil) }}</td><td>{{ schedule.p50Ms }} / {{ schedule.p95Ms }} / {{ schedule.p99Ms }} 毫秒</td></tr><tr v-if="!currentSchedules.length"><td colspan="5" class="muted">暂无调度记录；兜底音源只在主力拿不到时逐个尝试，不评分。</td></tr></tbody></n-table></div>
        <h3 class="section-toolbar">最近调用（最多 100 条）</h3>
        <div class="table-scroll"><n-table :bordered="false"><thead><tr><th>时间 / 曲目</th><th>平台 / 动作</th><th>音质</th><th>耗时 / 尝试</th><th>结果</th></tr></thead><tbody><tr v-for="(call, index) in currentStats.recent" :key="index"><td>{{ dateTime(call.at) }}<small>{{ call.song }} · {{ call.singer }}</small></td><td>{{ platformName(call.platform) }} / {{ label(call.action) }}</td><td>{{ call.requestedQuality || '—' }} → {{ call.quality || '—' }}</td><td>{{ call.durationMs }} 毫秒 / {{ call.attempts }}</td><td>{{ label(call.outcome) }}<small v-if="call.errorCategory" class="danger-text">{{ call.errorCategory }}</small></td></tr><tr v-if="!currentStats.recent.length"><td colspan="5" class="muted">当前窗口暂无调用明细。</td></tr></tbody></n-table></div>
      </template>
    </n-drawer-content>
  </n-drawer>
</template>
