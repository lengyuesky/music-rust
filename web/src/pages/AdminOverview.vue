<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { NButton, NCard, NGrid, NGridItem, NStatistic, NTable, NTag } from 'naive-ui'
import { api, asApiError, fetchPluginIndex, upgradeIndexPlugin } from '../api'
import type { DbMetrics, IndexView, NowPlaying, Page, Plugin, SourcePlugin, Track } from '../types'
import { auth } from '../state/auth'
import { useTask } from '../state/tasks'
import { dateTime, label, size, statusType } from '../utils/format'
import { matchingIndexPlugin, pluginDetailPath, pluginTypeLabel, pluginUpdateVersion } from '../utils/plugins'
import PageHeading from '../components/PageHeading.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
import Glyph from '../components/Glyph.vue'
const router = useRouter()
const { run: runStats, busy: statsBusy, error: statsError } = useTask()
const { run: runPlugins, busy: pluginsBusy, error: pluginsError, retrySeconds: pluginsRetry } = useTask()
const { run: runIndex, busy: indexBusy, error: indexError, retrySeconds: indexRetry } = useTask()
const { run: runUpdates, busy: updating, error: updateError, retrySeconds } = useTask()
const checking = computed(() => pluginsBusy.value || indexBusy.value)
const checkDisabled = computed(() => updating.value || !!(retrySeconds.value || indexRetry.value || pluginsRetry.value))
const index = ref<IndexView | null>(null)
const progress = ref('')
const failures = ref(new Map<string, string>())
let disposed = false
const plugins = ref<Plugin[]>([]); const sources = ref<SourcePlugin[]>([]); const now = ref<Page<NowPlaying>>({ items: [], total: 0, hasMore: false }); const tracks = ref(new Map<string, Track>())
const db = ref<DbMetrics | null>(null); const checklistOpen = ref(true)
const needsSetup = computed(() => readySources.value === 0 || plugins.value.filter(plugin => plugin.kind === 'platform' && plugin.enabled).length === 0)
const instances = computed(() => sources.value.flatMap(plugin => plugin.instances))
const readyPlugins = computed(() => plugins.value.filter(plugin => plugin.state === 'ready').length)
const faultPlugins = computed(() => plugins.value.filter(plugin => plugin.fault || plugin.manifestMissing).length)
const readySources = computed(() => instances.value.filter(instance => instance.state === 'ready').length)
const faultSources = computed(() => instances.value.filter(instance => instance.state === 'load_failed' || instance.state === 'waiting_plugin').length)
const totalDbBytes = computed(() => {
  const main = db.value?.main?.sizeBytes
  const cache = db.value?.cache?.sizeBytes
  return typeof main === 'number' && typeof cache === 'number' ? main + cache : null
})
const staleIndex = computed(() => index.value?.plugins.some(entry => {
  const installed = plugins.value.find(plugin => plugin.id === entry.id)
  return installed ? entry.installedVersion !== installed.version || entry.installedKind !== installed.kind : entry.installed
}))
const updates = computed(() => {
  const targets = new Map<string, string>()
  if (!index.value || pluginsError.value || staleIndex.value) return targets
  for (const plugin of plugins.value) {
    const entry = matchingIndexPlugin(index.value.plugins, plugin)
    const version = pluginUpdateVersion(plugin, entry)
    if (version) targets.set(plugin.id, version)
  }
  return targets
})

async function loadStats(): Promise<void> {
  const [playing, metrics] = await Promise.all([api<Page<NowPlaying>>('/stats/now-playing?page=1&limit=50'), api<DbMetrics>('/stats/db')])
  now.value = playing; db.value = metrics
  const metadata = await api<{ items: Track[] }>('/catalog/tracks', { method: 'POST', body: { ids: playing.items.map(item => item.trackId) } }); tracks.value = new Map(metadata.items.map(track => [track.id, track]))
}
async function loadPlugins(): Promise<void> {
  const [installed, available] = await Promise.all([api<{ items: Plugin[] }>('/plugins'), api<{ items: SourcePlugin[] }>('/sources')])
  plugins.value = installed.items
  sources.value = available.items
}
async function loadIndex(): Promise<void> {
  index.value = null
  index.value = await fetchPluginIndex()
}
async function checkUpdates(): Promise<void> {
  if (checking.value || checkDisabled.value) return
  failures.value.clear()
  progress.value = ''
  updateError.value = null
  await Promise.all([runPlugins(loadPlugins), runIndex(loadIndex)])
}
function refresh(): void {
  void checkUpdates()
  void runStats(loadStats)
}
async function updateAll(): Promise<void> {
  if (checking.value || !index.value || !updates.value.size) return
  const indexUrl = index.value.url
  const account = auth.user?.id
  // 固定点击时展示的版本。每个包提交后列表会变化，后续目标仍取自本次检查。
  const batch = plugins.value.flatMap(plugin => {
    const version = updates.value.get(plugin.id)
    return version ? [{ plugin, version }] : []
  })
  failures.value.clear()
  for (const [position, { plugin, version }] of batch.entries()) {
    if (disposed || !auth.user?.isAdmin || auth.user.id !== account) return
    const name = plugin.name || plugin.id
    progress.value = `正在更新 ${position + 1}/${batch.length} · ${name}`
    try {
      const installed = await upgradeIndexPlugin({ indexUrl, id: plugin.id, version, expectedVersion: plugin.version })
      plugins.value = plugins.value.map(item => item.id === installed.id ? installed : item)
    } catch (cause) {
      const problem = asApiError(cause)
      if ([401, 403, 429].includes(problem.status)) {
        progress.value = `更新已停止 · ${name}`
        index.value = null
        throw problem
      }
      failures.value.set(plugin.id, `${name} · ${problem.message}`)
    }
  }
  if (disposed || auth.user?.id !== account) return
  progress.value = '正在核对安装版本…'
  // 断连时热更新可能仍在提交。重新读取状态，不自动重放升级请求。
  await Promise.all([runPlugins(loadPlugins), runIndex(loadIndex)])
  if (pluginsError.value) {
    progress.value = '暂时无法核对安装版本，请重新检查更新'
    return
  }
  for (const { plugin, version } of batch) {
    const current = plugins.value.find(item => item.id === plugin.id)
    if (current?.kind === plugin.kind && current.version === version && !current.fault && !current.manifestMissing) {
      failures.value.delete(plugin.id)
    } else if (!failures.value.has(plugin.id)) {
      failures.value.set(plugin.id, `${plugin.name || plugin.id} · 未能确认目标版本 ${version}，请查看插件详情`)
    }
  }
  progress.value = `已更新至目标版本 · ${batch.length - failures.value.size}/${batch.length} 个插件`
}
onMounted(refresh)
onUnmounted(() => { disposed = true })
</script>
<template>
  <page-heading title="音乐空间运行概览" description="插件、音源实例与当前正在播放，所有状态来自宿主实时接口。" eyebrow="管理员控制台"><router-link to="/account#admin-api" class="text-button">管理员 API 接入</router-link><n-button :loading="statsBusy || checking" :disabled="updating" @click="refresh">刷新状态</n-button></page-heading>
  <error-notice :error="pluginsError" />
  <error-notice :error="statsError" />
  <n-card v-if="needsSetup" :bordered="false" class="onboarding-banner section-card"><button class="text-button" @click="checklistOpen = !checklistOpen"><strong>初始化检查清单</strong> · 平台已启用 {{ plugins.filter(plugin => plugin.kind === 'platform' && plugin.enabled).length }} 个，音源实例 {{ readySources }} 个</button><div v-if="checklistOpen" class="inline-row section-toolbar"><span class="muted">就绪前可先安装并启用平台与音源。</span><n-button size="small" @click="router.push('/onboarding')">继续引导</n-button><n-button size="small" @click="router.push('/admin/sources')">管理音源</n-button></div></n-card><n-grid :cols="4" :x-gap="18" :y-gap="18" responsive="screen" item-responsive><n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card"><n-statistic label="已安装插件" :value="plugins.length" /><small class="muted">{{ readyPlugins }} 个就绪 · {{ faultPlugins }} 个故障</small></n-card></n-grid-item><n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card"><n-statistic label="就绪音源实例" :value="readySources" /><small class="muted">总计 {{ instances.length }} 个 · {{ faultSources }} 个异常</small></n-card></n-grid-item><n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card"><n-statistic label="正在播放" :value="now.total || 0" /><small class="muted">最近十分钟上报的全站条目</small></n-card></n-grid-item><n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card"><n-statistic label="启用服务插件" :value="plugins.filter(plugin => plugin.kind === 'service' && plugin.enabled).length" /><small class="muted">在客户端管理中查看完整接入地址</small></n-card></n-grid-item></n-grid><div class="quick-grid section-toolbar"><button v-for="entry in [{ title: '音源管理', text: '安装音源与元数据插件，进入详情配置', path: '/admin/sources', icon: 'source' }, { title: '客户端管理', text: '安装服务插件，配置挂载与接入', path: '/admin/clients', icon: 'client' }, { title: '用户与权限', text: '创建账户与重置口令', path: '/admin/users', icon: 'user' }, { title: '运行时设置', text: '搜索、交付和出站策略', path: '/admin/settings', icon: 'settings' }]" :key="entry.path" class="quick-card text-button" @click="router.push(entry.path)"><glyph :name="entry.icon" :size="26" /><strong>{{ entry.title }}</strong><small class="muted">{{ entry.text }}</small></button></div>
  <n-card :bordered="false" class="section-card overview-plugins">
    <div class="update-toolbar">
      <h2>插件状态</h2>
      <div class="update-actions">
        <n-button size="small" :loading="checking" :disabled="checkDisabled" @click="checkUpdates">检查更新</n-button>
        <n-button size="small" type="primary" :loading="updating" :disabled="checking || !updates.size || !!retrySeconds" @click="runUpdates(updateAll)">
          一键更新<span v-if="updates.size && !updating">（{{ updates.size }}）</span>
        </n-button>
      </div>
    </div>
    <error-notice :error="indexError" />
    <error-notice :error="updateError" />
    <div class="update-summary" role="status" aria-live="polite">
      <span v-if="progress">{{ progress }}</span>
      <span v-else-if="checking">正在检查插件更新…</span>
      <span v-else-if="indexError">插件索引暂不可用，可稍后重新检查。</span>
      <span v-else-if="index && !pluginsError && !staleIndex && !updates.size && plugins.length">当前索引暂无可用更新</span>
      <span v-if="!checking && !updating && !pluginsError && staleIndex">已安装版本发生变化，请重新检查更新。</span>
      <span v-if="!checking && !updating && updates.size">将按顺序更新 {{ updates.size }} 个插件，更新期间对应服务可能短暂中断。</span>
      <small v-for="[id, failure] in failures" :key="id" class="danger-text">{{ failure }}</small>
    </div>
    <div class="table-scroll">
      <n-table :bordered="false">
        <thead><tr><th>插件</th><th>类型</th><th>版本</th><th>状态</th></tr></thead>
        <tbody>
          <tr v-for="plugin in plugins" :key="plugin.id" class="clickable-row" tabindex="0" role="link"
            :aria-label="'进入 ' + (plugin.name || plugin.id) + ' 设置'" @click="router.push(pluginDetailPath(plugin))"
            @keydown.enter="router.push(pluginDetailPath(plugin))" @keydown.space.prevent="router.push(pluginDetailPath(plugin))">
            <td>{{ plugin.name || plugin.id }}</td>
            <td>{{ pluginTypeLabel(plugin) }}</td>
            <td class="tabular">{{ plugin.version }} <strong v-if="updates.has(plugin.id)" class="update-version">→ {{ updates.get(plugin.id) }}</strong></td>
            <td><n-tag size="small" :type="statusType(plugin.state)">{{ label(plugin.state) }}</n-tag></td>
          </tr>
          <tr v-if="!plugins.length && !pluginsBusy && !pluginsError"><td colspan="4" class="muted">尚未安装插件。可从首次引导、音源或客户端管理开始。</td></tr>
        </tbody>
      </n-table>
    </div>
  </n-card>
  <n-card title="SQLite 运行指标" :bordered="false" class="section-card sqlite-metrics"><template #header-extra><div class="inline-row"><span v-if="totalDbBytes !== null" class="muted tabular">总占用 {{ size(totalDbBytes) }}</span><n-button size="small" :loading="statsBusy" :disabled="updating" @click="runStats(loadStats)">刷新</n-button></div></template><div class="sqlite-grid"><section v-for="pool in [{ name: '主库（main）', value: db?.main }, { name: '缓存库（cache）', value: db?.cache }]" :key="pool.name"><h3>{{ pool.name }}</h3><p>磁盘大小 {{ typeof pool.value?.sizeBytes === 'number' ? size(pool.value.sizeBytes) : '—' }}</p><p>读 {{ pool.value?.readOps || 0 }} · 写 {{ pool.value?.writeOps || 0 }}</p><p>平均等待 {{ pool.value ? ((pool.value.readWaitMsTotal + pool.value.writeWaitMsTotal) / Math.max(1, pool.value.readOps + pool.value.writeOps)).toFixed(2) : '0.00' }} ms · 最大等待 {{ pool.value?.maxWaitMs || 0 }} ms</p><p>最大执行 {{ pool.value?.maxExecMs || 0 }} ms · 慢查询 {{ pool.value?.slowQueries || 0 }}</p></section></div></n-card><n-card title="故障排查快捷入口" :bordered="false" class="section-card"><div v-for="plugin in plugins.filter(item => item.fault || item.manifestMissing)" :key="plugin.id" class="inline-row"><strong>{{ plugin.name || plugin.id }}</strong><n-button text @click="router.push(pluginDetailPath(plugin))">查看插件详情</n-button><n-button text @click="router.push('/stats#logs')">最近播放诊断</n-button></div><div v-for="instance in instances.filter(item => item.state === 'load_failed' || item.state === 'waiting_plugin')" :key="instance.id" class="inline-row"><strong>{{ instance.name }}</strong><n-button text @click="router.push(`/admin/sources/${encodeURIComponent(instance.pluginId)}`)">查看音源详情</n-button><n-button text @click="router.push('/stats#logs')">最近播放诊断</n-button></div><p v-if="!faultPlugins && !faultSources" class="muted">当前没有检测到插件或音源故障。</p></n-card>
  <n-card title="正在播放概览" :bordered="false" class="section-card"><n-table :bordered="false"><thead><tr><th>用户</th><th>歌曲</th><th>客户端</th><th>更新时间</th></tr></thead><tbody><tr v-for="item in now.items" :key="`${item.userName}-${item.client}`"><td>{{ item.userName }}</td><td>{{ tracks.get(item.trackId)?.name || item.trackId }}</td><td>{{ item.client }}</td><td>{{ dateTime(item.updatedAt) }}</td></tr><tr v-if="!now.items.length"><td colspan="4" class="muted">当前没有正在播放条目。</td></tr></tbody></n-table></n-card>
</template>

<style scoped>
.update-toolbar, .update-actions { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
.update-toolbar { justify-content: space-between; margin-bottom: 12px; }
.update-toolbar h2 { font-size: 18px; margin: 0; }
.update-summary { color: var(--muted); font-size: 13px; line-height: 1.7; overflow-wrap: anywhere; }
.update-summary:not(:empty) { margin-bottom: 14px; }
.update-summary span { display: block; }
.update-version { color: var(--accent); white-space: nowrap; }
.overview-plugins td { overflow-wrap: anywhere; }
@media (max-width: 600px) {
  .overview-plugins td, .overview-plugins th { padding: 10px 6px; font-size: 12px; }
  .overview-plugins td:nth-child(2) { white-space: nowrap; }
  .update-version { display: block; white-space: normal; }
  .overview-plugins td:nth-child(3) { min-width: 60px; }
}
</style>
