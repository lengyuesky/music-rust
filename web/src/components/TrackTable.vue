<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { NButton, NDropdown, NEmpty, NFormItem, NModal, NRate, NSelect, NSpace, NTable, NTag } from 'naive-ui'
import type { Playlist, Track } from '../types'
import { allPages, api } from '../api'
import { auth } from '../state/auth'
import { libraryMeta, loadLibraryMeta, rateTrack, toggleTrackStar } from '../state/library'
import { enqueue, playSinglePreserveQueue, playFromContext, player } from '../state/player'
import { openAlbum, openArtist } from '../state/catalog'
import { notify, useTask } from '../state/tasks'
import { albumRef, artistRef, duration, playlistOptionLabel } from '../utils/format'
import Cover from './Cover.vue'
import Glyph from './Glyph.vue'
import ErrorNotice from './ErrorNotice.vue'
const props = withDefaults(defineProps<{
  tracks: Track[]
  editable?: boolean
  canReplaceTrack?: boolean
  playContext?: 'list' | 'single'
  contextLabel?: string
  selectable?: boolean
  selectedIndexes?: Set<number>
  sourceIndexes?: number[]
  paginationKey?: string
}>(), { editable: false, playContext: 'single', contextLabel: '', selectable: false })
const emit = defineEmits<{
  remove: [track: Track, index: number]
  move: [index: number, offset: number]
  replaceTrack: [index: number]
  toggleSelect: [index: number]
  toggleAll: [checked: boolean]
}>()
const visibleCount = ref(80)
watch(() => props.paginationKey ?? props.tracks, () => { visibleCount.value = 80 })
const visibleTracks = computed(() => props.tracks.slice(0, visibleCount.value))
function sourceIndex(index: number): number { return props.sourceIndexes?.[index] ?? index }
function selectAll(event: Event): void { emit('toggleAll', (event.target as HTMLInputElement).checked) }
const { run, busy, error } = useTask()
const { run: runPlaylist, busy: playlistBusy, error: playlistError } = useTask()
const addTrack = ref<Track | null>(null)
const playlists = ref<Playlist[]>([])
const selected = ref<string | null>(null)
const playlistController = new AbortController()
onMounted(() => { void run(() => loadLibraryMeta()) })
onUnmounted(() => playlistController.abort())
async function addDialog(track: Track): Promise<void> {
  addTrack.value = track
  selected.value = null
  playlists.value = []
  const scope = auth.user?.isAdmin ? 'all' : 'mine'
  playlists.value = await allPages<Playlist>(`/library/playlists?scope=${scope}`, playlistController.signal)
}
async function add(): Promise<void> {
  const playlistId = selected.value
  const trackId = addTrack.value?.id
  if (!playlistId || !trackId) throw new Error('请选择要加入的歌单')
  const signal = playlistController.signal
  // 搜索结果可能仍在页面上，但宿主的临时曲目已过期。单曲详情会在本地缺失时补齐元数据。
  await api('/catalog/track', { method: 'POST', body: { id: trackId }, signal })
  const { added } = await api<{ added: number }>(`/library/playlists/${encodeURIComponent(playlistId)}/tracks/add`, {
    method: 'POST', body: { trackIds: [trackId], at: 'start' }, signal,
  })
  if (signal.aborted) return
  addTrack.value = null
  if (added) notify('已加入歌单')
  else notify('这首歌已在歌单中', 'info')
}
function action(key: string | number, track: Track, index: number): void {
  if (key === 'next') void run(() => enqueue(track, true), '已加入下一首')
  if (key === 'end') void run(() => enqueue(track), '已加入队尾')
  if (key === 'playlist') void runPlaylist(() => addDialog(track))
  if (key === 'replace') emit('replaceTrack', index)
  if (key === 'remove') emit('remove', track, index)
  if (key === 'up') emit('move', index, -1)
  if (key === 'down') emit('move', index, 1)
}
function play(track: Track, index: number): Promise<void> { return props.playContext === 'list' ? playFromContext(props.tracks, index, props.contextLabel) : playSinglePreserveQueue(track) }
function album(track: Track): void { const reference = albumRef(track); if (reference) openAlbum(reference) }
const options = computed(() => [
  { label: '加入下一首', key: 'next' },
  { label: '加入队尾', key: 'end' },
  { label: '添加到歌单…', key: 'playlist' },
  ...(props.canReplaceTrack ? [{ label: '更换歌曲…', key: 'replace' }] : []),
])
</script>
<template>
  <error-notice :error="error" />
  <n-empty v-if="!tracks.length" description="暂无曲目" class="empty-state" />
  <div v-else><div class="table-scroll"><n-table :bordered="false" :single-line="false" class="track-table"><thead><tr><th v-if="selectable"><input type="checkbox" aria-label="全选当前列表" :checked="tracks.length > 0 && tracks.every((_, index) => selectedIndexes?.has(sourceIndex(index)))" @change="selectAll" /></th><th class="track-number">#</th><th>曲目</th><th class="album-column">专辑</th><th>评分</th><th>时长</th><th class="track-actions">操作</th></tr></thead><tbody>
    <tr v-for="(track, index) in visibleTracks" :key="`${track.id}-${index}`" :class="{ 'current-track': player.current?.id === track.id }">
      <td v-if="selectable"><input type="checkbox" :aria-label="`选择 ${track.name}`" :checked="selectedIndexes?.has(sourceIndex(index))" @change="emit('toggleSelect', sourceIndex(index))" /></td>
      <td class="muted track-number"><n-button text class="track-play-index" :aria-label="`播放 ${track.name}`" @click="run(() => play(track, index))"><span class="track-index">{{ sourceIndex(index) + 1 }}</span><glyph name="play" :size="15" /></n-button><span v-if="player.current?.id === track.id" class="playing-bars" aria-label="正在播放"><i /><i /><i /></span></td>
      <td>
        <div class="track-title">
          <n-button text :aria-label="`播放 ${track.name}`" @click="run(() => play(track, index))"><cover :target="{ trackId: track.id }" :size="40" :label="track.name" /></n-button>
          <div class="track-text">
            <button class="text-button song-name" @click="run(() => play(track, index))">{{ track.name }}</button>
            <div class="artist-line">
              <template v-for="(artist, i) in track.artists" :key="i"><span v-if="i"> / </span><button class="text-button muted" @click="openArtist(artistRef(track, i))">{{ artist.name }}</button></template>
              <n-tag size="tiny" :bordered="false">{{ track.platform }}</n-tag>
              <button v-if="canReplaceTrack" class="text-button replace-track" title="更换歌曲"
                :aria-label="`更换歌曲「${track.name}」`" @click="emit('replaceTrack', sourceIndex(index))">
                <glyph name="swap" :size="13" />换歌
              </button>
            </div>
          </div>
        </div>
      </td>
      <td class="album-column"><button v-if="track.album" class="text-button muted" @click="album(track)">{{ track.album.name }}</button><span v-else class="muted">—</span></td>
      <td><n-rate :value="libraryMeta.ratings.get(track.id) || 0" size="small" :readonly="busy" clearable :allow-half="false" @update:value="value => run(() => rateTrack(track, value))" /></td>
      <td class="muted tabular">{{ track.durationMs ? duration(track.durationMs) : '—' }}</td>
      <td><n-space :size="8" :wrap="false"><n-button text :type="libraryMeta.stars.has(track.id) ? 'primary' : 'default'" :disabled="busy" :aria-label="libraryMeta.stars.has(track.id) ? '取消收藏' : '收藏曲目'" @click="run(() => toggleTrackStar(track))"><glyph name="heart" :size="18" /></n-button><n-dropdown trigger="click" :options="editable ? [...options, { label: '上移', key: 'up', disabled: sourceIndex(index) === 0 }, { label: '下移', key: 'down' }, { label: '从歌单移除', key: 'remove' }] : options" @select="key => action(key, track, sourceIndex(index))"><n-button text aria-label="更多曲目操作"><glyph name="more" :size="18" /></n-button></n-dropdown></n-space></td>
    </tr>
  </tbody></n-table></div><div v-if="tracks.length > visibleCount" class="track-load-more"><span>已显示 {{ visibleCount }} / {{ tracks.length }} 首</span><n-button size="tiny" @click="visibleCount = Math.min(visibleCount + 80, tracks.length)">加载更多 80 首</n-button><n-button size="tiny" @click="visibleCount = tracks.length">显示全部</n-button></div></div>
  <n-modal :show="addTrack !== null" preset="card" title="添加到歌单" class="form-modal"
    :closable="!playlistBusy" :mask-closable="!playlistBusy" :close-on-esc="!playlistBusy"
    @update:show="value => { if (!value) addTrack = null }">
    <error-notice :error="playlistError" />
    <p>将「{{ addTrack?.name }}」添加到歌单。</p>
    <n-form-item label="目标歌单">
      <n-select v-model:value="selected" :disabled="playlistBusy"
        :options="playlists.map(playlist => ({ label: playlistOptionLabel(playlist, auth.user?.id), value: playlist.id }))"
        filterable placeholder="选择歌单" />
    </n-form-item>
    <p v-if="!playlists.length && !playlistBusy && !playlistError" class="muted">暂无可添加的歌单，请先到「我的歌单」新建歌单。</p>
    <template #footer>
      <n-space justify="end">
        <n-button :disabled="playlistBusy" @click="addTrack = null">取消</n-button>
        <n-button type="primary" :loading="playlistBusy" :disabled="!selected || playlistBusy" @click="runPlaylist(add)">添加</n-button>
      </n-space>
    </template>
  </n-modal>
</template>
<style scoped>
.replace-track { display: inline-flex; align-items: center; gap: 3px; margin-left: 4px; min-height: 26px; padding: 3px 5px; border-radius: 6px; color: var(--accent); }
.replace-track:hover, .replace-track:focus-visible { background: var(--wash); }
</style>
