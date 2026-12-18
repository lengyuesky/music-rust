<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { NButton, NButtonGroup, NCard, NCheckbox, NEmpty, NForm, NFormItem, NInput, NModal, NPagination, NPopconfirm, NSelect, NSpace, NTag } from 'naive-ui'
import { allPages, api } from '../api'
import type { Page, Playlist, User } from '../types'
import { auth } from '../state/auth'
import { useTask } from '../state/tasks'
import { dateTime } from '../utils/format'
import PageHeading from '../components/PageHeading.vue'
import Cover from '../components/Cover.vue'
import Glyph from '../components/Glyph.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
import ImportModal from '../components/ImportModal.vue'
const route = useRoute(); const router = useRouter()
const { run, busy, error } = useTask()
const isAdmin = computed(() => auth.user?.isAdmin === true)
function parseOwnerId(raw: unknown): number | null {
  const value = Array.isArray(raw) ? raw[0] : raw
  const parsed = Number(value)
  return Number.isInteger(parsed) && parsed > 0 ? parsed : null
}
const scope = ref<'default' | 'all'>('default')
const ownerId = ref<number | null>(null)
const keyword = ref('')
const users = ref<User[]>([])
const page = ref(1); const list = ref<Page<Playlist>>({ items: [], total: 0, hasMore: false })
const importShow = ref(false); const editorShow = ref(false); const editing = ref<Playlist | null>(null)
const name = ref(''); const comment = ref(''); const publicValue = ref(false); const createOwnerId = ref<number | null>(null)
const myCount = computed(() => list.value.items.filter(playlist => playlist.ownerId === auth.user?.id).length)
const userOptions = computed(() => users.value.map(user => ({ label: user.id === auth.user?.id ? `${user.name}（当前账户）` : user.name, value: user.id })))
const selectedOwnerName = computed(() => users.value.find(user => user.id === ownerId.value)?.name || (ownerId.value ? `用户 #${ownerId.value}` : ''))
const backQuery = computed(() => {
  if (!isAdmin.value || scope.value !== 'all') return undefined
  return ownerId.value ? { scope: 'all', ownerId: String(ownerId.value) } : { scope: 'all' }
})
function syncFromRoute(): void {
  if (!isAdmin.value) { scope.value = 'default'; ownerId.value = null; keyword.value = ''; return }
  const routeOwner = parseOwnerId(route.query.ownerId)
  scope.value = route.query.scope === 'all' || routeOwner !== null ? 'all' : 'default'
  ownerId.value = scope.value === 'all' ? routeOwner : null
  keyword.value = typeof route.query.q === 'string' ? route.query.q : ''
}
async function syncRoute(): Promise<void> {
  const query: Record<string, string> = {}
  if (isAdmin.value && scope.value === 'all') {
    query.scope = 'all'
    if (ownerId.value) query.ownerId = String(ownerId.value)
    if (keyword.value.trim()) query.q = keyword.value.trim()
  }
  await router.replace({ path: '/playlists', query })
}
async function loadUsers(): Promise<void> {
  if (!isAdmin.value) { users.value = []; return }
  users.value = await allPages<User>('/users')
}
async function load(next = page.value): Promise<void> {
  const params = new URLSearchParams({ page: String(next), limit: '50' })
  if (isAdmin.value && scope.value === 'all') {
    params.set('scope', 'all')
    if (ownerId.value) params.set('ownerId', String(ownerId.value))
    if (keyword.value.trim()) params.set('query', keyword.value.trim())
  }
  list.value = await api<Page<Playlist>>(`/library/playlists?${params.toString()}`)
  page.value = next
}
async function switchScope(next: 'default' | 'all'): Promise<void> {
  if (scope.value === next) return
  scope.value = next
  if (next === 'default') { ownerId.value = null; keyword.value = '' }
  await syncRoute()
  await load(1)
}
async function changeOwner(next: number | null): Promise<void> {
  ownerId.value = next
  await syncRoute()
  await load(1)
}
async function applySearch(): Promise<void> {
  await syncRoute()
  await load(1)
}
function openPlaylist(playlist: Playlist): void {
  void router.push({ path: `/playlists/${encodeURIComponent(playlist.id)}`, query: backQuery.value })
}
function edit(playlist: Playlist | null): void {
  editing.value = playlist
  name.value = playlist?.name || ''
  comment.value = playlist?.comment || ''
  publicValue.value = playlist?.public ?? auth.defaultPublic
  createOwnerId.value = playlist ? playlist.ownerId : (isAdmin.value && scope.value === 'all' && ownerId.value ? ownerId.value : auth.user?.id ?? null)
  editorShow.value = true
}
async function save(): Promise<void> {
  if (!name.value.trim()) throw new Error('请填写歌单名称')
  const body: Record<string, unknown> = { name: name.value, comment: comment.value, public: publicValue.value }
  if (!editing.value && isAdmin.value && createOwnerId.value && createOwnerId.value !== auth.user?.id) body.ownerId = createOwnerId.value
  const response = await api<{ playlist: Playlist }>(editing.value ? `/library/playlists/${encodeURIComponent(editing.value.id)}` : '/library/playlists', { method: editing.value ? 'PATCH' : 'POST', body })
  editorShow.value = false; await load()
  if (!editing.value) openPlaylist(response.playlist)
}
async function remove(playlist: Playlist): Promise<void> { await api(`/library/playlists/${encodeURIComponent(playlist.id)}`, { method: 'DELETE' }); await load() }
function editable(playlist: Playlist): boolean { return auth.user?.isAdmin === true || playlist.ownerId === auth.user?.id }
watch(() => [route.query.scope, route.query.ownerId, route.query.q], () => {
  const prevScope = scope.value; const prevOwner = ownerId.value; const prevKeyword = keyword.value
  syncFromRoute()
  if (scope.value !== prevScope || ownerId.value !== prevOwner || keyword.value !== prevKeyword) void run(() => load(1))
})
onMounted(() => {
  syncFromRoute()
  void run(async () => {
    await Promise.all([load(1), loadUsers()])
  })
})
</script>
<template><page-heading title="把好音乐整理在一起" :description="isAdmin && scope === 'all' ? '管理员视图：可浏览、编辑、导入和整理全部用户的公开与私有歌单。' : '我的私人歌单与公开歌单。支持历史恢复、洛雪导入和远端订阅。'"><n-space><n-button @click="importShow = true">导入歌单</n-button><n-button type="primary" @click="edit(null)">新建歌单</n-button></n-space></page-heading><error-notice :error="error" /><div v-if="isAdmin" class="section-toolbar playlist-admin-bar"><n-button-group size="small"><n-button :type="scope === 'default' ? 'primary' : 'default'" @click="run(() => switchScope('default'))">我的与公开</n-button><n-button :type="scope === 'all' ? 'primary' : 'default'" @click="run(() => switchScope('all'))">全部用户歌单</n-button></n-button-group><template v-if="scope === 'all'"><n-select :value="ownerId" :options="userOptions" clearable filterable placeholder="按用户筛选（全部用户）" class="playlist-owner-filter" @update:value="value => run(() => changeOwner(value))" /><n-input v-model:value="keyword" clearable placeholder="搜索歌单名称、简介或用户名" class="playlist-search-filter" @keyup.enter="run(applySearch)" @clear="run(applySearch)" /><n-button size="small" :loading="busy" @click="run(applySearch)">筛选</n-button></template></div><div class="section-toolbar inline-row"><span class="muted"><template v-if="isAdmin && scope === 'all'"><template v-if="ownerId">正在查看「{{ selectedOwnerName }}」的歌单 · 共 {{ list.total }} 个（含私有）</template><template v-else>全部用户歌单 · 共 {{ list.total }} 个（含私有）</template></template><template v-else>本页我的歌单 {{ myCount }} 个 · 共 {{ list.total }} 个可读歌单</template></span><n-button size="small" :loading="busy" @click="run(() => load())">刷新</n-button></div><div class="playlist-grid"><n-card v-for="playlist in list.items" :key="playlist.id" :bordered="false" class="playlist-card"><button class="playlist-cover text-button" @click="openPlaylist(playlist)"><cover :target="{ playlistId: playlist.id }" :size="180" :label="playlist.name" /></button><div class="playlist-card-heading"><button class="text-button" @click="openPlaylist(playlist)"><h3>{{ playlist.name }}</h3></button><n-space :size="4"><n-tag v-if="isAdmin && playlist.ownerId !== auth.user?.id" size="small" type="warning" :bordered="false">{{ playlist.ownerName }}</n-tag><n-tag size="small" :type="playlist.public ? 'info' : 'default'">{{ playlist.public ? '公开' : '私有' }}</n-tag></n-space></div><p class="muted">{{ playlist.trackCount }} 首 · {{ playlist.ownerName }}</p><p v-if="playlist.comment" class="playlist-comment muted">{{ playlist.comment }}</p><small class="muted">更新于 {{ dateTime(playlist.updatedAt) }}</small><n-space v-if="editable(playlist)" class="playlist-card-actions"><n-button size="small" @click="edit(playlist)">编辑</n-button><n-popconfirm @positive-click="run(() => remove(playlist), '歌单已删除')"><template #trigger><n-button size="small" quaternary type="error">删除</n-button></template>删除「{{ playlist.name }}」（所属：{{ playlist.ownerName }}）？曲目历史及订阅也会一并删除。</n-popconfirm></n-space></n-card></div><n-empty v-if="!list.items.length && !busy" :description="isAdmin && scope === 'all' ? '当前筛选条件下暂无歌单' : '还没有歌单，新建一个或导入你喜欢的列表'" class="empty-state"><template #icon><glyph name="playlist" :size="46" /></template></n-empty><n-pagination v-if="(list.total || 0) > 50" :page="page" :page-size="50" :item-count="list.total || 0" class="section-toolbar" @update:page="value => run(() => load(value))" /><n-modal v-model:show="editorShow" preset="card" :title="editing ? '编辑歌单' : '新建歌单'" class="form-modal"><error-notice :error="error" /><n-form label-placement="top" @submit.prevent="run(save, '歌单已保存')"><n-form-item v-if="!editing && isAdmin && userOptions.length" label="所属用户"><n-select v-model:value="createOwnerId" :options="userOptions" filterable /></n-form-item><n-form-item v-if="editing && isAdmin && editing.ownerId !== auth.user?.id" label="所属用户"><n-tag type="warning" :bordered="false">{{ editing.ownerName }}</n-tag></n-form-item><n-form-item label="歌单名称" required><n-input v-model:value="name" :maxlength="100" /></n-form-item><n-form-item label="简介"><n-input v-model:value="comment" type="textarea" :rows="4" /></n-form-item><n-checkbox v-model:checked="publicValue">公开给其他已登录用户</n-checkbox><n-space justify="end" class="section-toolbar"><n-button @click="editorShow = false">取消</n-button><n-button attr-type="submit" type="primary" :loading="busy">保存</n-button></n-space></n-form></n-modal><import-modal v-model:show="importShow" :default-owner-id="scope === 'all' ? ownerId : null" @imported="run(() => load())" /></template>
