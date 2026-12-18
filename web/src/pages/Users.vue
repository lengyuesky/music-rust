<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { NButton, NCheckbox, NForm, NFormItem, NInput, NModal, NPagination, NPopconfirm, NSelect, NSpace, NTable, NTag } from 'naive-ui'
import { api } from '../api'
import type { Page, Quality, User } from '../types'
import { auth, clearSession } from '../state/auth'
import { useTask } from '../state/tasks'
import { dateTime, qualityOptions } from '../utils/format'
import PageHeading from '../components/PageHeading.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
const router = useRouter(); const { run, busy, error } = useTask()
const users = ref<Page<User>>({ items: [], total: 0, hasMore: false }); const page = ref(1)
const editorShow = ref(false); const editing = ref<User | null>(null); const name = ref(''); const password = ref(''); const isAdmin = ref(false); const quality = ref<Quality | null>(null)
const resetUser = ref<User | null>(null); const resetPassword = ref('')
async function load(next = page.value): Promise<void> { users.value = await api<Page<User>>(`/users?page=${next}&limit=50`); page.value = next }
function edit(user: User | null): void { editing.value = user; name.value = user?.name || ''; password.value = ''; isAdmin.value = user?.isAdmin ?? false; quality.value = user?.quality ?? null; editorShow.value = true }
function validPassword(value: string): boolean { const length = Array.from(value).length; return length >= 8 && length <= 128 && !!value.trim() }
async function save(): Promise<void> {
  if (!name.value.trim()) throw new Error('请填写用户名')
  if (!editing.value && !validPassword(password.value)) throw new Error('用户口令须为 8–128 个 Unicode 字符，不能全为空白')
  const body = editing.value ? { name: name.value, isAdmin: isAdmin.value, quality: quality.value } : { name: name.value, password: password.value, isAdmin: isAdmin.value, quality: quality.value }
  const response = await api<{ user: User }>(editing.value ? `/users/${editing.value.id}` : '/users', { method: editing.value ? 'PUT' : 'POST', body })
  if (response.user.id === auth.user?.id) auth.user = response.user
  password.value = ''; editorShow.value = false; await load()
}
async function remove(user: User): Promise<void> { await api(`/users/${user.id}`, { method: 'DELETE' }); await load() }
async function reset(): Promise<void> {
  if (!resetUser.value || !validPassword(resetPassword.value)) throw new Error('新口令须为 8–128 个 Unicode 字符，不能全为空白')
  const self = resetUser.value.id === auth.user?.id
  await api(`/users/${resetUser.value.id}/password`, { method: 'PUT', body: { password: resetPassword.value } }); resetPassword.value = ''; resetUser.value = null
  if (self) { clearSession(); await router.replace('/login') } else await load()
}
onMounted(() => { void run(() => load()) })
</script>
<template><page-heading title="账户与权限，清晰可控" description="普通用户与管理员角色即时生效；重置口令会撤销目标用户的全部网页会话。" eyebrow="管理员控制台"><n-button type="primary" @click="edit(null)">新建用户</n-button></page-heading><error-notice :error="error" /><n-space justify="space-between" class="section-toolbar"><span class="muted">共 {{ users.total }} 个用户 · 个人 API key 在客户端与账户页管理</span><n-button :loading="busy" @click="run(() => load())">刷新</n-button></n-space><div class="table-scroll"><n-table :bordered="false"><thead><tr><th>ID</th><th>用户名</th><th>角色</th><th>默认音质</th><th>创建时间</th><th>操作</th></tr></thead><tbody><tr v-for="user in users.items" :key="user.id"><td>{{ user.id }}</td><td><strong>{{ user.name }}</strong><n-tag v-if="user.id === auth.user?.id" size="small" :bordered="false">当前账户</n-tag></td><td><n-tag :type="user.isAdmin ? 'info' : 'default'" size="small">{{ user.isAdmin ? '管理员' : '普通用户' }}</n-tag></td><td>{{ user.quality }}</td><td>{{ dateTime(user.createdAt) }}</td><td><n-space :size="6"><n-button size="small" @click="router.push({ path: '/playlists', query: { scope: 'all', ownerId: String(user.id) } })">歌单</n-button><n-button size="small" @click="edit(user)">编辑</n-button><n-button size="small" @click="resetUser = user; resetPassword = ''">重置口令</n-button><n-popconfirm @positive-click="run(() => remove(user), '用户已删除')"><template #trigger><n-button size="small" quaternary type="error" :disabled="user.id === auth.user?.id">删除</n-button></template>删除「{{ user.name }}」及其私有资料、密钥和会话？最后一个管理员受宿主保护。</n-popconfirm></n-space></td></tr></tbody></n-table></div><n-pagination v-if="(users.total || 0) > 50" :page="page" :page-size="50" :item-count="users.total || 0" class="section-toolbar" @update:page="value => run(() => load(value))" /><n-modal v-model:show="editorShow" preset="card" :title="editing ? '编辑用户' : '创建用户'" class="form-modal" @after-leave="password = ''"><error-notice :error="error" /><n-form label-placement="top" @submit.prevent="run(save, '用户已保存')"><n-form-item label="用户名"><n-input v-model:value="name" /></n-form-item><n-form-item v-if="!editing" label="口令（8–128 个字符）"><n-input v-model:value="password" type="password" :input-props="{ autocomplete: 'new-password' }" show-password-on="click" /></n-form-item><n-form-item label="默认音质（创建时留空使用全站默认）"><n-select v-model:value="quality" :options="qualityOptions" clearable /></n-form-item><n-checkbox v-model:checked="isAdmin" :disabled="editing?.id === auth.user?.id">授予管理员权限</n-checkbox><p class="muted">不能取消自己的管理员角色；宿主同时保护最后一个管理员。</p><n-space justify="end"><n-button @click="editorShow = false">取消</n-button><n-button type="primary" attr-type="submit" :loading="busy">保存</n-button></n-space></n-form></n-modal><n-modal :show="resetUser !== null" preset="card" :title="`重置口令 · ${resetUser?.name || ''}`" class="form-modal" @update:show="value => { if (!value) { resetUser = null; resetPassword = '' } }"><error-notice :error="error" /><p class="muted">无需旧口令。重置后该用户的网页会话全部失效，API key 仍有效。</p><n-form label-placement="top" @submit.prevent="run(reset, '口令已重置')"><n-form-item label="新口令"><n-input v-model:value="resetPassword" type="password" :input-props="{ autocomplete: 'new-password' }" show-password-on="click" /></n-form-item><n-space justify="end"><n-button @click="resetUser = null; resetPassword = ''">取消</n-button><n-button type="primary" attr-type="submit" :loading="busy">确认重置</n-button></n-space></n-form></n-modal></template>
