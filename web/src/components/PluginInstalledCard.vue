<script setup lang="ts">
import { computed, ref } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { NButton, NCheckbox, NModal, NSpace, NSwitch, NTag } from 'naive-ui'
import { api } from '../api'
import type { IndexPlugin, Plugin } from '../types'
import { useTask } from '../state/tasks'
import { label, statusType } from '../utils/format'
import { compatibleVersions, pluginDetailPath, pluginStatus, pluginTypeLabel } from '../utils/plugins'
import ErrorNotice from './ErrorNotice.vue'
import Glyph from './Glyph.vue'
import PluginManualInstallModal from './PluginManualInstallModal.vue'

const props = defineProps<{ plugin: Plugin; summary: string; indexPlugin?: IndexPlugin; indexUrl?: string; mirror?: boolean }>()
const emit = defineEmits<{ updated: [plugin: Plugin]; removed: [id: string]; changed: [reloadInstalled: boolean] }>()
const router = useRouter()
// 每张卡片拥有自己的任务，操作一个插件不会锁住其他插件。
const { run, busy, error } = useTask()
// 卸载确认的错误只留在弹窗内，不覆盖卡片上的启停 / 升级错误。
const { run: runUninstall, busy: uninstallBusy, error: uninstallError } = useTask()
const action = ref<'enable' | 'disable' | 'restart' | 'upgrade' | null>(null)
const uninstallShow = ref(false); const clearStorage = ref(false); const manualShow = ref(false)
const operating = computed(() => busy.value || uninstallBusy.value)
const faulted = computed(() => props.plugin.fault || props.plugin.state === 'fault')
const indexVersion = computed(() => {
  const versions = compatibleVersions(props.indexPlugin)
  return versions.find(version => version.version === props.indexPlugin?.latestCompatibleVersion) ?? versions[0]
})
const updateVersion = computed(() => {
  const version = indexVersion.value
  return version && props.indexPlugin?.updateAvailable && version.version === props.indexPlugin.latestCompatibleVersion && version.version !== props.plugin.version ? version.version : null
})

async function readPlugin(): Promise<void> {
  const response = await api<{ plugin: Plugin }>(`/plugins/installed/${encodeURIComponent(props.plugin.id)}`)
  emit('updated', response.plugin)
}
async function operation(next: 'enable' | 'disable' | 'restart'): Promise<void> {
  action.value = next
  try {
    const response = await api<{ plugin: Plugin }>(`/plugins/${encodeURIComponent(props.plugin.id)}/${next}`, { method: 'POST' })
    emit('updated', response.plugin)
  } catch (cause) { await readPlugin().catch(() => undefined); throw cause }
  finally { action.value = null; emit('changed', false) }
}
async function upgrade(): Promise<void> {
  const version = indexVersion.value
  if (!props.indexUrl || !version) throw new Error('当前索引没有此插件的兼容版本，请使用上传升级')
  action.value = 'upgrade'
  try {
    const response = await api<{ plugin: Plugin }>('/plugins/install/index', { method: 'POST', body: { indexUrl: props.indexUrl, id: props.plugin.id, version: version.version, upgrade: true, mirror: Boolean(props.mirror) } })
    emit('updated', response.plugin)
  } finally {
    // 升级失败也核对回滚后的真实状态，不把刷新错误混入操作错误。
    await readPlugin().catch(() => undefined); action.value = null; emit('changed', false)
  }
}
function openUninstall(): void { uninstallError.value = null; clearStorage.value = false; uninstallShow.value = true }
function closeUninstall(force = false): void {
  if (uninstallBusy.value && !force) return
  uninstallShow.value = false; clearStorage.value = false; uninstallError.value = null
}
async function uninstall(): Promise<void> {
  const id = props.plugin.id
  try { await api(`/plugins/installed/${encodeURIComponent(id)}?clearStorage=${clearStorage.value}`, { method: 'DELETE' }) }
  catch (cause) { await readPlugin().catch(() => undefined); throw cause }
  closeUninstall(true); emit('removed', id); emit('changed', false)
}
</script>

<template>
  <article class="plugin-card">
    <div class="plugin-card-header">
      <router-link :to="pluginDetailPath(plugin)" class="plugin-card-title" :aria-label="`进入 ${plugin.name || plugin.id} 设置`">
        <span class="plugin-icon"><glyph :name="plugin.kind === 'service' ? 'client' : plugin.kind === 'platform' ? 'discover' : 'source'" :size="25" /></span>
        <span class="plugin-card-name"><strong>{{ plugin.name || plugin.id }}</strong><small class="muted">{{ plugin.id }} · v{{ plugin.version || '—' }}</small></span>
      </router-link>
      <span class="plugin-card-switch" @click.stop><n-switch :value="plugin.enabled" :loading="busy && (action === 'enable' || action === 'disable')" :disabled="operating || plugin.manifestMissing" :aria-label="`${plugin.enabled ? '停用' : '启用'} ${plugin.name || plugin.id}`" @update:value="value => run(() => operation(value ? 'enable' : 'disable'), value ? '插件已启用' : '插件已停用')" /></span>
    </div>
    <router-link :to="pluginDetailPath(plugin)" class="plugin-card-body" :aria-label="`进入 ${plugin.name || plugin.id} 设置`">
      <span class="plugin-card-tags"><n-tag size="small" :bordered="false">{{ pluginTypeLabel(plugin) }}</n-tag><n-tag size="small" :type="statusType(pluginStatus(plugin))" :bordered="false">{{ plugin.manifestMissing ? '清单损坏' : label(pluginStatus(plugin)) }}</n-tag><n-tag v-if="updateVersion" size="small" type="info" :bordered="false">有更新 v{{ updateVersion }}</n-tag></span>
      <span class="plugin-card-description muted">{{ plugin.description || '此插件未提供简介。' }}</span>
      <small class="plugin-card-summary">{{ summary }}</small>
      <small v-if="plugin.manifestMissing || faulted || plugin.lastError" class="danger-text plugin-card-warning">{{ plugin.manifestMissing ? '清单缺失或损坏，请在下方升级 / 重装插件' : plugin.lastError || '插件故障锁定，请启用后点击下方「解除故障」' }}</small>
    </router-link>
    <error-notice :error="error" />
    <small v-if="busy && action === 'upgrade'" class="muted" role="status">正在下载、校验并启动新版本；仅此插件可能短暂不可用。</small>
    <div class="plugin-card-actions">
      <div class="plugin-card-operations">
        <n-button size="small" quaternary :type="faulted ? 'warning' : 'default'" :loading="busy && action === 'restart'" :disabled="operating || !plugin.enabled || plugin.manifestMissing" @click.stop="run(() => operation('restart'), '重启已请求，故障锁定已清除')">{{ faulted ? '解除故障' : '重启' }}</n-button>
        <n-button v-if="indexVersion && (updateVersion || plugin.manifestMissing)" size="small" quaternary type="primary" :loading="busy && action === 'upgrade'" :disabled="operating" @click.stop="run(upgrade, '插件升级 / 重装完成')">{{ updateVersion ? '升级' : '重装' }}</n-button>
        <n-button size="small" quaternary :disabled="operating" @click.stop="manualShow = true">上传升级</n-button>
        <n-button size="small" quaternary type="error" :disabled="operating" @click.stop="openUninstall">卸载</n-button>
      </div>
      <n-button size="small" text type="primary" class="plugin-card-settings" @click.stop="router.push(pluginDetailPath(plugin))">进入设置 <glyph name="chevronRight" :size="16" /></n-button>
    </div>
  </article>

  <n-modal :show="uninstallShow" preset="card" title="确认卸载插件" class="form-modal" :closable="!uninstallBusy" :mask-closable="!uninstallBusy" :close-on-esc="!uninstallBusy" @update:show="value => { if (!value) closeUninstall() }">
    <error-notice :error="uninstallError" />
    <p>卸载「{{ plugin.name || plugin.id }}」并停止其进程？</p>
    <n-checkbox v-model:checked="clearStorage" :disabled="uninstallBusy">同时清除插件私有存储数据（clearStorage）</n-checkbox>
    <p class="muted section-toolbar">默认保留私有存储，重新安装同 ID 可继续使用；其他领域数据不在本操作清除范围内。</p>
    <template #footer><n-space justify="end"><n-button :disabled="uninstallBusy" @click="closeUninstall()">取消</n-button><n-button type="error" :loading="uninstallBusy" @click="runUninstall(uninstall, '插件已卸载')">确认卸载</n-button></n-space></template>
  </n-modal>
  <plugin-manual-install-modal v-model:show="manualShow" :default-upgrade="true" :target="plugin" @installed="emit('updated', $event)" @changed="emit('changed', true)" />
</template>
