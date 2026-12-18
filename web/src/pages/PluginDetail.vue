<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { NAlert, NButton, NCard, NCheckbox, NEmpty, NForm, NFormItem, NInput, NSpace, NTag } from 'naive-ui'
import { api, asApiError } from '../api'
import type { FieldValue, Plugin } from '../types'
import { useTask } from '../state/tasks'
import { fieldDraft, serializeFields, validateFields } from '../utils/fields'
import { label, platformName, statusType } from '../utils/format'
import { isPluginTransitioning, matchesCategory, pluginCategory, pluginDetailPath, pluginHubPath, pluginStatus, pluginTypeLabel, type PluginCategory } from '../utils/plugins'
import { copyText, serviceUrls } from '../utils/urls'
import ErrorNotice from '../components/ErrorNotice.vue'
import Glyph from '../components/Glyph.vue'
import DynamicFields from '../components/DynamicFields.vue'
import SourceInstances from '../components/SourceInstances.vue'

const route = useRoute(); const router = useRouter()
const { run, busy, error } = useTask()
const { run: runSettings, busy: settingsBusy, error: settingsError } = useTask()
const { run: runMount, busy: mountBusy, error: mountError } = useTask()
const { run: runAddress, error: addressError } = useTask()
const plugin = ref<Plugin | null>(null)
const sourceInstances = ref<InstanceType<typeof SourceInstances> | null>(null)
const settingsDraft = ref<Record<string, FieldValue>>({}); const cleared = ref(new Set<string>())
const settingsSavedWarning = ref(false)
const segment = ref(''); const rootMount = ref(false)
let disposed = false
const id = computed(() => typeof route.params.id === 'string' ? route.params.id : '')
const pathCategory = computed<PluginCategory>(() => route.path.startsWith('/admin/clients/') ? 'clients' : 'sources')
const category = computed(() => plugin.value ? pluginCategory(plugin.value.kind) : pathCategory.value)
const categoryTitle = computed(() => category.value === 'clients' ? '客户端管理' : '音源管理')
const connectable = computed(() => Boolean(plugin.value?.enabled && plugin.value.state === 'ready' && !plugin.value.fault && !plugin.value.manifestMissing))
const addresses = computed(() => {
  const current = plugin.value
  return current?.service ? serviceUrls(window.location.origin, { segment: current.segment || current.service.segment, rootMount: current.rootMount, rootPaths: current.service.rootPaths }) : []
})

function applyPlugin(next: Plugin, reset: 'settings' | 'mount' | null = null): void {
  const initial = !plugin.value
  plugin.value = next
  // 轮询只更新实际状态，不能覆盖管理员尚未保存的表单草稿。
  if (initial || reset === 'settings') { settingsDraft.value = fieldDraft(next.settingsSchema, next.settings); cleared.value = new Set() }
  if (initial || reset === 'mount') { segment.value = next.segment || next.service?.segment || ''; rootMount.value = next.rootMount }
}
async function readPlugin(reset: 'settings' | 'mount' | null = null): Promise<void> {
  // index / services 都是合法插件 ID，统一使用 installed 详情别名。
  const requestedId = id.value
  const response = await api<{ plugin: Plugin }>(`/plugins/installed/${encodeURIComponent(requestedId)}`)
  if (disposed || requestedId !== id.value) return
  if (!matchesCategory(response.plugin.kind, pathCategory.value)) { await router.replace(pluginDetailPath(response.plugin)); return }
  applyPlugin(response.plugin, reset)
}
async function load(): Promise<void> { await readPlugin() }
async function refresh(): Promise<void> { await Promise.all([run(load), sourceInstances.value?.refresh()]) }
async function saveSettings(): Promise<void> {
  const current = plugin.value; if (!current) return
  const invalid = validateFields(current.settingsSchema, settingsDraft.value, current.settings, cleared.value); if (invalid) throw new Error(invalid)
  settingsSavedWarning.value = false
  try {
    const response = await api<{ plugin: Plugin }>(`/plugins/${encodeURIComponent(current.id)}/settings`, { method: 'PUT', body: { settings: serializeFields(current.settingsSchema, settingsDraft.value, current.settings, cleared.value) } })
    applyPlugin(response.plugin, 'settings')
  } catch (cause) {
    if (asApiError(cause).code === 'unavailable') { settingsSavedWarning.value = true; await readPlugin('settings').catch(() => undefined) }
    throw cause
  }
}
async function saveMount(): Promise<void> {
  const current = plugin.value; if (!current) return
  const value = segment.value.trim()
  if (!/^[a-z][a-z0-9-]{0,31}$/.test(value)) throw new Error('路径段须为 1–32 个小写字母、数字或连字符，以字母开头且不含 /')
  const response = await api<{ plugin: Plugin }>(`/plugins/${encodeURIComponent(current.id)}/mount`, { method: 'PUT', body: { segment: value, rootMount: rootMount.value } })
  applyPlugin(response.plugin, 'mount')
}
onMounted(() => { void run(load) })
const timer = setInterval(() => { if (plugin.value && isPluginTransitioning(plugin.value.state)) { void run(load); void sourceInstances.value?.refresh() } }, 3000)
onUnmounted(() => { disposed = true; clearInterval(timer); settingsDraft.value = {}; cleared.value = new Set() })
</script>

<template>
  <div class="plugin-detail-toolbar"><n-button @click="router.push(pluginHubPath(category))"><glyph name="back" :size="17" />返回{{ categoryTitle }}</n-button><n-button :loading="busy" :disabled="settingsBusy || mountBusy" @click="refresh"><glyph name="refresh" :size="17" />刷新</n-button></div>
  <header class="plugin-detail-heading">
    <h1>{{ plugin?.name || plugin?.id || id }}</h1>
    <template v-if="plugin"><span class="muted plugin-detail-version">v{{ plugin.version || '—' }}</span><n-tag size="small" :bordered="false">{{ pluginTypeLabel(plugin) }}</n-tag><n-tag size="small" :type="statusType(pluginStatus(plugin))" :bordered="false">{{ plugin.manifestMissing ? '清单损坏' : !plugin.enabled && !plugin.fault ? '已停用' : label(pluginStatus(plugin)) }}</n-tag></template>
  </header>
  <error-notice :error="error" />
  <p v-if="!plugin && busy" class="muted" role="status">正在读取插件内部设置…</p>
  <n-empty v-if="!plugin && !busy && error" class="empty-state" description="无法读取此插件，请返回目录刷新后重试" />
  <template v-if="plugin">
    <n-alert v-if="plugin.manifestMissing" type="error" class="plugin-state-notice">清单缺失或损坏，内部设置暂不可用。请返回{{ categoryTitle }}升级 / 重装插件。<n-button text type="primary" size="small" @click="router.push(pluginHubPath(category))">返回目录重装</n-button></n-alert>
    <n-alert v-else-if="plugin.fault || plugin.state === 'fault'" type="warning" class="plugin-state-notice">插件故障锁定，内部设置仍可查看与保存。请返回{{ categoryTitle }}{{ plugin.enabled ? '点击「解除故障」' : '先启用，再点击「解除故障」' }}。<small v-if="plugin.lastError" class="danger-text">{{ plugin.lastError }}</small></n-alert>
    <n-alert v-else-if="!plugin.enabled" type="info" class="plugin-state-notice">插件已停用，内部设置仍可查看与保存。需要运行时，请返回{{ categoryTitle }}启用插件。</n-alert>

    <template v-if="!plugin.manifestMissing">
      <source-instances v-if="plugin.kind === 'source' && plugin.source" ref="sourceInstances" :plugin="plugin" />

      <n-card v-if="plugin.kind === 'platform'" title="提供的平台与能力" :bordered="false" class="section-card">
        <div class="plugin-platform-list"><article v-for="platform in plugin.platform?.platforms || []" :key="platform.id" class="plugin-platform-item"><div><h3>{{ platformName(platform.id, platform.name) }}</h3><small class="muted">平台 ID：{{ platform.id }}</small></div><n-space :size="6"><n-tag v-for="capability in platform.capabilities" :key="capability" size="small" :bordered="false">{{ label(capability) }}</n-tag><span v-if="!platform.capabilities.length" class="muted">未声明额外能力</span></n-space></article></div>
        <p v-if="!plugin.platform?.platforms.length" class="muted">当前插件未提供可读取的平台声明。</p>
        <small v-if="!plugin.settingsSchema.length" class="muted plugin-no-settings">此插件未声明额外参数，无需配置。</small>
      </n-card>

      <template v-if="plugin.kind === 'service' && plugin.service">
        <n-card title="接入地址预览" :bordered="false" class="section-card">
          <p>{{ plugin.service.label || plugin.name }}。以下地址来自当前实际挂载配置；客户端可使用账户口令或个人 API key。</p>
          <n-alert v-if="!connectable" type="warning" class="section-toolbar">当前{{ !plugin.enabled ? '插件未启用' : `插件状态为「${label(pluginStatus(plugin))}」` }}，以下地址暂不可连接。</n-alert>
          <error-notice :error="addressError" />
          <div v-for="url in addresses" :key="url" class="service-address"><code>{{ url }}</code><n-button size="small" @click="runAddress(() => copyText(url), '接入地址已复制')"><glyph name="copy" :size="16" />复制</n-button></div>
          <small v-if="!plugin.rootMount" class="muted">根路径挂载已关闭，仅开放 /{{ plugin.segment || plugin.service.segment }} 路径段。</small>
          <small v-else-if="!plugin.service.rootPaths.length" class="muted">此插件未声明根路径，仅开放路径段地址。</small>
          <n-button text type="primary" class="section-toolbar" @click="router.push('/account#keys')">管理个人 API key <glyph name="chevronRight" :size="16" /></n-button>
        </n-card>
        <n-card title="服务挂载设置" :bordered="false" class="section-card">
          <error-notice :error="mountError" />
          <n-form label-placement="top" :disabled="mountBusy || busy" class="narrow-form" @submit.prevent="runMount(saveMount, '服务挂载已保存，接入地址已更新')">
            <n-form-item label="路径段（不含 /）"><n-input v-model:value="segment" :maxlength="32" placeholder="例如 subsonic" /></n-form-item>
            <n-checkbox v-model:checked="rootMount">同时开放清单声明的根路径</n-checkbox>
            <p class="muted section-toolbar">清单根路径：{{ plugin.service.rootPaths.join('、') || '无' }}。关闭根挂载后仍可通过 /{{ segment || '路径段' }} 接入。</p>
            <p class="muted security-note">/web、/healthz 为保留前缀；与其他启用服务的路径段或根路径重叠时，宿主会拒绝保存。挂载修改无需重启插件。</p>
            <n-button type="primary" attr-type="submit" :loading="mountBusy">保存挂载</n-button>
          </n-form>
        </n-card>
      </template>

      <n-card v-if="plugin.settingsSchema.length" title="插件参数设置" :bordered="false" class="section-card">
        <error-notice :error="settingsError" />
        <n-alert v-if="settingsSavedWarning" type="warning" class="section-toolbar">设置已经保存，但实时下发失败。已尝试重新读取保存值；返回目录重启插件后会应用已保存设置，不代表设置已回滚。</n-alert>
        <n-form label-placement="top" :disabled="settingsBusy || busy" class="narrow-form" @submit.prevent="runSettings(saveSettings, '插件参数已保存')"><dynamic-fields v-model="settingsDraft" v-model:cleared="cleared" :schema="plugin.settingsSchema" :saved="plugin.settings" /><n-button type="primary" attr-type="submit" :loading="settingsBusy">保存插件参数</n-button></n-form>
      </n-card>
    </template>
  </template>
</template>
