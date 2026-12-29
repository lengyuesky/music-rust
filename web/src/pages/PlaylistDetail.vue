<script setup lang="ts">
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { NButton, NCard, NCheckbox, NDropdown, NForm, NFormItem, NInput, NModal, NPopconfirm, NSelect, NSpace, NSwitch, NTabPane, NTabs, NTable, NTag } from 'naive-ui'
import { api, allPages } from '../api'
import type { Page, Platform, Playlist, PlaylistHistory, Subscription, Track } from '../types'
import { auth } from '../state/auth'
import { playFromContext } from '../state/player'
import { notify, useTask } from '../state/tasks'
import { dateTime, listeningTime, playlistOptionLabel } from '../utils/format'
import { playlistPositions } from '../utils/playlist'
import { fileBase64, validateCover } from '../utils/files'
import { downloadTextFile, formatPlaylistJson, formatPlaylistM3u, formatPlaylistTxt } from '../utils/export'
import Cover from '../components/Cover.vue'
import Glyph from '../components/Glyph.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
import TrackTable from '../components/TrackTable.vue'
import TrackReplacementModal from '../components/TrackReplacementModal.vue'
import ImportModal from '../components/ImportModal.vue'
const route = useRoute(); const router = useRouter()
const { run, busy, error } = useTask()
const playlist = ref<Playlist | null>(null); const tracks = ref<Track[]>([]); const history = ref<PlaylistHistory[]>([]); const subscription = ref<Subscription | null>(null)
const platforms = ref<Platform[]>([]); const platform = ref<string | null>(null); const remoteInput = ref(''); const auto = ref(false)
const importShow = ref(false); const editorShow = ref(false); const name = ref(''); const comment = ref(''); const publicValue = ref(false)
const organize = ref(false); const filter = ref(''); const selectedIndexes = ref(new Set<number>()); const targetPlaylist = ref<string | null>(null); const targetPlaylists = ref<Playlist[]>([]); const bulkTargetShow = ref(false); const dedupeShow = ref(false); const deleteShow = ref(false)
const isManagingOther = computed(() => Boolean(auth.user?.isAdmin && playlist.value && playlist.value.ownerId !== auth.user.id))
const backLocation = computed(() => {
  const query: Record<string, string> = {}
  if (route.query.scope === 'all' || route.query.ownerId) {
    query.scope = 'all'
    if (typeof route.query.ownerId === 'string' && route.query.ownerId) query.ownerId = route.query.ownerId
  }
  return Object.keys(query).length ? { path: '/playlists', query } : '/playlists'
})
const backLabel = computed(() => {
  if (route.query.ownerId && playlist.value) return `返回「${playlist.value.ownerName}」的歌单`
  if (route.query.scope === 'all') return '返回全部用户歌单'
  return '返回我的歌单'
})
const duplicateCount = computed(() => { const ids = playlist.value?.trackIds || []; return ids.length - new Set(ids).size })
const filteredTracks = computed(() => tracks.value.map((track, index) => ({ track, index })).filter(({ track }) => !filter.value.trim() || `${track.name} ${track.artists.map(artist => artist.name).join(' ')} ${track.album?.name || ''}`.toLocaleLowerCase().includes(filter.value.trim().toLocaleLowerCase())))
const shownTracks = computed(() => filteredTracks.value.map(item => item.track)); const sourceIndexes = computed(() => filteredTracks.value.map(item => item.index))
const exportOptions = [{ label: '导出 TXT', key: 'txt' }, { label: '导出 M3U', key: 'm3u' }, { label: '导出 JSON', key: 'json' }]
const moreOptions = computed(() => [{ label: '编辑歌单信息', key: 'edit' }, { label: '从平台导入', key: 'import' }, { label: '上传封面', key: 'cover' }, ...(playlist.value?.coverId ? [{ label: '清除上传封面', key: 'clear-cover' }] : []), { label: '删除歌单', key: 'delete' }])
const writable = computed(() => auth.user?.isAdmin || playlist.value?.ownerId === auth.user?.id)
const positions = computed(() => playlistPositions(playlist.value?.trackIds ?? [], tracks.value))
const replacement = shallowRef<{ playlist: Playlist; position: number; track: Track } | null>(null)
const path = computed(() => `/library/playlists/${encodeURIComponent(String(route.params.id))}`)
const controller = new AbortController()
let loadGeneration = 0
async function load(): Promise<void> {
  const target = path.value
  const token = ++loadGeneration
  const signal = controller.signal
  const response = await api<{ playlist: Playlist }>(target, { signal })
  const metadata = await api<{ items: Track[] }>('/catalog/tracks', { method: 'POST', body: { ids: response.playlist.trackIds || [] }, signal })
  const canWrite = auth.user?.isAdmin || response.playlist.ownerId === auth.user?.id
  const [versions, bound, available] = canWrite ? await Promise.all([api<Page<PlaylistHistory>>(`${target}/history?page=1&limit=10`, { signal }), api<{ subscription: Subscription | null }>(`${target}/subscription`, { signal }), api<{ items: Platform[] }>('/catalog/platforms', { signal })]) : [{ items: [] }, { subscription: null }, { items: [] }]
  if (signal.aborted || token !== loadGeneration) return
  playlist.value = response.playlist; tracks.value = metadata.items
  clearSelection()
  history.value = versions.items; subscription.value = bound.subscription; platforms.value = available.items
  platform.value = bound.subscription?.platform ?? available.items[0]?.id ?? null; remoteInput.value = bound.subscription?.remoteId ?? ''; auto.value = bound.subscription?.auto ?? false
}
function clearSelection(): void { selectedIndexes.value = new Set<number>() }
function edit(): void { name.value = playlist.value?.name || ''; comment.value = playlist.value?.comment || ''; publicValue.value = playlist.value?.public ?? false; editorShow.value = true }
async function saveMetadata(): Promise<void> { if (!name.value.trim()) throw new Error('请填写歌单名称'); await api(path.value, { method: 'PATCH', body: { name: name.value, comment: comment.value, public: publicValue.value } }); editorShow.value = false; await load() }
async function remove(): Promise<void> { await api(path.value, { method: 'DELETE' }); deleteShow.value = false; await router.push(backLocation.value) }
function openReplacement(index: number): void {
  const list = playlist.value
  const position = positions.value[index]
  const track = tracks.value[index]
  if (busy.value || !writable.value || !list || list.id !== route.params.id || !track || position === undefined) return
  replacement.value = { playlist: list, position, track }
}
function refreshPlaylist(): void {
  replacement.value = null
  void run(load)
}
async function move(index: number, offset: number): Promise<void> {
  const ids = [...(playlist.value?.trackIds || [])]
  const from = positions.value[index]; const next = positions.value[index + offset]
  if (from === undefined || next === undefined) return
  const id = ids[from]; const other = ids[next]; if (!id || !other) return
  ids[from] = other; ids[next] = id
  await api(`${path.value}/tracks`, { method: 'PUT', body: { trackIds: ids, expectedRevision: playlist.value?.revision } }); clearSelection(); await load()
}
async function removeTrack(track: Track): Promise<void> { await api(`${path.value}/tracks/remove`, { method: 'POST', body: { trackIds: [track.id] } }); clearSelection(); await load() }
function exportPlaylist(key: string | number): void { if (!playlist.value) return; const ext = key === 'txt' ? 'txt' : key === 'm3u' ? 'm3u' : 'json'; const content = key === 'txt' ? formatPlaylistTxt(playlist.value.name, tracks.value) : key === 'm3u' ? formatPlaylistM3u(playlist.value.name, tracks.value) : formatPlaylistJson(playlist.value, tracks.value); downloadTextFile(`${playlist.value.name}.${ext}`, content, key === 'json' ? 'application/json' : 'text/plain;charset=utf-8') }
function more(key: string | number): void { if (key === 'edit') edit(); if (key === 'import') importShow.value = true; if (key === 'cover') document.getElementById('playlist-cover-file')?.click(); if (key === 'clear-cover') void run(clearCover, '已清除上传封面'); if (key === 'delete') deleteShow.value = true }
function toggleSelected(index: number): void { const next = new Set(selectedIndexes.value); next.has(index) ? next.delete(index) : next.add(index); selectedIndexes.value = next }
function toggleAll(checked: boolean): void { const next = new Set(selectedIndexes.value); for (const index of sourceIndexes.value) checked ? next.add(index) : next.delete(index); selectedIndexes.value = next }
async function bulkRemove(): Promise<void> { const ids = tracks.value.filter((_, index) => selectedIndexes.value.has(index)).map(track => track.id); const nextIds = (playlist.value?.trackIds || []).filter(id => !ids.includes(id)); await api(`${path.value}/tracks`, { method: 'PUT', body: { trackIds: nextIds, expectedRevision: playlist.value?.revision } }); clearSelection(); await load() }
async function dedupe(): Promise<void> { const seen = new Set<string>(); const ids = (playlist.value?.trackIds || []).filter(id => { if (seen.has(id)) return false; seen.add(id); return true }); await api(`${path.value}/tracks`, { method: 'PUT', body: { trackIds: ids, expectedRevision: playlist.value?.revision } }); clearSelection(); dedupeShow.value = false; await load() }
async function bulkAdd(): Promise<void> { if (!targetPlaylist.value) throw new Error('请选择目标歌单'); const trackIds = tracks.value.filter((_, index) => selectedIndexes.value.has(index)).map(track => track.id); await api(`/library/playlists/${encodeURIComponent(targetPlaylist.value)}/tracks/add`, { method: 'POST', body: { trackIds, at: 'start' } }); clearSelection(); bulkTargetShow.value = false; targetPlaylist.value = null }
async function openBulkTarget(): Promise<void> { const endpoint = auth.user?.isAdmin ? '/library/playlists?scope=all' : '/library/playlists'; targetPlaylists.value = (await allPages<Playlist>(endpoint)).filter(item => auth.user?.isAdmin || item.ownerId === auth.user?.id).filter(item => item.id !== playlist.value?.id); targetPlaylist.value = null; bulkTargetShow.value = true }
async function restore(item: PlaylistHistory): Promise<void> { await api(`${path.value}/history/${item.id}/restore`, { method: 'POST', body: { expectedRevision: playlist.value?.revision } }); await load() }
async function uploadCover(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement; const file = input.files?.[0]; if (!file) return
  const target = path.value
  try { validateCover(file); const response = await api<{ coverId: string }>('/library/playlists/cover', { method: 'POST', body: { contentType: file.type, dataB64: await fileBase64(file) } }); await api(target, { method: 'PATCH', body: { coverId: response.coverId } }); await load() } finally { input.value = '' }
}
async function clearCover(): Promise<void> { await api(path.value, { method: 'PATCH', body: { coverId: '' } }); await load() }
async function saveSubscription(): Promise<void> { if (!platform.value || !remoteInput.value.trim()) throw new Error('请填写订阅平台和远端歌单 ID / 链接'); const response = await api<{ subscription: Subscription }>(`${path.value}/subscription`, { method: 'PUT', body: { platform: platform.value, input: remoteInput.value.trim(), auto: auto.value } }); subscription.value = response.subscription }
async function switchAuto(value: boolean): Promise<void> {
  if (!subscription.value) return
  const response = await api<{ subscription: Subscription }>(`${path.value}/subscription`, { method: 'PUT', body: { platform: subscription.value.platform, input: subscription.value.remoteId, auto: value } })
  subscription.value = response.subscription; auto.value = value
}
async function sync(): Promise<void> { const response = await api<{ playlist: Playlist; subscription: Subscription; added: number }>(`${path.value}/subscription/sync`, { method: 'POST', body: { expectedRevision: playlist.value?.revision, expectedVersion: subscription.value?.version } }); await load(); notify(`同步完成，新增 ${response.added} 首`) }
async function cancelSubscription(): Promise<void> { await api(`${path.value}/subscription`, { method: 'DELETE' }); subscription.value = null; remoteInput.value = ''; auto.value = false }
watch(() => route.params.id, refreshPlaylist, { immediate: true })
onUnmounted(() => controller.abort())
</script>
<template><div class="section-toolbar"><n-button text @click="router.push(backLocation)"><glyph name="back" :size="18" />{{ backLabel }}</n-button><n-button size="small" :loading="busy" @click="run(load)">刷新</n-button></div><error-notice :error="error" /><template v-if="playlist"><div class="detail-hero"><cover :target="playlist.coverId ? { coverId: playlist.coverId } : { playlistId: playlist.id }" :size="160" :label="playlist.name" /><div class="detail-hero-content"><n-space align="center"><n-tag :bordered="false">{{ playlist.public ? '公开歌单' : '私人歌单' }}</n-tag><n-tag v-if="isManagingOther" type="warning" size="small" :bordered="false">管理员管理 · 所属 {{ playlist.ownerName }}</n-tag><small v-else class="muted">{{ playlist.ownerName }}</small></n-space><h1>{{ playlist.name }}</h1><p v-if="playlist.comment" class="description muted">{{ playlist.comment }}</p><p class="muted">{{ playlist.trackCount }} 首 · {{ listeningTime(playlist.durationMs) }} · 更新于 {{ dateTime(playlist.updatedAt) }}</p><n-space><n-button type="primary" :disabled="!tracks.length" @click="run(() => playFromContext(tracks, 0, playlist?.name || ''))">播放全部</n-button><n-switch v-if="writable" v-model:value="organize" /> <span v-if="writable">整理模式</span><n-dropdown :options="exportOptions" @select="exportPlaylist"><n-button>导出</n-button></n-dropdown><n-dropdown v-if="writable" :options="moreOptions" @select="more"><n-button>更多</n-button></n-dropdown><input id="playlist-cover-file" class="visually-hidden" type="file" accept="image/jpeg,image/png" :disabled="busy" @change="event => run(() => uploadCover(event), '封面已更新')" /></n-space></div></div><n-tabs type="line"><n-tab-pane name="tracks" tab="曲目"><div class="playlist-filter"><n-input v-model:value="filter" clearable placeholder="筛选歌名、歌手或专辑" /><span class="muted">{{ shownTracks.length }} / {{ tracks.length }} 首</span></div><p v-if="writable" class="muted">整理模式支持批量选择；筛选时禁用顺序调整，避免索引错位。</p>
  <track-table :tracks="shownTracks" :source-indexes="sourceIndexes" :selected-indexes="selectedIndexes" :pagination-key="`${playlist.id}:${filter}`"
    :selectable="organize" :editable="writable && !filter.trim()" :can-replace-track="writable"
    play-context="list" :context-label="playlist.name" @toggle-select="toggleSelected" @toggle-all="toggleAll"
    @replace-track="openReplacement" @move="(index, offset) => run(() => move(index, offset), '顺序已保存')"
    @remove="track => run(() => removeTrack(track), '曲目已移除')" />
  <track-replacement-modal v-if="replacement && writable" v-bind="replacement" :platforms="platforms"
    @close="replacement = null" @refresh="refreshPlaylist" />
<div v-if="organize" class="bulk-organize-bar"><strong>已选 {{ selectedIndexes.size }} 首</strong><n-button size="small" @click="toggleAll(true)">全选当前筛选</n-button><n-button size="small" @click="selectedIndexes.clear()">清空选择</n-button><n-button size="small" :disabled="!selectedIndexes.size" @click="openBulkTarget">批量添加到其他歌单</n-button><n-button size="small" type="error" :disabled="!selectedIndexes.size" @click="run(bulkRemove, '已批量移除')">批量移除</n-button><n-button size="small" @click="dedupeShow = true">一键去重</n-button></div></n-tab-pane><n-tab-pane v-if="writable" name="history" tab="最近 10 条历史"><n-table :bordered="false"><thead><tr><th>保存时间</th><th>曲目数</th><th>版本</th><th>恢复</th></tr></thead><tbody><tr v-for="item in history" :key="item.id"><td>{{ dateTime(item.createdAt) }}</td><td>{{ item.count }}</td><td class="tabular">{{ item.revision }}</td><td><n-popconfirm @positive-click="run(() => restore(item), '已恢复历史版本')"><template #trigger><n-button size="small" :disabled="busy">恢复此版本</n-button></template>恢复为 {{ item.count }} 首？当前曲目会先保存为另一条历史记录。</n-popconfirm></td></tr><tr v-if="!history.length"><td colspan="4" class="muted">尚无曲目变更历史。</td></tr></tbody></n-table></n-tab-pane><n-tab-pane v-if="writable" name="subscription" tab="歌单订阅"><n-card :bordered="false"><p class="muted">绑定完整远端歌单；同步只追加新发现的曲目，不删除或重排本地内容。主动移除的已见曲目不会自动复活。</p><div v-if="subscription" class="subscription-status"><n-space align="center"><n-tag type="info">{{ subscription.platform }} · {{ subscription.remoteId }}</n-tag><n-switch :value="subscription.auto" :loading="busy" @update:value="value => run(() => switchAuto(value), '自动同步设置已保存')" /><span>每日自动同步</span></n-space><p class="muted">上次同步 {{ dateTime(subscription.lastAt) }} · 下次计划 {{ dateTime(subscription.nextAt) }}</p><p v-if="subscription.error" class="danger-text">{{ subscription.error }}</p><n-space><n-button type="primary" :loading="busy" @click="run(sync)">立即同步</n-button><n-popconfirm @positive-click="run(cancelSubscription, '已取消订阅')"><template #trigger><n-button>取消订阅</n-button></template>只删除订阅配置，保留本地歌单和曲目。</n-popconfirm></n-space></div><n-form class="subscription-form" label-placement="top" @submit.prevent="run(saveSubscription, '订阅来源已保存')"><n-form-item label="平台"><n-select v-model:value="platform" :options="[...platforms.map(item => ({ label: item.name, value: item.id })), ...(subscription && !platforms.some(item => item.id === subscription?.platform) ? [{ label: subscription.platform, value: subscription.platform }] : [])]" /></n-form-item><n-form-item label="远端歌单 ID 或平台完整链接"><n-input v-model:value="remoteInput" /></n-form-item><n-checkbox v-model:checked="auto">保存时启用自动同步</n-checkbox><n-button class="section-toolbar" attr-type="submit" :loading="busy">{{ subscription ? '更新订阅来源' : '绑定订阅' }}</n-button></n-form></n-card></n-tab-pane></n-tabs><n-modal v-model:show="bulkTargetShow" preset="card" title="批量添加到其他歌单" class="form-modal"><n-select v-model:value="targetPlaylist" :options="targetPlaylists.map(item => ({ label: playlistOptionLabel(item, auth.user?.id), value: item.id }))" filterable placeholder="选择目标歌单" /><template #footer><n-space justify="end"><n-button @click="bulkTargetShow = false">取消</n-button><n-button type="primary" :disabled="!targetPlaylist" :loading="busy" @click="run(bulkAdd, '已添加到目标歌单')">添加</n-button></n-space></template></n-modal><n-modal v-model:show="dedupeShow" preset="dialog" title="一键去重" positive-text="确认去重" negative-text="取消" @positive-click="run(dedupe, '重复曲目已移除')">将移除 {{ duplicateCount }} 首重复曲目，并保留首次出现顺序。</n-modal><n-modal v-model:show="deleteShow" preset="dialog" type="warning" title="删除歌单" positive-text="确认删除" negative-text="取消" @positive-click="run(remove, '歌单已删除')">删除「{{ playlist.name }}」（所属：{{ playlist.ownerName }}）？曲目历史及订阅也会一并删除。</n-modal><import-modal v-model:show="importShow" :target="playlist" @imported="run(load)" /><n-modal v-model:show="editorShow" preset="card" title="编辑歌单信息" class="form-modal"><error-notice :error="error" /><n-form label-placement="top" @submit.prevent="run(saveMetadata, '歌单信息已保存')"><n-form-item label="名称"><n-input v-model:value="name" :maxlength="100" /></n-form-item><n-form-item label="简介"><n-input v-model:value="comment" type="textarea" /></n-form-item><n-checkbox v-model:checked="publicValue">公开给其他已登录用户</n-checkbox><n-space justify="end" class="section-toolbar"><n-button @click="editorShow = false">取消</n-button><n-button attr-type="submit" type="primary" :loading="busy">保存</n-button></n-space></n-form></n-modal></template></template>
