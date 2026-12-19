<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { NAlert, NButton, NCard, NForm, NFormItem, NInput, NInputNumber, NModal, NPagination, NPopconfirm, NSelect, NSpace, NTable, NTag } from 'naive-ui'
import { api } from '../api'
import type { ApiKey, Page, Quality, User } from '../types'
import { auth, clearSession } from '../state/auth'
import { useTask } from '../state/tasks'
import { dateTime, qualityOptions } from '../utils/format'
import { copyText } from '../utils/urls'
import { adminApiPrompt, adminApiUrls } from '../utils/admin-api'
import PageHeading from '../components/PageHeading.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
const router = useRouter()
const origin = window.location.origin
const adminApi = adminApiUrls(origin)
const { run, busy, error, retrySeconds } = useTask()
const quality = ref<Quality>(auth.user?.quality || '320k')
const currentPassword = ref(''); const newPassword = ref(''); const repeatPassword = ref('')
const keys = ref<Page<ApiKey>>({ items: [], total: 0, hasMore: false }); const keyPage = ref(1)
const createShow = ref(false); const keyLabel = ref(''); const days = ref<number | null>(30); const plaintext = ref('')
async function loadKeys(page = keyPage.value): Promise<void> { keys.value = await api<Page<ApiKey>>(`/users/me/api-keys?page=${page}&limit=50`); keyPage.value = page }
async function saveQuality(): Promise<void> { const response = await api<{ user: User }>('/settings/quality', { method: 'PUT', body: { quality: quality.value } }); auth.user = response.user; quality.value = response.user.quality }
async function changePassword(): Promise<void> {
  if (!currentPassword.value || newPassword.value !== repeatPassword.value) throw new Error('请填写当前口令，并确认两次新口令一致')
  if (Array.from(newPassword.value).length < 8 || Array.from(newPassword.value).length > 128 || !newPassword.value.trim()) throw new Error('新口令须为 8–128 个 Unicode 字符，不能全为空白')
  await api('/auth/password', { method: 'PUT', body: { currentPassword: currentPassword.value, newPassword: newPassword.value } })
  currentPassword.value = ''; newPassword.value = ''; repeatPassword.value = ''; clearSession(); await router.replace({ path: '/login', query: { redirect: '/account' } })
}
async function createKey(): Promise<void> {
  const response = await api<{ key: ApiKey; apiKey: string }>('/users/me/api-keys', { method: 'POST', body: { label: keyLabel.value, days: days.value ?? 0 } })
  plaintext.value = response.apiKey; createShow.value = false; keyLabel.value = ''; await loadKeys(1)
}
async function revokeKey(key: ApiKey): Promise<void> { await api(`/users/me/api-keys/${key.id}`, { method: 'DELETE' }); await loadKeys() }
onMounted(() => { void run(() => loadKeys()) })
</script>
<template><page-heading title="个人账户" description="管理个人默认音质、修改个人口令与个人 API key，设置只作用于当前账户。" /><error-notice :error="error" /><section id="quality"><n-card title="个人默认音质" :bordered="false" class="section-card"><p class="muted">用于网页未指定音质时的取流，不修改全站默认音质。</p><div class="inline-row narrow-form"><n-select v-model:value="quality" :options="qualityOptions" /><n-button type="primary" :loading="busy" @click="run(saveQuality, '默认音质已保存')">保存</n-button></div></n-card></section><section id="password"><n-card title="修改个人口令" :bordered="false" class="section-card"><p class="muted">修改后所有网页会话立即失效，需要重新登录；已有 API key 不会自动撤销。</p><n-form label-placement="top" class="narrow-form" @submit.prevent="run(changePassword)"><n-form-item label="当前口令"><n-input v-model:value="currentPassword" type="password" :input-props="{ autocomplete: 'current-password' }" show-password-on="click" /></n-form-item><n-form-item label="新口令（8–128 个字符）"><n-input v-model:value="newPassword" type="password" :input-props="{ autocomplete: 'new-password' }" show-password-on="click" /></n-form-item><n-form-item label="确认新口令"><n-input v-model:value="repeatPassword" type="password" :input-props="{ autocomplete: 'new-password' }" show-password-on="click" /></n-form-item><n-button attr-type="submit" type="primary" :loading="busy" :disabled="retrySeconds > 0">{{ retrySeconds ? `${retrySeconds} 秒后可重试` : '修改并重新登录' }}</n-button></n-form></n-card></section><section id="keys"><n-card title="个人 API key" :bordered="false" class="section-card"><template #header-extra><n-button type="primary" size="small" @click="createShow = true">创建密钥</n-button></template><p class="muted">仅管理当前账户的密钥。创建成功时只展示一次明文，列表无法再次取回。</p><div class="table-scroll"><n-table :bordered="false"><thead><tr><th>标签</th><th>创建</th><th>有效期</th><th>最近使用</th><th>操作</th></tr></thead><tbody><tr v-for="key in keys.items" :key="key.id"><td>{{ key.label }}</td><td>{{ dateTime(key.createdAt) }}</td><td><n-tag v-if="key.expiresAt && key.expiresAt <= Date.now()" size="small" type="warning">已过期</n-tag>{{ key.expiresAt ? dateTime(key.expiresAt) : '长期有效' }}</td><td>{{ key.lastUsedAt ? dateTime(key.lastUsedAt) : '尚未使用' }}</td><td><n-popconfirm @positive-click="run(() => revokeKey(key), '密钥已撤销')"><template #trigger><n-button size="small" type="error" quaternary>撤销</n-button></template>撤销「{{ key.label }}」？使用它的客户端将立即无法认证。</n-popconfirm></td></tr><tr v-if="!keys.items.length"><td colspan="5" class="muted">暂无个人 API key。</td></tr></tbody></n-table></div><n-pagination v-if="(keys.total || 0) > 50" :page="keyPage" :page-size="50" :item-count="keys.total || 0" class="section-toolbar" @update:page="page => run(() => loadKeys(page))" /></n-card></section>
<section v-if="auth.user?.isAdmin" id="admin-api">
  <n-card title="管理员 API（AI 排查与运维）" :bordered="false" size="small" class="section-card">
    <p class="muted">供可信 AI 和自动化工具排查系统问题与执行运维操作。使用管理员本人创建的个人 API key，以 <code>Authorization: Bearer &lt;API_KEY&gt;</code> 认证；普通用户及其 API key 无权访问。请在可信 HTTPS 连接中使用，勿分享密钥。</p>
    <div class="service-address"><code>GET {{ adminApi.base }} · 能力发现</code><n-button size="small" :disabled="busy" @click="run(() => copyText(adminApi.base), '管理员接口地址已复制')">复制接口地址</n-button></div>
    <div class="service-address"><code>GET {{ adminApi.diagnostics }} · 诊断快照</code><n-button size="small" :disabled="busy" @click="run(() => copyText(adminApi.diagnostics), '诊断接口地址已复制')">复制诊断地址</n-button></div>
    <n-space align="center"><n-button size="small" :disabled="busy" @click="run(() => copyText(adminApiPrompt(origin)), 'AI 接入提示词已复制')">复制 AI 接入提示词</n-button><small class="muted">仅复制接口说明与密钥占位符，不包含真实密钥。</small></n-space>
  </n-card>
</section>
<n-modal v-model:show="createShow" preset="card" title="创建个人 API key" class="form-modal"><error-notice :error="error" /><n-form label-placement="top" @submit.prevent="run(createKey)"><n-form-item label="标签"><n-input v-model:value="keyLabel" :maxlength="100" placeholder="例如：手机播放器" /></n-form-item><n-form-item label="有效天数（0 为长期，最多 3650）"><n-input-number v-model:value="days" :min="0" :max="3650" :precision="0" /></n-form-item><n-space justify="end"><n-button @click="createShow = false">取消</n-button><n-button type="primary" attr-type="submit" :loading="busy">创建</n-button></n-space></n-form></n-modal><n-modal :show="!!plaintext" preset="card" title="立即保存你的 API key" class="form-modal" :mask-closable="false" @update:show="value => { if (!value) plaintext = '' }"><n-alert type="warning">明文只在本次响应展示，关闭后无法再次获取。请勿分享给不可信的客户端或记录到公开日志。</n-alert><n-input :value="plaintext" readonly type="password" show-password-on="click" class="section-toolbar" /><template #footer><n-space justify="end"><n-button @click="run(() => copyText(plaintext), 'API key 已复制')">复制密钥</n-button><n-button type="primary" @click="plaintext = ''">我已保存，关闭</n-button></n-space></template></n-modal></template>
