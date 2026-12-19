<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref } from 'vue'
import { useRouter } from 'vue-router'
import { NAlert, NButton, NCard, NCheckbox, NEmpty, NInput, NSelect, NSpace, NSpin, NTag } from 'naive-ui'
import { api } from '../api'
import type { IndexPlugin, IndexView, Plugin, SourceInstance, SourcePlugin } from '../types'
import { auth } from '../state/auth'
import { useTask } from '../state/tasks'
import { label, size } from '../utils/format'
import { compatibleVersions, installablePlugins, isPluginTransitioning, matchesCategory, matchingIndexPlugin, pluginDetailPath, pluginStatus, pluginSummary, type PluginCategory } from '../utils/plugins'
import PageHeading from './PageHeading.vue'
import ErrorNotice from './ErrorNotice.vue'
import Glyph from './Glyph.vue'
import PluginManualInstallModal from './PluginManualInstallModal.vue'
import PluginInstalledCard from './PluginInstalledCard.vue'
import SourceDispatch from './SourceDispatch.vue'

const props = defineProps<{ category: PluginCategory }>()
const router = useRouter()
const { run: runInstalled, busy: installedBusy, error: installedError } = useTask()
// 索引可能离线，必须独立于已安装插件列表加载。
const { run: runIndex, busy: indexBusy, error: indexError } = useTask()
const { run: runSummary, error: summaryError } = useTask()
const { run: runInstall, busy: installBusy, error: installError } = useTask()
const plugins = ref<Plugin[]>([])
const loaded = ref(false)
const sources = ref(new Map<string, SourcePlugin>())
const summaryLoaded = ref(false)
const index = ref<IndexView | null>(null)
const indexUrl = ref('')
const useMirror = ref(localStorage.getItem('lxsc.pluginMirror') === '1')
function setMirror(value: boolean): void {
  useMirror.value = value
  localStorage.setItem('lxsc.pluginMirror', value ? '1' : '0')
  void runIndex(loadIndex)
}
const versions = reactive<Record<string, string>>({})
const statuses = reactive<Record<string, string>>({})
const installingId = ref<string | null>(null)
const manualShow = ref(false)
const otherCategoryPlugin = ref<Plugin | null>(null)
let installedRevision = 0
let summaryRevision = 0
const isSources = computed(() => props.category === 'sources')
// 以已安装目录为全集；概览尚未返回实例的插件也必须可见，生命周期状态采用目录最新值。
const sourcePlugins = computed<SourcePlugin[]>(() => plugins.value.filter(plugin => plugin.kind === 'source' && plugin.source).map(plugin => ({
  id: plugin.id, name: plugin.name, version: plugin.version, description: plugin.description,
  enabled: plugin.enabled, state: pluginStatus(plugin), source: plugin.source!, instances: sources.value.get(plugin.id)?.instances ?? [],
})))
const installed = computed(() => plugins.value.filter(plugin => matchesCategory(plugin.kind, props.category)))
const available = computed(() => installablePlugins(index.value?.plugins ?? [], props.category, plugins.value))
const heading = computed(() => isSources.value ? { title: '音源与元数据插件', description: '在这里安装、启停、升级与卸载插件；点击卡片进入插件自己的音源实例与参数设置。' } : { title: '客户端服务插件', description: '在这里管理插件的安装与运行；点击卡片进入插件自己的挂载路径、接入地址与参数设置。' })

async function loadInstalled(): Promise<void> {
  const revision = installedRevision
  const response = await api<{ installedCount: number; items: Plugin[] }>('/plugins')
  // 迟到的列表响应不能覆盖卡片操作刚返回的新状态。
  if (revision !== installedRevision) return
  plugins.value = response.items; auth.installedCount = response.installedCount; loaded.value = true
}
async function loadSummary(): Promise<void> {
  if (!isSources.value) return
  const revision = summaryRevision
  const response = await api<{ items: SourcePlugin[] }>('/sources')
  // 迟到的概览响应不能覆盖调度卡片刚保存的实例。
  if (revision !== summaryRevision) return
  sources.value = new Map(response.items.map(plugin => [plugin.id, plugin])); summaryLoaded.value = true
}
async function loadIndex(): Promise<void> {
  const value = indexUrl.value.trim()
  const params = new URLSearchParams()
  if (value) params.set('url', value)
  if (useMirror.value) params.set('mirror', 'true')
  const query = params.toString()
  const response = await api<IndexView>(`/plugins/index${query ? `?${query}` : ''}`)
  index.value = response
  for (const plugin of response.plugins) {
    const compatible = compatibleVersions(plugin)
    if (!compatible.some(version => version.version === versions[plugin.id])) versions[plugin.id] = compatible.find(version => version.version === plugin.latestCompatibleVersion)?.version || compatible[0]?.version || ''
  }
}
function refresh(): void { void runInstalled(loadInstalled); void runIndex(loadIndex); if (isSources.value) void runSummary(loadSummary) }
async function refreshQuietly(reloadInstalled = true): Promise<void> {
  // 两阶段安装失败后也核对实际结果；刷新失败不能把弹窗错误再显示到底页。
  await Promise.all([...(reloadInstalled ? [runInstalled(() => loadInstalled().catch(() => undefined))] : []), runIndex(() => loadIndex().catch(() => undefined)), ...(isSources.value ? [runSummary(() => loadSummary().catch(() => undefined))] : [])])
}
function updatePlugin(plugin: Plugin): void {
  installedRevision++
  plugins.value = [...plugins.value.filter(item => item.id !== plugin.id), plugin].sort((a, b) => a.id.localeCompare(b.id))
  auth.installedCount = plugins.value.length
}
function updateInstance(instance: SourceInstance): void {
  // 每个成功实例都推进修订号，批量移动部分失败时成功项也不能被旧 GET 覆盖。
  summaryRevision++
  const plugin = sources.value.get(instance.pluginId) ?? sourcePlugins.value.find(item => item.id === instance.pluginId)
  if (!plugin || !plugins.value.some(item => item.id === instance.pluginId)) return
  const instances = [...plugin.instances]
  const index = instances.findIndex(item => item.id === instance.id)
  if (index < 0) instances.push(instance); else instances[index] = instance
  sources.value.set(plugin.id, { ...plugin, instances })
}
function removePlugin(id: string): void {
  installedRevision++; summaryRevision++
  plugins.value = plugins.value.filter(plugin => plugin.id !== id); sources.value.delete(id)
  auth.installedCount = plugins.value.length
  const item = index.value?.plugins.find(plugin => plugin.id === id)
  if (item) { item.installed = false; item.installedVersion = null; item.installedKind = null; item.updateAvailable = false }
}
function installedPlugin(plugin: Plugin): void {
  updatePlugin(plugin)
  const item = matchingIndexPlugin(index.value?.plugins ?? [], plugin)
  if (item) { item.installed = true; item.installedVersion = plugin.version; item.installedKind = plugin.kind; item.updateAvailable = false }
  otherCategoryPlugin.value = matchesCategory(plugin.kind, props.category) ? null : plugin
}
async function install(plugin: IndexPlugin): Promise<void> {
  const version = versions[plugin.id]
  if (!index.value || !compatibleVersions(plugin).some(item => item.version === version)) throw new Error('请选择兼容的插件版本')
  installingId.value = plugin.id; statuses[plugin.id] = '正在下载、校验并首次启动…'
  try {
    const response = await api<{ plugin: Plugin }>('/plugins/install/index', { method: 'POST', body: { indexUrl: index.value.url, id: plugin.id, version, upgrade: false, mirror: useMirror.value } })
    statuses[plugin.id] = `安装完成 · ${label(response.plugin.state)}`
    installedPlugin(response.plugin)
  } catch (cause) { statuses[plugin.id] = '安装未完成，请查看错误说明'; throw cause }
  finally { installingId.value = null; await refreshQuietly() }
}
function summary(plugin: Plugin): string {
  if (plugin.kind === 'source' && !plugin.manifestMissing) {
    if (summaryError.value) return '实例概览暂不可用，可进入设置查看'
    if (!summaryLoaded.value) return '正在读取实例概览…'
  }
  return pluginSummary(plugin, sources.value.get(plugin.id)?.instances)
}
onMounted(refresh)
const timer = setInterval(() => {
  if (installed.value.some(plugin => isPluginTransitioning(plugin.state))) { void runInstalled(loadInstalled); if (isSources.value) void runSummary(loadSummary) }
}, 3000)
onUnmounted(() => clearInterval(timer))
</script>

<template>
  <page-heading :title="heading.title" :description="heading.description" eyebrow="管理员控制台">
    <n-space>
      <n-button @click="manualShow = true"><glyph name="upload" :size="17" />手动安装</n-button>
      <n-button :loading="installedBusy || indexBusy" :disabled="installBusy" @click="refresh"><glyph name="refresh" :size="17" />刷新</n-button>
    </n-space>
  </page-heading>
  <n-alert v-if="otherCategoryPlugin" type="info" class="section-toolbar" role="status">
    「{{ otherCategoryPlugin.name || otherCategoryPlugin.id }}」已安装，属于{{ otherCategoryPlugin.kind === 'service' ? '客户端服务' : '音源与元数据' }}分类，不会显示在当前目录。
    <n-button text type="primary" @click="router.push(pluginDetailPath(otherCategoryPlugin))">进入该插件设置 <glyph name="chevronRight" :size="16" /></n-button>
  </n-alert>

  <section aria-labelledby="installed-plugins-title">
    <div class="plugin-section-heading"><h2 id="installed-plugins-title">已安装插件</h2><span class="muted">{{ installed.length }} 个插件 · 点击卡片进入设置</span></div>
    <error-notice :error="installedError" />
    <p v-if="summaryError && isSources" class="muted security-note">实例概览暂时无法读取，已安装插件仍可正常进入设置。</p>
    <n-spin :show="installedBusy && !loaded">
      <n-card v-if="loaded && !installed.length" :bordered="false" class="empty-state"><n-empty :description="isSources ? '尚未安装音源或元数据插件' : '尚未安装客户端服务插件'"><template #extra><span class="muted">从下方可安装插件选择，或使用右上角「手动安装」。</span></template></n-empty></n-card>
      <div class="plugin-grid">
        <plugin-installed-card v-for="plugin in installed" :key="plugin.id" :plugin="plugin" :summary="summary(plugin)" :index-plugin="matchingIndexPlugin(index?.plugins ?? [], plugin)" :index-url="index?.url" :mirror="useMirror" @updated="updatePlugin" @removed="removePlugin" @changed="refreshQuietly" />
      </div>
    </n-spin>
  </section>

  <source-dispatch v-if="isSources && summaryLoaded" :plugins="sourcePlugins" @updated="updateInstance" />

  <section aria-labelledby="available-plugins-title" class="plugin-available-section">
    <div class="plugin-section-heading"><h2 id="available-plugins-title">可安装插件</h2><span class="muted">仅显示尚未安装的兼容插件</span></div>
    <n-card :bordered="false">
      <form class="inline-row plugin-index-form" @submit.prevent="runIndex(loadIndex)"><n-input v-model:value="indexUrl" :disabled="indexBusy || installBusy" :input-props="{ 'aria-label': '自定义插件索引 URL' }" placeholder="留空使用宿主默认索引；也可填写自定义索引 URL" /><n-checkbox :checked="useMirror" :disabled="indexBusy || installBusy" @update:checked="setMirror">GitHub 镜像加速（gh-proxy.org）</n-checkbox><n-button attr-type="submit" :loading="indexBusy" :disabled="installBusy">读取索引</n-button></form>
      <error-notice :error="indexError" />
      <p v-if="indexError" class="muted security-note">索引暂不可用，不影响上方已安装插件。也可点击「手动安装」使用 URL 或本地插件包。</p>
      <error-notice :error="installError" />
      <p class="muted security-note section-toolbar">插件是具有宿主进程权限的原生程序，仅安装你信任的索引和版本；兼容性、包摘要与身份由宿主重新核验。</p>
      <n-spin :show="indexBusy && !index">
        <n-empty v-if="index && !available.length && !indexBusy" class="empty-state" description="当前索引没有可安装的兼容插件"><template #extra><span class="muted">当前分类的插件均已安装，或索引未提供兼容版本。可使用「手动安装」通过 URL 或本地 .tar.gz 安装。</span></template></n-empty>
        <div class="market-list">
          <article v-for="plugin in available" :key="plugin.id" class="market-item plugin-market-item">
            <div class="market-description"><n-space align="center"><h3>{{ plugin.name || plugin.id }}</h3><n-tag size="small" :bordered="false">{{ label(plugin.kind) }}</n-tag></n-space><small class="muted">{{ plugin.id }}</small><p>{{ plugin.description || '此插件未提供简介。' }}</p><small v-if="statuses[plugin.id]" role="status">{{ statuses[plugin.id] }}</small></div>
            <div class="market-install"><n-select :value="versions[plugin.id] || null" :options="compatibleVersions(plugin).map(version => ({ label: `v${version.version} · ${size(version.size)}`, value: version.version }))" :disabled="indexBusy || installBusy" :aria-label="`${plugin.name} 的兼容版本`" @update:value="value => { versions[plugin.id] = value }" /><n-button type="primary" :loading="installingId === plugin.id" :disabled="installedBusy || indexBusy || installBusy || !versions[plugin.id]" @click="runInstall(() => install(plugin), '插件已安装')">一键安装</n-button></div>
          </article>
        </div>
      </n-spin>
    </n-card>
  </section>
  <plugin-manual-install-modal v-model:show="manualShow" @installed="installedPlugin" @changed="refreshQuietly" />
</template>
