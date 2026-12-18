<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { NButton, NCheckbox, NForm, NFormItem, NInput, NModal, NSelect, NSpace, NTabPane, NTabs } from 'naive-ui'
import { allPages, api } from '../api'
import type { Platform, Playlist, User } from '../types'
import { auth } from '../state/auth'
import { notify, useTask } from '../state/tasks'
import { fileBase64 } from '../utils/files'
import { playlistOptionLabel } from '../utils/format'
import ErrorNotice from './ErrorNotice.vue'
const props = defineProps<{ show: boolean; target?: Playlist | null; defaultOwnerId?: number | null }>()
const emit = defineEmits<{ 'update:show': [show: boolean]; imported: [] }>()
const { run, busy, error } = useTask()
const type = ref('online')
const platforms = ref<Platform[]>([])
const playlists = ref<Playlist[]>([])
const users = ref<User[]>([])
const platform = ref<string | null>(null)
const targetId = ref<string | null>(null)
const ownerId = ref<number | null>(null)
const input = ref('')
const text = ref('')
const file = ref<File | null>(null)
const name = ref('')
const indices = ref('')
const publicValue = ref(false)
const userOptions = computed(() => users.value.map(user => ({ label: user.id === auth.user?.id ? `${user.name}（当前账户）` : user.name, value: user.id })))
watch(() => props.show, show => { if (show) { targetId.value = props.target?.id ?? null; ownerId.value = props.defaultOwnerId ?? auth.user?.id ?? null; publicValue.value = auth.defaultPublic; void run(load) } })
async function load(): Promise<void> {
  const endpoint = auth.user?.isAdmin ? '/library/playlists?scope=all' : '/library/playlists'
  const [available, list, loadedUsers] = await Promise.all([
    api<{ items: Platform[] }>('/catalog/platforms'),
    allPages<Playlist>(endpoint),
    auth.user?.isAdmin ? allPages<User>('/users') : Promise.resolve([]),
  ])
  platforms.value = available.items
  playlists.value = list.filter(playlist => auth.user?.isAdmin || playlist.ownerId === auth.user?.id)
  users.value = loadedUsers
}
function chooseFile(event: Event): void { file.value = (event.target as HTMLInputElement).files?.[0] ?? null }
async function submit(): Promise<void> {
  const body: Record<string, unknown> = {}
  if (type.value === 'online') { if (!input.value.trim()) throw new Error('请输入平台歌单 ID 或链接'); body.input = input.value.trim(); if (platform.value) body.platform = platform.value }
  else if (type.value === 'text') { if (!text.value.trim()) throw new Error('请输入曲目 ID、JSON 或洛雪列表'); if (new TextEncoder().encode(text.value).length > 32 * 1048576) throw new Error('导入文本不能超过 32 MiB'); body.text = text.value }
  else { if (!file.value || !file.value.size || file.value.size > 32 * 1048576) throw new Error('请选择非空且不超过 32 MiB 的列表文件'); body.dataB64 = await fileBase64(file.value) }
  if (targetId.value) {
    const target = props.target?.id === targetId.value ? props.target : playlists.value.find(playlist => playlist.id === targetId.value)
    body.targetId = targetId.value; if (target) body.expectedRevision = target.revision
  } else { if (name.value.trim()) body.name = name.value.trim(); body.public = publicValue.value; if (auth.user?.isAdmin && ownerId.value && ownerId.value !== auth.user.id) body.ownerId = ownerId.value }
  if (indices.value.trim()) { const selected = indices.value.split(/[,，\s]+/).filter(Boolean).map(Number); if (selected.some(index => !Number.isInteger(index) || index < 0) || new Set(selected).size !== selected.length) throw new Error('列表索引须为不重复的零基整数'); body.indices = selected }
  const response = await api<{ playlists: Playlist[]; added: number; skipped: number }>('/library/import', { method: 'POST', body })
  notify(`导入完成：新增 ${response.added} 首，跳过 ${response.skipped} 项`)
  emit('imported'); emit('update:show', false); input.value = ''; text.value = ''; file.value = null
}
</script>
<template><n-modal :show="show" preset="card" title="导入在线歌单 / 洛雪列表" class="form-modal wide-modal" @update:show="value => emit('update:show', value)"><error-notice :error="error" /><n-tabs v-model:value="type" type="segment"><n-tab-pane name="online" tab="平台歌单"><n-form-item label="平台（完整链接可自动识别）"><n-select v-model:value="platform" :options="platforms.map(item => ({ label: item.name, value: item.id }))" clearable /></n-form-item><n-form-item label="歌单 ID 或平台完整分享链接"><n-input v-model:value="input" placeholder="不支持任意网址或未展开的短链" /></n-form-item></n-tab-pane><n-tab-pane name="text" tab="文本 / JSON"><n-input v-model:value="text" type="textarea" :rows="7" placeholder="曲目 ID 列表、完整 Track JSON 或洛雪备份 JSON" /></n-tab-pane><n-tab-pane name="file" tab="文件 / gzip"><label class="file-picker"><input type="file" accept=".json,.txt,.lxmc,.gz,.gzip" @change="chooseFile" /><span>{{ file?.name || '选择列表文件（最多 32 MiB）' }}</span></label><p class="muted">支持洛雪 JSON、gzip .lxmc 和普通文本；解析与限量在宿主完成。</p></n-tab-pane></n-tabs><n-form label-placement="top"><n-form-item label="导入目标"><n-select v-model:value="targetId" :options="playlists.map(playlist => ({ label: `追加到：${playlistOptionLabel(playlist, auth.user?.id)}`, value: playlist.id }))" filterable placeholder="留空新建歌单（多个列表分别创建）" clearable /></n-form-item><template v-if="!targetId"><n-form-item v-if="auth.user?.isAdmin && userOptions.length" label="新建歌单所属用户"><n-select v-model:value="ownerId" :options="userOptions" filterable /></n-form-item><n-form-item label="新歌单名称（留空保留文件 / 远端名称）"><n-input v-model:value="name" /></n-form-item><n-checkbox v-model:checked="publicValue">公开新建歌单</n-checkbox></template><n-form-item label="所选列表索引（可选，零基，如 0,2；留空全选）"><n-input v-model:value="indices" /></n-form-item></n-form><template #footer><n-space justify="end"><n-button @click="emit('update:show', false)">取消</n-button><n-button type="primary" :loading="busy" @click="run(submit)">开始导入</n-button></n-space></template></n-modal></template>
