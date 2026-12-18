<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { NAlert, NButton, NCheckbox, NForm, NFormItem, NInput, NModal, NSpace, NTabPane, NTabs } from 'naive-ui'
import { api, asApiError } from '../api'
import type { Plugin, Preview } from '../types'
import { notify, useTask } from '../state/tasks'
import { dateTime, label, size } from '../utils/format'
import { safeExternalUrl } from '../utils/urls'
import ErrorNotice from './ErrorNotice.vue'

const props = withDefaults(defineProps<{ show: boolean; defaultUpgrade?: boolean; target?: Pick<Plugin, 'id' | 'kind' | 'name'> | null }>(), { defaultUpgrade: false, target: null })
const emit = defineEmits<{ 'update:show': [show: boolean]; installed: [plugin: Plugin]; changed: [] }>()
// 安装与预检属于此弹窗，绝不把错误写入目录页或详情页的任务。
const { run, busy, error } = useTask()
const mode = ref('url')
const installUrl = ref('')
const useMirror = ref(localStorage.getItem('lxsc.pluginMirror') === '1')
const upload = ref<File | null>(null)
const upgrade = ref(false)
const preview = ref<Preview | null>(null)
const trusted = ref(false)
const submitted = ref(false)
const phase = ref<'preview' | 'confirm' | 'cleanup' | null>(null)
const now = ref(Date.now())
let disposed = false
const remaining = computed(() => Math.max(0, Math.ceil(((preview.value?.expiresAt ?? 0) - now.value) / 1000)))
const wrongTarget = computed(() => Boolean(props.target && preview.value && (props.target.id !== preview.value.plugin.id || props.target.kind !== preview.value.plugin.kind)))
const progress = computed(() => phase.value === 'confirm' ? '正在安装、校验并等待首次启动…' : phase.value === 'cleanup' ? '正在清理暂存包…' : phase.value === 'preview' ? mode.value === 'url' ? '正在下载、安全解包并预检…' : '正在上传、安全解包并预检…' : '')

async function deleteStaging(token: string, keepalive = false): Promise<void> {
  try { await api(`/plugins/install/staging/${encodeURIComponent(token)}`, { method: 'DELETE', keepalive }) }
  catch (cause) { if (asApiError(cause).code !== 'not_found') throw cause }
}
async function cancelPreview(): Promise<void> {
  const current = preview.value
  if (current) await deleteStaging(current.confirmToken)
  preview.value = null; trusted.value = false
}
function resetForm(): void { mode.value = 'url'; installUrl.value = ''; useMirror.value = localStorage.getItem('lxsc.pluginMirror') === '1'; upload.value = null; upgrade.value = props.defaultUpgrade; trusted.value = false; submitted.value = false; phase.value = null }
function chooseFile(event: Event): void { upload.value = (event.target as HTMLInputElement).files?.[0] ?? null }
async function acceptPreview(next: Preview): Promise<void> {
  // 离开页面时仍可能有迟到的预检响应；拿到令牌后补做 keepalive 清理。
  if (disposed || !props.show) { await deleteStaging(next.confirmToken, true).catch(() => undefined); return }
  preview.value = next; trusted.value = false; submitted.value = false; now.value = Date.now()
}
async function preflight(): Promise<void> {
  phase.value = 'preview'
  try {
    await cancelPreview()
    if (mode.value === 'url') {
      const value = installUrl.value.trim()
      if (!safeExternalUrl(value) || new URL(value).hash || value.length > 4096) throw new Error('请填写不含凭据或片段的完整 HTTP(S) 插件包 URL（最多 4096 字符）')
      await acceptPreview(await api<Preview>('/plugins/install/url/preview', { method: 'POST', body: { url: value, upgrade: upgrade.value, mirror: useMirror.value } }))
    } else {
      const file = upload.value
      if (!file || !file.name.toLowerCase().endsWith('.tar.gz') || !file.size || file.size > 128 * 1048576) throw new Error('请选择非空且不超过 128 MiB 的 .tar.gz 插件包')
      await acceptPreview(await api<Preview>(`/plugins/install/upload/preview?upgrade=${upgrade.value}`, { method: 'POST', raw: file, contentType: 'application/gzip' }))
    }
  } finally { phase.value = null }
}
async function confirmInstall(): Promise<void> {
  const current = preview.value
  if (!current || !trusted.value || current.expiresAt <= Date.now()) throw new Error('请阅读预检信息并确认信任此插件，过期后需要重新预检')
  if (wrongTarget.value) throw new Error('此插件与当前升级目标的 ID 或类型不同，请重新选择插件包')
  // 令牌单次消费；即使请求失败或连接中断，也不会自动重放。
  preview.value = null; trusted.value = false; submitted.value = true; phase.value = 'confirm'
  try {
    const response = await api<{ plugin: Plugin }>('/plugins/install/confirm', { method: 'POST', body: { confirmToken: current.confirmToken } })
    if (!disposed) { emit('installed', response.plugin); notify(upgrade.value ? '插件升级 / 重装完成' : '插件安装完成'); emit('update:show', false) }
  } finally { phase.value = null; if (!disposed) emit('changed') }
}
async function close(): Promise<void> {
  if (busy.value) return
  error.value = null
  await run(async () => { phase.value = 'cleanup'; try { await cancelPreview(); emit('update:show', false) } finally { phase.value = null } })
}
async function backToForm(): Promise<void> {
  if (busy.value) return
  error.value = null
  await run(cancelPreview)
}
function cleanupOnExit(): void { if (preview.value) void deleteStaging(preview.value.confirmToken, true).catch(() => undefined) }
watch(() => props.show, show => {
  error.value = null
  if (show) resetForm()
  else { cleanupOnExit(); preview.value = null; resetForm() }
}, { immediate: true })
window.addEventListener('pagehide', cleanupOnExit)
const timer = setInterval(() => { now.value = Date.now() }, 1000)
onUnmounted(() => { disposed = true; clearInterval(timer); window.removeEventListener('pagehide', cleanupOnExit); cleanupOnExit() })
</script>

<template>
  <n-modal :show="show" preset="card" :title="preview ? '预检通过 · 请确认是否安装' : target ? '上传 / URL 升级' : '手动安装插件'" class="form-modal wide-modal" :closable="!busy" :mask-closable="!busy" :close-on-esc="!busy" @update:show="value => { if (!value) void close() }">
    <error-notice :error="error" />
    <p v-if="progress" class="muted" role="status">{{ progress }}</p>
    <template v-if="preview">
      <n-alert type="warning">预检不代表插件可信。请核对身份、来源与替换信息，确认后此原生插件将获得宿主进程权限。</n-alert>
      <dl class="preview-details">
        <dt>ID</dt><dd>{{ preview.plugin.id }}</dd>
        <dt>名称</dt><dd>{{ preview.plugin.name }}</dd>
        <dt>版本</dt><dd>{{ preview.plugin.version }}</dd>
        <dt>类型</dt><dd>{{ label(preview.plugin.kind) }}</dd>
        <dt>协议</dt><dd>{{ preview.plugin.protocol }}</dd>
        <dt>来源</dt><dd>{{ label(preview.plugin.origin) }} · {{ preview.plugin.originUrl || '管理员本地上传' }}</dd>
        <dt>安装模式</dt><dd>{{ preview.plugin.upgrade ? `升级 / 重装，旧版本 ${preview.plugin.previousVersion || '—'}` : '全新安装' }}</dd>
        <dt>解包体积</dt><dd>{{ size(preview.plugin.unpackedBytes) }}</dd>
        <dt>确认有效期</dt><dd>{{ dateTime(preview.expiresAt) }}（剩余 {{ remaining }} 秒）</dd>
      </dl>
      <p class="description muted">{{ preview.plugin.description }}</p>
      <n-alert v-if="wrongTarget" type="error" class="section-toolbar">此包的 ID 或类型与「{{ target?.name || target?.id }}」不同，不能用于当前插件升级，请返回修改后重新预检。</n-alert>
      <n-alert v-else-if="!remaining" type="warning" class="section-toolbar">预检已过期，请重新预检后再确认安装。</n-alert>
      <n-checkbox v-model:checked="trusted" :disabled="busy || wrongTarget || !remaining">我已核对并信任此原生插件，明确确认安装</n-checkbox>
      <n-space justify="end" class="section-toolbar">
        <n-button :disabled="busy" @click="backToForm">{{ remaining ? '返回修改' : '重新预检' }}</n-button>
        <n-button :disabled="busy" @click="close">取消并清理</n-button>
        <n-button type="primary" :loading="busy" :disabled="!trusted || wrongTarget || !remaining" @click="run(confirmInstall)">确认安装</n-button>
      </n-space>
    </template>
    <template v-else>
      <n-alert type="warning">第三方原生插件具有宿主进程权限。URL / 本地安装不校验索引摘要，必须先安全解包预检，再由管理员明确确认；未确认的包不会注册或启动。</n-alert>
      <p v-if="target" class="muted section-toolbar">升级目标：{{ target.name || target.id }}（{{ target.id }}）。请选择同 ID、同类型的插件包。</p>
      <n-alert v-if="submitted" type="info" class="section-toolbar">确认令牌已提交，不会自动重放。若连接中断，请刷新插件状态确认结果；再次安装必须重新预检。</n-alert>
      <n-form label-placement="top" @submit.prevent="run(preflight)">
        <n-tabs v-model:value="mode" type="line" class="section-toolbar">
          <n-tab-pane name="url" tab="URL 安装" :disabled="busy">
            <n-form-item label="完整插件包 URL"><n-input v-model:value="installUrl" :disabled="busy" :maxlength="4096" placeholder="https://…/plugin.tar.gz" /></n-form-item>
            <n-checkbox v-model:checked="useMirror" :disabled="busy">使用 GitHub 镜像加速（gh-proxy.org，仅对 GitHub 地址生效）</n-checkbox>
          </n-tab-pane>
          <n-tab-pane name="upload" tab="本地 .tar.gz 上传" :disabled="busy">
            <label class="file-picker"><input type="file" accept=".tar.gz" :disabled="busy" @change="chooseFile" /><span>{{ upload ? `${upload.name} · ${size(upload.size)}` : '选择 .tar.gz 插件包（最多 128 MiB）' }}</span></label>
            <p class="muted security-note">上传使用原始 application/gzip 请求体，不经过 multipart 表单。</p>
          </n-tab-pane>
        </n-tabs>
        <n-checkbox v-model:checked="upgrade" :disabled="busy || !!target">允许升级 / 重装同 ID 的已安装插件</n-checkbox>
        <n-space justify="end" class="section-toolbar">
          <n-button :disabled="busy" @click="close">取消</n-button>
          <n-button type="primary" attr-type="submit" :loading="busy" :disabled="mode === 'upload' && !upload">{{ mode === 'url' ? '下载并预检' : '上传并预检' }}</n-button>
        </n-space>
      </n-form>
    </template>
  </n-modal>
</template>
