<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { NButton, NCheckbox, NEmpty, NInput, NSelect, NSpace, NSpin, NTag } from 'naive-ui'
import { api, fetchPluginIndex } from '../api'
import type { IndexPlugin, IndexView, Plugin, PluginKind } from '../types'
import { useTask } from '../state/tasks'
import { label, size } from '../utils/format'
import ErrorNotice from './ErrorNotice.vue'
const emit = defineEmits<{ installed: [plugin: Plugin] }>()
const { run, busy, error } = useTask()
const index = ref<IndexView | null>(null)
const url = ref('')
const kind = ref<PluginKind | 'all'>('all')
const versions = reactive<Record<string, string>>({})
const statuses = reactive<Record<string, string>>({})
const selected = ref<string[]>([])
async function load(): Promise<void> {
  const response = await fetchPluginIndex(url.value)
  index.value = response
  for (const plugin of response.plugins) {
    // 索引可能落后于手动安装的包，不能把旧包预选为重装目标。
    versions[plugin.id] = plugin.installed && !plugin.updateAvailable
      ? plugin.versions.find(item => item.compatible && item.version === plugin.installedVersion)?.version || ''
      : plugin.latestCompatibleVersion || plugin.versions.find(item => item.compatible)?.version || ''
  }
  selected.value = response.plugins.filter(plugin => !plugin.installed && versions[plugin.id]).map(plugin => plugin.id)
}
function isUpdate(plugin: IndexPlugin): boolean {
  return plugin.versions.some(item => item.compatible && item.version === versions[plugin.id] && item.updateAvailable)
}
function installLabel(plugin: IndexPlugin): string {
  if (!plugin.installed) return '一键安装'
  if (versions[plugin.id] === plugin.installedVersion) return '重装此版本'
  return isUpdate(plugin) ? '一键升级' : '切换版本'
}
async function install(plugin: IndexPlugin): Promise<void> {
  const version = versions[plugin.id]; if (!version || !index.value) throw new Error('请选择兼容的插件版本')
  statuses[plugin.id] = '正在下载、校验并首次启动…'
  try {
    const expectedVersion = plugin.installed && (version === plugin.installedVersion || isUpdate(plugin)) ? plugin.installedVersion : undefined
    const response = await api<{ plugin: Plugin }>('/plugins/install/index', {
      method: 'POST', body: { indexUrl: index.value.url, id: plugin.id, version, upgrade: plugin.installed, expectedVersion },
    })
    statuses[plugin.id] = `已完成 · ${label(response.plugin.state)}`
    if (response.plugin.version !== plugin.installedVersion) {
      for (const item of plugin.versions) item.updateAvailable = false
    }
    plugin.installed = true; plugin.installedVersion = response.plugin.version; plugin.installedKind = response.plugin.kind; plugin.updateAvailable = false
    selected.value = selected.value.filter(id => id !== plugin.id)
    emit('installed', response.plugin)
  } catch (cause) { statuses[plugin.id] = '安装失败，请查看错误说明'; throw cause }
}
async function installSelected(): Promise<void> { for (const plugin of index.value?.plugins ?? []) if (selected.value.includes(plugin.id)) await install(plugin) }
function select(id: string, checked: boolean): void { selected.value = checked ? [...selected.value, id] : selected.value.filter(value => value !== id) }
onMounted(() => { void run(load) })
</script>
<template><error-notice :error="error" /><div class="inline-row section-toolbar"><n-input v-model:value="url" placeholder="留空使用宿主默认索引；也可输入第三方索引 URL" /><n-button :loading="busy" @click="run(load)">读取索引</n-button></div><n-space justify="space-between" align="center" class="section-toolbar"><n-select v-model:value="kind" :options="[{ label: '全部插件', value: 'all' }, { label: '音源', value: 'source' }, { label: '平台', value: 'platform' }, { label: '服务', value: 'service' }]" style="width: 160px" /><n-button type="primary" :loading="busy" :disabled="!selected.length || !index" @click="run(installSelected, '所选插件安装完成')">安装所选（{{ selected.length }}）</n-button></n-space><p class="muted security-note">插件是原生程序，具有宿主进程权限。仅安装你信任的索引与版本；版本兼容性和包摘要由宿主重新核验。</p><n-spin :show="busy && !index"><n-empty v-if="!index?.plugins.length && !busy" description="没有可用的索引内容" /><div class="market-list"><article v-for="plugin in index?.plugins.filter(item => kind === 'all' || item.kind === kind) || []" :key="plugin.id" class="market-item"><n-checkbox :checked="selected.includes(plugin.id)" :disabled="busy || !versions[plugin.id] || (plugin.installed && plugin.installedKind !== plugin.kind)" :aria-label="`选择 ${plugin.name}`" @update:checked="value => select(plugin.id, value)" /><div class="market-description"><n-space align="center"><h3>{{ plugin.name }}</h3><n-tag size="small">{{ label(plugin.kind) }}</n-tag><n-tag v-if="plugin.installed" size="small" type="success">已安装 {{ plugin.installedVersion }}</n-tag></n-space><small class="muted">{{ plugin.id }}</small><p>{{ plugin.description }}</p><small v-if="statuses[plugin.id]" role="status">{{ statuses[plugin.id] }}</small><small v-if="plugin.installedKind && plugin.installedKind !== plugin.kind" class="danger-text">已安装类型不同，禁止覆盖</small></div><div class="market-install"><n-select :value="versions[plugin.id] || null" :options="plugin.versions.map(version => ({ label: `${version.version}${version.compatible ? '' : ' · 不兼容'} · ${size(version.size)}`, value: version.version, disabled: !version.compatible }))" :disabled="busy" @update:value="value => { versions[plugin.id] = value }" /><n-button :type="plugin.installed ? 'default' : 'primary'" :disabled="busy || !versions[plugin.id] || (plugin.installed && plugin.installedKind !== plugin.kind)" @click="run(() => install(plugin), '插件已安装')">{{ installLabel(plugin) }}</n-button></div></article></div></n-spin></template>
