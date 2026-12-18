<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { isNavigationFailure, onBeforeRouteLeave, useRouter } from 'vue-router'
import { NAlert, NButton, NCard, NForm, NFormItem, NGrid, NGridItem, NInput, NInputNumber, NModal, NPopconfirm, NSpace, NSpin, NSwitch, NTable, NTag } from 'naive-ui'
import { asApiError } from '../api'
import { backupsApi } from '../backups'
import type { BackupEntry, BackupRestoreSource, BackupSettings, BackupsView, RestorePlan } from '../types'
import { beginBackupRestore, clearSession } from '../state/auth'
import { notify, useTask } from '../state/tasks'
import { backupDateTime, backupFileError, backupKindLabel, backupPassphraseError, backupSettingsError, backupSettingsPatch, pollBackupHealth, restorePlanExpired, validRestoreConfirmation } from '../utils/backups'
import { label, size } from '../utils/format'
import PageHeading from '../components/PageHeading.vue'
import ErrorNotice from '../components/ErrorNotice.vue'

const router = useRouter(); const { run, busy, error } = useTask()
const view = ref<BackupsView | null>(null)
const settings = ref<BackupSettings | null>(null); const settingsBaseline = ref<BackupSettings | null>(null); const settingsError = ref('')
const restoring = ref(false); const timeout = ref(false)
const selectedExport = ref<BackupEntry | null>(null); const exportModalOpen = ref(false); const exportPassphrase = ref(''); const exportRepeat = ref(''); const exportError = ref('')
const restoreSource = ref<BackupRestoreSource | null>(null); const showPassphrase = ref(false); const restorePassphrase = ref(''); const restorePassphraseError = ref('')
const plan = ref<RestorePlan | null>(null); const submitted = ref(false); const restoreConfirm = ref(''); const now = ref(Date.now())
const phase = ref<'upload' | 'prepare' | 'confirm' | null>(null)
const upload = ref<File | null>(null); const uploadError = ref('')
const healthController = new AbortController()
let disposed = false
let pollTimer: ReturnType<typeof setTimeout> | undefined

const webdavPassword = ref(''); const s3Secret = ref(''); const backupPassphrase = ref(''); const clearWebdavPassword = ref(false); const clearS3Secret = ref(false); const clearDefaultPassphrase = ref(false)
const targetFilter = ref<'all' | 'webdav' | 's3'>('all')
const filteredItems = computed(() => (view.value?.items ?? []).filter(entry => targetFilter.value === 'all' || entry.target === targetFilter.value))
const canCreate = computed(() => Boolean(view.value?.targets.some(target => target.enabled)))
const settingsDirty = computed(() => Boolean((settings.value && settingsBaseline.value && Object.keys(backupSettingsPatch(settings.value, settingsBaseline.value)).length) || webdavPassword.value || s3Secret.value || backupPassphrase.value || clearWebdavPassword.value || clearS3Secret.value || clearDefaultPassphrase.value))
const actionBusy = computed(() => busy.value || !view.value || view.value.running || restoring.value)
const planExpired = computed(() => plan.value ? restorePlanExpired(plan.value.expiresAt, now.value) : false)
const remaining = computed(() => Math.max(0, Math.ceil(((plan.value?.expiresAt ?? 0) - now.value) / 1000)))
const canConfirmRestore = computed(() => Boolean(plan.value && !planExpired.value && !submitted.value && validRestoreConfirmation(restoreConfirm.value)))
const progress = computed(() => phase.value === 'upload' ? '正在上传备份文件…' : phase.value === 'prepare' ? '正在校验备份并生成恢复预检…' : phase.value === 'confirm' ? '正在创建恢复前快照并提交恢复…' : '')

function applyView(response: BackupsView): void {
  view.value = response; settingsBaseline.value = { ...response.settings }; settings.value = { ...response.settings }
}
async function pollRunning(): Promise<void> {
  if (disposed || !view.value?.running) return
  if (busy.value || plan.value || showPassphrase.value || exportModalOpen.value || restoring.value) { pollTimer = setTimeout(() => { void pollRunning() }, 5000); return }
  await run(load)
  if (!disposed && view.value?.running) pollTimer = setTimeout(() => { void pollRunning() }, 5000)
}
function schedulePoll(): void { clearTimeout(pollTimer); if (view.value?.running) pollTimer = setTimeout(() => { void pollRunning() }, 5000) }
async function load(): Promise<void> { applyView(await backupsApi.list()); schedulePoll() }
async function createBackup(): Promise<void> { const results = await backupsApi.create(); await load(); const failures = results.results.filter(result => !result.ok); notify(failures.length ? `备份已推送，失败：${failures.map(result => `${result.target} ${result.error ?? ''}`).join('；')}` : '手动备份已推送到所有已启用远端') }
async function testRemote(target: 'webdav' | 's3'): Promise<void> {
  if (!settings.value) return
  const result = await backupsApi.test(target === 'webdav' ? { target, webdav: { enabled: settings.value.webdav.enabled, url: settings.value.webdav.url, username: settings.value.webdav.username, path: settings.value.webdav.path, ...(webdavPassword.value ? { password: webdavPassword.value } : {}) } } : { target, s3: { enabled: settings.value.s3.enabled, endpoint: settings.value.s3.endpoint, region: settings.value.s3.region, bucket: settings.value.s3.bucket, accessKeyId: settings.value.s3.accessKeyId, prefix: settings.value.s3.prefix, forcePathStyle: settings.value.s3.forcePathStyle, ...(s3Secret.value ? { secretAccessKey: s3Secret.value } : {}) } })
  notify(`${target === 'webdav' ? 'WebDAV' : 'S3'}：${result.message}`)
}
async function saveSettings(): Promise<void> {
  if (!settings.value || !settingsBaseline.value) return
  settingsError.value = backupSettingsError({ ...settings.value, s3: { ...settings.value.s3, secretAccessKey: s3Secret.value } } as BackupSettings)
  if (settingsError.value) return
  const patch = backupSettingsPatch(settings.value, settingsBaseline.value)
  if (webdavPassword.value) patch.webdav = { ...patch.webdav, password: webdavPassword.value }
  if (s3Secret.value) patch.s3 = { ...patch.s3, secretAccessKey: s3Secret.value }
  if (clearWebdavPassword.value) patch.webdav = { ...patch.webdav, clearPassword: true }
  if (clearS3Secret.value) patch.s3 = { ...patch.s3, clearSecretAccessKey: true }
  if (backupPassphrase.value) patch.passphrase = backupPassphrase.value
  else if (clearDefaultPassphrase.value) patch.passphrase = ''
  if (!Object.keys(patch).length) return
  applyView(await backupsApi.settings(patch)); webdavPassword.value = ''; s3Secret.value = ''; backupPassphrase.value = ''; clearWebdavPassword.value = false; clearS3Secret.value = false; clearDefaultPassphrase.value = false; notify('远端与自动备份设置已保存')
}
function openExport(entry: BackupEntry | null): void { error.value = null; selectedExport.value = entry; exportModalOpen.value = true; exportPassphrase.value = ''; exportRepeat.value = ''; exportError.value = '' }
function closeExport(): void { if (!busy.value) { exportModalOpen.value = false; selectedExport.value = null; exportPassphrase.value = ''; exportRepeat.value = '' } }
async function exportBackup(): Promise<void> {
  exportError.value = backupPassphraseError(exportPassphrase.value, exportRepeat.value)
  if (exportError.value || !exportModalOpen.value) return
  const result = selectedExport.value
    ? await backupsApi.export(selectedExport.value.target, selectedExport.value.name, exportPassphrase.value)
    : await backupsApi.exportLive(exportPassphrase.value)
  const link = document.createElement('a')
  link.href = result.url; link.download = result.filename; link.rel = 'noopener'
  document.body.append(link); link.click(); link.remove()
  exportModalOpen.value = false; selectedExport.value = null; exportPassphrase.value = ''; exportRepeat.value = ''
  notify(result.encrypted ? '加密备份下载已开始' : '备份下载已开始')
}
async function deleteBackup(entry: BackupEntry): Promise<void> { await backupsApi.remove(entry.target, entry.name); await load(); notify('备份已删除') }
function chooseFile(event: Event): void { const file = (event.target as HTMLInputElement).files?.[0] ?? null; upload.value = file; uploadError.value = file ? backupFileError(file) : '' }
async function deletePlan(token: string, keepalive = false): Promise<void> {
  try { await backupsApi.cancel(token, keepalive) }
  catch (cause) { if (asApiError(cause).code !== 'not_found') throw cause }
}
async function prepareSource(passphrase?: string): Promise<void> {
  const source = restoreSource.value
  if (!source) return
  phase.value = 'prepare'; restorePassphraseError.value = ''
  try {
    const next = await backupsApi.prepare({ ...source, ...(passphrase !== undefined ? { passphrase } : {}) })
    // 离开页面后的迟到响应仍需释放预检令牌，避免遗留解包数据。
    if (disposed) { await deletePlan(next.token, true).catch(() => undefined); return }
    plan.value = next; restoreConfirm.value = ''; now.value = Date.now(); submitted.value = false
    showPassphrase.value = false; restorePassphrase.value = ''
  } catch (cause) {
    const problem = asApiError(cause)
    if (problem.code === 'bad_passphrase') { showPassphrase.value = true; restorePassphraseError.value = problem.message; return }
    throw cause
  } finally { phase.value = null }
}
async function prepareBackup(entry: BackupEntry): Promise<void> { restoreSource.value = { target: entry.target, backup: entry.name }; restorePassphrase.value = ''; submitted.value = false; await prepareSource() }
async function prepareUpload(): Promise<void> {
  uploadError.value = upload.value ? backupFileError(upload.value) : '请选择 .lxscbak 备份文件'
  if (uploadError.value || !upload.value) return
  phase.value = 'upload'
  try {
    const result = await backupsApi.upload(upload.value)
    if (disposed) return
    restoreSource.value = { uploadId: result.uploadId }; restorePassphrase.value = ''; restorePassphraseError.value = ''; submitted.value = false
    if (result.encrypted) { showPassphrase.value = true; return }
    await prepareSource()
  } finally { phase.value = null }
}
async function retryRestoreWithPassphrase(): Promise<void> {
  if (!restorePassphrase.value) { restorePassphraseError.value = '请输入备份口令'; return }
  await prepareSource(restorePassphrase.value)
}
function closePassphrase(): void { if (!busy.value) { showPassphrase.value = false; restorePassphrase.value = ''; restorePassphraseError.value = ''; restoreSource.value = null } }
async function cancelPlan(): Promise<void> {
  if (plan.value) await deletePlan(plan.value.token)
  plan.value = null; restoreConfirm.value = ''; submitted.value = false; restoreSource.value = null; error.value = null
}
async function prepareAgain(): Promise<void> { const source = restoreSource.value; if (!source) return; await cancelPlan(); restoreSource.value = source; await prepareSource() }
async function confirmRestore(): Promise<void> {
  const current = plan.value
  if (!current || submitted.value) return
  if (restorePlanExpired(current.expiresAt)) throw new Error('预检已过期，请重新预检后再恢复')
  if (!validRestoreConfirmation(restoreConfirm.value)) throw new Error('请输入“恢复”两个字以确认')
  // 一次性令牌提交后不重放；连接中断也必须重新预检。
  submitted.value = true; phase.value = 'confirm'
  try {
    await backupsApi.confirm(current.token)
    plan.value = null; restoring.value = true; timeout.value = false; beginBackupRestore()
    const result = await pollBackupHealth({ signal: healthController.signal })
    if (disposed) return
    if (result === 'ready') {
      clearSession(); restoring.value = false; timeout.value = false; phase.value = null
      try {
        const failure = await router.replace({ path: '/login', query: { restored: '1' } })
        if (isNavigationFailure(failure)) window.location.assign('/web/login?restored=1')
      } catch { window.location.assign('/web/login?restored=1') }
    } else if (result === 'timeout') timeout.value = true
  } finally { phase.value = null }
}
function refreshAfterTimeout(): void { window.location.reload() }
function cleanupOnExit(): void { if (plan.value && !submitted.value) void deletePlan(plan.value.token, true).catch(() => undefined) }
onBeforeRouteLeave(() => !(restoring.value || phase.value === 'confirm'))
window.addEventListener('pagehide', cleanupOnExit)
const timer = setInterval(() => { now.value = Date.now() }, 1000)
onMounted(() => { void run(load) })
onUnmounted(() => { disposed = true; clearInterval(timer); clearTimeout(pollTimer); healthController.abort(); window.removeEventListener('pagehide', cleanupOnExit); cleanupOnExit() })
</script>

<template>
  <page-heading title="备份与恢复" description="备份包含主库与加密密钥，不含插件安装包与缓存；恢复后插件需按提示重装" eyebrow="管理员控制台"><n-space><n-button :loading="busy && exportModalOpen && !selectedExport" :disabled="actionBusy" @click="openExport(null)">直接导出备份</n-button><n-button type="primary" :loading="busy" :disabled="actionBusy || !canCreate" @click="run(createBackup)">立即备份</n-button></n-space></page-heading>
  <error-notice :error="error" />
  <p v-if="progress && !restoring" class="muted" role="status">{{ progress }}</p>
  <n-alert v-if="view?.running && !busy" type="info" class="section-toolbar">宿主正在执行备份或恢复，完成后会自动更新列表。</n-alert>
  <n-button v-if="!view && !busy" @click="run(load)">重新读取</n-button>
  <template v-if="view">
    <n-grid :cols="4" :x-gap="18" :y-gap="18" responsive="screen" item-responsive class="backup-overview-grid">
      <n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card backup-overview-card"><h2 class="card-label">最近一次自动备份</h2><p class="card-value backup-time">{{ view.lastAuto ? backupDateTime(view.lastAuto.at) : '暂无' }}</p><n-tag v-if="view.lastAuto" size="small" :type="view.lastAuto.ok ? 'success' : 'error'">{{ view.lastAuto.ok ? '成功' : '失败' }}</n-tag><small v-if="view.lastAuto?.error" class="danger-text">{{ view.lastAuto.error }}</small></n-card></n-grid-item>
      <n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card backup-overview-card"><h2 class="card-label">下次自动备份</h2><p class="card-value backup-time">{{ backupDateTime(view.nextAutoAt) }}</p><small class="muted">{{ view.settings.auto ? '按北京时间执行' : '自动备份已关闭' }}</small></n-card></n-grid-item>
      <n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card backup-overview-card"><h2 class="card-label">备份占用空间</h2><p class="card-value">{{ size(view.usageBytes) }}</p><small class="muted">共 {{ view.items.length }} 份备份</small></n-card></n-grid-item>
      <n-grid-item span="4 s:2 m:1"><n-card :bordered="false" class="stat-card backup-overview-card"><h2 class="card-label">密钥模式</h2><p class="card-value">{{ view.keyMode === 'external' ? '外部密钥' : '文件密钥' }}</p><small v-if="view.keyMode === 'external'" class="muted">LXSC_SECRET_KEY 不会写入备份，请另行妥善保管。</small><small v-else class="muted">备份中包含加密密钥。</small></n-card></n-grid-item>
    </n-grid>
    <n-alert v-if="!canCreate" type="warning" class="section-toolbar">尚未启用 WebDAV 或 S3 远端存储；你仍可点击右上角“直接导出备份”下载本地 .lxscbak 文件。</n-alert>
    <n-space class="section-toolbar"><n-tag v-for="target in view.targets" :key="target.target" :type="!target.enabled ? 'default' : target.ok ? 'success' : 'error'">{{ target.target === 'webdav' ? 'WebDAV' : 'S3' }} · {{ !target.enabled ? '未启用' : target.ok ? '正常' : (target.error || '异常') }} · {{ target.count }} 份 · {{ size(target.usageBytes) }}</n-tag></n-space>
    <n-alert v-if="view.lastRestore" :type="view.lastRestore.ok ? 'success' : 'error'" :title="view.lastRestore.ok ? '最近一次恢复成功' : '最近一次恢复失败'" class="section-toolbar">{{ backupDateTime(view.lastRestore.at) }} · {{ view.lastRestore.source }}<span v-if="view.lastRestore.error">：{{ view.lastRestore.error }}</span></n-alert>
    <n-card title="自动备份设置" :bordered="false" class="section-card">
      <n-form v-if="settings" label-placement="top" @submit.prevent="run(saveSettings)">
      <div class="backup-settings-grid">
          <n-form-item label="启用 WebDAV"><n-switch v-model:value="settings.webdav.enabled" :disabled="actionBusy" /></n-form-item>
          <n-form-item label="WebDAV URL"><n-input v-model:value="settings.webdav.url" placeholder="https://dav.example.com" /></n-form-item>
          <n-form-item label="用户名"><n-input v-model:value="settings.webdav.username" /></n-form-item>
          <n-form-item label="远端路径"><n-input v-model:value="settings.webdav.path" placeholder="/lxsc/backups" /></n-form-item>
          <n-form-item label="WebDAV 密码"><n-input v-model:value="webdavPassword" type="password" :placeholder="settings.webdav.hasPassword ? '留空保持已保存密码' : '密码'" /><n-button v-if="settings.webdav.hasPassword" size="small" @click="clearWebdavPassword = true">清空已保存密码</n-button><n-button size="small" @click="run(() => testRemote('webdav'))">测试连接</n-button></n-form-item>
          <n-form-item label="启用 S3 兼容存储"><n-switch v-model:value="settings.s3.enabled" :disabled="actionBusy" /></n-form-item>
          <n-form-item label="Endpoint"><n-input v-model:value="settings.s3.endpoint" /></n-form-item>
          <n-form-item label="Region"><n-input v-model:value="settings.s3.region" /></n-form-item>
          <n-form-item label="Bucket"><n-input v-model:value="settings.s3.bucket" /></n-form-item>
          <n-form-item label="Access key ID"><n-input v-model:value="settings.s3.accessKeyId" /></n-form-item>
          <n-form-item label="Secret access key"><n-input v-model:value="s3Secret" type="password" :placeholder="settings.s3.hasSecretAccessKey ? '留空保持已保存密钥' : 'Secret access key'" /><n-button v-if="settings.s3.hasSecretAccessKey" size="small" @click="clearS3Secret = true">清空已保存密钥</n-button><n-button size="small" @click="run(() => testRemote('s3'))">测试连接</n-button></n-form-item>
          <n-form-item label="Prefix"><n-input v-model:value="settings.s3.prefix" /></n-form-item>
          <n-form-item label="强制 Path Style"><n-switch v-model:value="settings.s3.forcePathStyle" /></n-form-item>
      </div>
      <n-form-item label="默认加密口令（留空保持；上传远端时自动加密）"><n-input v-model:value="backupPassphrase" type="password" :placeholder="settings.hasPassphrase ? '已设置，留空保持不变' : '可选'" /><n-button v-if="settings.hasPassphrase" size="small" @click="clearDefaultPassphrase = true">清空默认口令</n-button></n-form-item>
      <div class="backup-settings-grid">
          <n-form-item label="启用自动备份"><n-switch v-model:value="settings.auto" :disabled="actionBusy" /></n-form-item>
          <n-form-item label="每日时间（北京时间）"><n-input v-model:value="settings.time" :disabled="actionBusy" placeholder="04:00" :maxlength="5" /></n-form-item>
          <n-form-item label="自动备份保留份数"><n-input-number :value="settings.keep" :disabled="actionBusy" :min="1" :max="60" :precision="0" @update:value="value => { if (settings) settings.keep = value ?? 0 }" /></n-form-item>
        </div>
        <p v-if="settingsError" class="danger-text" role="alert">{{ settingsError }}</p><small class="muted">只自动清理超过保留份数的自动备份，手动备份不会自动删除；恢复前快照保留最近 3 份。</small>
        <n-space justify="end" class="section-toolbar"><n-button type="primary" attr-type="submit" :loading="busy" :disabled="actionBusy || !settingsDirty">保存设置</n-button></n-space>
      </n-form>
    </n-card>
    <n-card title="备份列表" :bordered="false" class="section-card">
      <template #header-extra><n-space><n-button size="small" :type="targetFilter === 'all' ? 'primary' : 'default'" @click="targetFilter = 'all'">全部</n-button><n-button size="small" :type="targetFilter === 'webdav' ? 'primary' : 'default'" @click="targetFilter = 'webdav'">WebDAV</n-button><n-button size="small" :type="targetFilter === 's3' ? 'primary' : 'default'" @click="targetFilter = 's3'">S3</n-button><n-button size="small" :loading="busy" :disabled="busy || restoring" @click="run(load)">刷新</n-button></n-space></template>
      <div class="table-scroll"><n-table :bordered="false" class="backup-table"><thead><tr><th>时间</th><th>类型</th><th>存储目标</th><th>大小</th><th>数据库版本</th><th>密钥</th><th>操作</th></tr></thead><tbody>
        <tr v-for="entry in filteredItems" :key="entry.name"><td>{{ backupDateTime(entry.createdAt) }}</td><td><n-tag size="small" :bordered="false">{{ backupKindLabel(entry.kind) }}</n-tag></td><td><n-tag size="small" :bordered="false">{{ entry.target === 'webdav' ? 'WebDAV' : 'S3' }}</n-tag></td><td>{{ size(entry.size) }}</td><td>{{ entry.schemaVersion }}</td><td>{{ entry.keyIncluded ? '包含文件密钥' : '外部密钥' }}</td><td><n-space :wrap="false"><n-button text size="small" :disabled="actionBusy" @click="openExport(entry)">下载</n-button><n-button text size="small" :disabled="actionBusy" @click="run(() => prepareBackup(entry))">恢复</n-button><n-popconfirm positive-text="删除" negative-text="取消" @positive-click="run(() => deleteBackup(entry))"><template #trigger><n-button text type="error" size="small" :disabled="actionBusy">删除</n-button></template>确认删除这份备份？删除后无法恢复。<small class="backup-filename">{{ entry.name }}</small></n-popconfirm></n-space></td></tr>
        <tr v-if="!filteredItems.length"><td colspan="7"><div class="empty-state muted">暂无备份。点击“立即备份”创建第一份手动备份，也可以等待下一次自动备份。</div></td></tr>
      </tbody></n-table></div>
    </n-card>
    <n-card title="从文件恢复" :bordered="false" class="section-card">
      <p class="muted">选择本地 .lxscbak 文件上传，最大 1 GiB。确认恢复前不会替换当前数据。</p>
      <div class="backup-file-picker"><input id="backup-file" class="sr-only" type="file" accept=".lxscbak" :disabled="actionBusy" aria-label="选择本地备份文件" @change="chooseFile" /><label class="backup-file-button" for="backup-file">选择备份文件</label><strong v-if="upload" class="backup-filename">{{ upload.name }}</strong><small v-if="upload" class="muted">{{ size(upload.size) }}</small></div>
      <p v-if="uploadError" class="danger-text" role="alert">{{ uploadError }}</p><p v-if="phase === 'upload' || phase === 'prepare'" class="muted" role="status">{{ progress }}</p>
      <n-space class="section-toolbar"><n-button :loading="phase === 'upload' || phase === 'prepare'" type="primary" :disabled="actionBusy || !upload || !!uploadError" @click="run(prepareUpload)">上传并预检</n-button></n-space>
    </n-card>
  </template>

  <n-modal :show="exportModalOpen" preset="card" :title="selectedExport ? '下载远端备份' : '直接导出备份'" class="form-modal" :closable="!busy" :mask-closable="!busy" :close-on-esc="!busy" @update:show="value => { if (!value) closeExport() }">
    <error-notice :error="error" /><p v-if="!selectedExport" class="muted">将立即打包当前主库与加密密钥并下载 .lxscbak 到本地，无需配置远端存储。</p><n-alert type="warning"><strong>未加密的备份包含加密密钥，任何拿到文件的人都能解出全部用户口令和插件凭据。</strong></n-alert>
    <n-form class="section-toolbar" label-placement="top" @submit.prevent="run(exportBackup)">
      <n-form-item label="下载口令（可选，8–256 个字符）"><n-input v-model:value="exportPassphrase" type="password" show-password-on="click" :disabled="busy" :input-props="{ autocomplete: 'new-password' }" placeholder="留空则导出未加密备份" /></n-form-item>
      <n-form-item label="再次输入口令"><n-input v-model:value="exportRepeat" type="password" show-password-on="click" :disabled="busy" :input-props="{ autocomplete: 'new-password' }" placeholder="不加密时两项均留空" /></n-form-item>
      <p v-if="exportError" class="danger-text" role="alert">{{ exportError }}</p><n-space justify="end"><n-button :disabled="busy" @click="closeExport">取消</n-button><n-button type="primary" attr-type="submit" :loading="busy" :disabled="busy">{{ selectedExport ? '确认下载' : '打包并下载' }}</n-button></n-space>
    </n-form>
  </n-modal>

  <n-modal :show="showPassphrase && !plan" preset="card" title="请输入备份口令" class="form-modal" :closable="!busy" :mask-closable="!busy" :close-on-esc="!busy" @update:show="value => { if (!value) closePassphrase() }">
    <error-notice :error="error" /><n-alert type="info">此备份已加密，请输入导出时设置的口令。</n-alert>
    <n-form class="section-toolbar" label-placement="top" @submit.prevent="run(retryRestoreWithPassphrase)">
      <n-form-item label="备份口令"><div class="field-control"><n-input v-model:value="restorePassphrase" type="password" show-password-on="click" :disabled="busy" :status="restorePassphraseError ? 'error' : undefined" :input-props="{ autocomplete: 'off' }" autofocus placeholder="请输入备份口令" /><small v-if="restorePassphraseError" class="danger-text" role="alert">{{ restorePassphraseError }}</small></div></n-form-item>
      <n-space justify="end"><n-button :disabled="busy" @click="closePassphrase">取消</n-button><n-button type="primary" attr-type="submit" :loading="busy" :disabled="busy || !restorePassphrase">重新预检</n-button></n-space>
    </n-form>
  </n-modal>

  <n-modal :show="!!plan" preset="card" title="恢复预检结果" class="form-modal wide-modal restore-modal" :closable="!busy" :mask-closable="!busy" :close-on-esc="!busy" @update:show="value => { if (!value) void run(cancelPlan) }">
    <n-alert type="error" class="restore-consequence"><strong>当前数据会被替换。</strong> 替换前会自动生成一份“恢复前快照”，可以再恢复回来；恢复后所有人需要用备份时的账号口令重新登录；宿主会自动重启，约需数秒。</n-alert>
    <error-notice :error="error" /><p v-if="progress" class="muted" role="status">{{ progress }}</p>
    <template v-if="plan">
      <div class="restore-dialog-scroll">
        <n-alert v-if="planExpired" type="warning">预检已过期，请重新预检。</n-alert>
        <dl class="preview-details"><dt>备份</dt><dd>{{ plan.summary.name }}</dd><dt>时间</dt><dd>{{ backupDateTime(plan.summary.createdAt) }}</dd><dt>类型</dt><dd>{{ backupKindLabel(plan.summary.kind) }}</dd><dt>宿主版本</dt><dd>{{ plan.summary.hostVersion }}</dd><dt>数据库版本</dt><dd>{{ plan.summary.schemaVersion }}（当前 {{ plan.summary.currentSchemaVersion }}）<n-tag v-if="plan.summary.schemaVersion !== plan.summary.currentSchemaVersion" size="small" type="warning">恢复后会自动升级</n-tag></dd><dt>密钥模式</dt><dd>{{ plan.summary.keyMode === 'file' ? '文件密钥' : '外部密钥' }}</dd><dt>用户数</dt><dd>{{ plan.summary.users }}</dd><dt>歌单数</dt><dd>{{ plan.summary.playlists }}</dd><dt>音源实例数</dt><dd>{{ plan.summary.sourceInstances }}</dd><dt>预检有效期</dt><dd>{{ backupDateTime(plan.expiresAt) }}（剩余 {{ remaining }} 秒）</dd></dl>
        <h3>插件清单</h3><ul class="backup-plugin-list"><li v-for="plugin in plan.summary.plugins" :key="`${plugin.id}-${plugin.kind}`"><span>{{ plugin.id }} · {{ plugin.version }}（{{ label(plugin.kind) }}）</span><n-tag :type="plugin.installedHere ? 'default' : 'warning'" size="small">{{ plugin.installedHere ? '本机已安装' : '需重装' }}</n-tag></li><li v-if="!plan.summary.plugins.length" class="muted">备份中没有登记插件。</li></ul>
        <n-alert v-for="(warning, index) in plan.warnings" :key="index" type="warning" class="section-toolbar">{{ warning }}</n-alert>
        <n-alert v-if="submitted" type="warning" class="section-toolbar">恢复令牌已提交，不会自动重试。若请求失败，请先刷新确认宿主状态；再次恢复前需要重新预检。</n-alert>
      </div>
      <div class="restore-dialog-actions"><n-form label-placement="top" @submit.prevent="run(confirmRestore)"><n-form-item label="请输入“恢复”以确认"><n-input v-model:value="restoreConfirm" :disabled="busy || planExpired || submitted" placeholder="恢复" /></n-form-item><n-space justify="end"><n-button :disabled="busy" @click="run(cancelPlan)">取消</n-button><n-button v-if="planExpired || submitted" :disabled="busy" @click="run(prepareAgain)">重新预检</n-button><n-button type="error" attr-type="submit" :loading="busy" :disabled="busy || !canConfirmRestore">确认恢复</n-button></n-space></n-form></div>
    </template>
  </n-modal>

  <n-modal :show="restoring" preset="card" :title="timeout ? '宿主尚未恢复' : '正在恢复并重启宿主…'" class="form-modal" :closable="false" :mask-closable="false" :close-on-esc="false">
    <n-alert v-if="timeout" type="error" role="alert">宿主未在预期时间内恢复，请检查容器日志</n-alert><div v-else class="backup-restart" role="status"><n-spin size="small" /><span>正在恢复并重启宿主…</span></div>
    <p class="muted section-toolbar">{{ timeout ? '确认宿主已恢复后，请刷新页面检查最近一次恢复结果。' : '宿主恢复后将跳转到登录页，请使用备份时的账号重新登录。' }}</p><n-button v-if="timeout" type="primary" @click="refreshAfterTimeout">刷新</n-button>
  </n-modal>
</template>

<style scoped>
.card-label { font-size: 13px; color: var(--muted); font-weight: 500; margin-bottom: 14px; }
.card-value { color: var(--ink); font-size: 17px; line-height: 1.65; overflow-wrap: anywhere; margin-bottom: 12px; }
.backup-overview-grid { align-items: stretch; }
.backup-overview-grid :deep(.n-grid-item) { display: flex; min-width: 0; }
.backup-overview-card { width: 100%; height: 100%; min-height: 158px; }
.backup-time { white-space: nowrap; font-size: clamp(14px, 1.15vw, 17px); }
.backup-settings-grid { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 20px; }
.backup-settings-grid .n-input-number { width: 100%; }
.backup-table { min-width: 850px; }
.backup-table th, .backup-table td { white-space: nowrap; }
.backup-table :deep(.n-tag) { flex-shrink: 0; white-space: nowrap; }
.backup-filename { overflow-wrap: anywhere; }
.backup-file-picker { display: flex; align-items: center; flex-wrap: wrap; gap: 12px; border: 1px dashed var(--border); border-radius: 12px; background: var(--wash); padding: 18px; }
.backup-file-button { display: inline-flex; align-items: center; justify-content: center; min-height: 38px; padding: 0 16px; border-radius: 9px; background: var(--accent); color: #fff; cursor: pointer; font-size: 13px; font-weight: 600; }
.backup-file-picker .sr-only:focus-visible + .backup-file-button { outline: 2px solid var(--ink); outline-offset: 3px; }
.restore-modal :deep(.n-card__content) { display: flex; flex-direction: column; max-height: calc(100dvh - 150px); overflow: hidden; }
.restore-consequence { flex: 0 0 auto; margin-bottom: 16px; }
.restore-dialog-scroll { flex: 1 1 auto; min-height: 0; max-height: calc(100dvh - 390px); overflow-y: auto; overscroll-behavior: contain; padding-right: 4px; }
.restore-dialog-actions { position: sticky; bottom: 0; z-index: 1; flex: 0 0 auto; border-top: 1px solid var(--border); background: var(--panel); padding-top: 12px; }
.backup-plugin-list { list-style: none; padding: 0; }
.backup-plugin-list li { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 12px 0; border-bottom: 1px solid var(--border); }
.backup-plugin-list li span { min-width: 0; overflow-wrap: anywhere; }
.backup-plugin-list .n-tag { flex-shrink: 0; }
.backup-restart { display: flex; align-items: center; gap: 14px; }
@media (max-width: 600px) {
  .backup-settings-grid { grid-template-columns: 1fr; gap: 0; }
  .backup-plugin-list li { flex-wrap: wrap; }
  .restore-dialog-scroll { max-height: calc(100dvh - 420px); }
  .restore-modal :deep(.n-card__content) { max-height: calc(100dvh - 100px); }
}
</style>
