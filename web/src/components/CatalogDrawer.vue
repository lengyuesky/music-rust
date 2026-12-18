<script setup lang="ts">
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue'
import { NButton, NDrawer, NDrawerContent, NEmpty, NSpace, NSpin, NTag } from 'naive-ui'
import { api, asApiError } from '../api'
import type { AlbumRef, ArtistDetail, Page, SonglistPage, StarItem, Track } from '../types'
import { catalogPanel, openAlbum } from '../state/catalog'
import { playFromContext } from '../state/player'
import { useDrawerWidth, useTask } from '../state/tasks'
import Cover from './Cover.vue'
import TrackTable from './TrackTable.vue'
import ErrorNotice from './ErrorNotice.vue'
const { run, error } = useTask()
const drawerWidth = useDrawerWidth(880)
const tracks = ref<Track[]>([])
const albums = ref<AlbumRef[]>([])
const description = ref<string | null>(null)
const loading = ref(false)
const problem = shallowRef<Error | null>(null)
const starred = ref(false)
const albumPage = ref(1)
const hasMore = ref(false)
const songPage = ref(0)
const songTotal = ref<number | null>(null)
const songMore = ref(false)
const moreLoading = ref(false)
let controller: AbortController | null = null
const selection = computed(() => catalogPanel.selection)
const title = computed(() => selection.value?.kind === 'artist' ? selection.value.artist.name : selection.value?.kind === 'album' ? selection.value.album.name : selection.value?.title || '详情')
const starSelection = computed(() => selection.value?.kind === 'artist' || selection.value?.kind === 'album')
watch([() => catalogPanel.show, () => catalogPanel.selection], async ([show, selected]) => {
  controller?.abort(); tracks.value = []; albums.value = []; description.value = null; problem.value = null; starred.value = false; albumPage.value = 1; hasMore.value = false; loading.value = false; songPage.value = 0; songTotal.value = null; songMore.value = false; moreLoading.value = false
  if (!show || !selected) return
  const current = new AbortController(); controller = current; loading.value = true
  try {
    if (selected.kind === 'tracks') tracks.value = selected.tracks
    else if (selected.kind === 'songlist') await moreSongs()
    else {
      const item: StarItem = selected.kind === 'artist' ? { kind: 'artist', artist: selected.artist } : { kind: 'album', album: selected.album }
      const response = await api<{ starred: boolean[] }>('/library/stars/contains', { method: 'POST', body: { items: [item] }, signal: current.signal })
      if (current.signal.aborted || controller !== current) return
      starred.value = response.starred[0] ?? false
      if (selected.kind === 'album') { const response = await api<{ album: AlbumRef; items: Track[] }>('/catalog/album', { method: 'POST', body: { album: selected.album }, signal: current.signal }); if (!current.signal.aborted && controller === current) tracks.value = response.items }
      else {
        const [detail, songs, records] = await Promise.all([
          api<ArtistDetail>('/catalog/artist', { method: 'POST', body: { artist: selected.artist }, signal: current.signal }),
          api<{ items: Track[] }>('/catalog/artist/tracks', { method: 'POST', body: { artist: selected.artist, limit: 100 }, signal: current.signal }),
          api<Page<AlbumRef>>('/catalog/artist/albums', { method: 'POST', body: { artist: selected.artist, page: 1 }, signal: current.signal }),
        ])
        if (current.signal.aborted || controller !== current) return
        description.value = detail.description; tracks.value = songs.items; albums.value = records.items; hasMore.value = records.hasMore
      }
    }
  } catch (cause) { if (!current.signal.aborted) problem.value = asApiError(cause) } finally { if (controller === current) loading.value = false }
})
async function star(): Promise<void> {
  const selected = selection.value; if (!selected || (selected.kind !== 'artist' && selected.kind !== 'album')) return
  const signal = controller?.signal
  const target = !starred.value
  const item: StarItem = selected.kind === 'artist' ? { kind: 'artist', artist: selected.artist } : { kind: 'album', album: selected.album }
  await api('/library/stars', { method: 'POST', body: { starred: target, items: [item] }, signal })
  if (selection.value === selected && !signal?.aborted) starred.value = target
}
async function moreAlbums(): Promise<void> {
  const selected = selection.value
  const signal = controller?.signal
  const page = albumPage.value + 1
  if (selected?.kind !== 'artist') return
  const response = await api<Page<AlbumRef>>('/catalog/artist/albums', { method: 'POST', body: { artist: selected.artist, page }, signal })
  if (selection.value !== selected || signal?.aborted) return
  albums.value.push(...response.items); albumPage.value = page; hasMore.value = response.hasMore
}
async function moreSongs(): Promise<void> {
  const selected = selection.value; const current = controller
  if (selected?.kind !== 'songlist' || !current || moreLoading.value) return
  const page = songPage.value + 1; moreLoading.value = true
  try {
    const response = await api<SonglistPage>('/catalog/songlist', { method: 'POST', body: { platform: selected.platform, id: selected.id, page }, signal: current.signal })
    if (current.signal.aborted || controller !== current || selection.value !== selected) return
    tracks.value.push(...response.items); songPage.value = page; songTotal.value = response.total; songMore.value = response.hasMore
  } finally { if (controller === current) moreLoading.value = false }
}
onUnmounted(() => controller?.abort())
</script>
<template><n-drawer v-model:show="catalogPanel.show" :width="drawerWidth"><n-drawer-content :title="title" closable><error-notice :error="problem || error" /><n-spin :show="loading"><div class="detail-hero"><cover v-if="starSelection" :target="selection?.kind === 'artist' ? { artist: selection.artist } : selection?.kind === 'album' ? { album: selection.album } : null" :size="96" /><div><n-tag v-if="starSelection" :bordered="false">{{ selection?.kind === 'artist' ? '歌手' : '专辑' }}</n-tag><h2>{{ title }}</h2><p v-if="description" class="description muted">{{ description }}</p><n-space><n-button type="primary" :disabled="!tracks.length" @click="run(() => playFromContext(tracks, 0, title))">播放全部</n-button><n-button v-if="starSelection" @click="run(star)">{{ starred ? '取消收藏' : '收藏' }}</n-button></n-space></div></div><h3 v-if="selection?.kind === 'artist'">热门曲目</h3><track-table :tracks="tracks" play-context="list" :context-label="title" /><n-space v-if="selection?.kind === 'songlist'" align="center" class="section-toolbar"><span class="muted">已加载 {{ tracks.length }} 首<span v-if="songTotal !== null"> / 共 {{ songTotal }} 首</span> · 播放当前已加载曲目</span><n-button v-if="songMore" :loading="moreLoading" :disabled="moreLoading" @click="run(moreSongs)">加载更多</n-button></n-space><template v-if="selection?.kind === 'artist'"><h3>专辑</h3><div class="record-grid"><button v-for="album in albums" :key="`${album.platform}-${album.id || album.name}`" class="record-card text-button" @click="openAlbum(album)"><cover :target="{ album }" :size="72" /><strong>{{ album.name }}</strong><small class="muted">{{ album.artist || title }}</small></button></div><n-empty v-if="!albums.length && !loading" description="暂无专辑" /><n-button v-if="hasMore" @click="run(moreAlbums)">加载更多专辑</n-button></template></n-spin></n-drawer-content></n-drawer></template>
