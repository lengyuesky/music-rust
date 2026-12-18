<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { NButton, NCard, NCheckboxGroup, NCheckbox, NEmpty, NInput, NSelect, NSpace, NSpin, NTabPane, NTabs } from 'naive-ui'
import { api, ApiError, asApiError, searchStream } from '../api'
import type { AlbumRef, ArtistRef, Board, ErrorDetail, Page, Platform, Songlist, SonglistOption, SonglistTagsResponse, Track } from '../types'
import { openAlbum, openArtist, openSonglist, openTracks } from '../state/catalog'
import { useRoute } from 'vue-router'
import { discoverState } from '../state/discover'
import { useTask } from '../state/tasks'
import { playAll } from '../state/player'
import PageHeading from '../components/PageHeading.vue'
import Cover from '../components/Cover.vue'
import Glyph from '../components/Glyph.vue'
import TrackTable from '../components/TrackTable.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
import ImportModal from '../components/ImportModal.vue'
const route = useRoute()
const { run, busy, error } = useTask()
const platforms = ref<Platform[]>([]); const selectedPlatforms = ref<string[]>([])
const platformsReady = ref(false)
const query = ref(discoverState.query); const kind = ref<'tracks' | 'artists' | 'albums'>(discoverState.searchType); const tab = ref(discoverState.tab); const searchPage = ref(1)
const trackResults = ref<Track[]>(discoverState.searchResults.tracks); const artistResults = ref<ArtistRef[]>(discoverState.searchResults.artists); const albumResults = ref<AlbumRef[]>(discoverState.searchResults.albums)
const failures = ref<Record<string, ApiError>>({}); const completed = ref<string[]>([]); const searching = ref(false)
const clock = ref(Date.now())
let cooldownTimer: ReturnType<typeof setInterval> | undefined
const retryAt = computed(() => Math.max(0, ...Object.values(failures.value).map(failure => failure.retryAt)))
function updateCooldown(): void {
  clearInterval(cooldownTimer); cooldownTimer = undefined; clock.value = Date.now()
  if (retryAt.value > clock.value) cooldownTimer = setInterval(() => { clock.value = Date.now(); if (clock.value >= retryAt.value) { clearInterval(cooldownTimer); cooldownTimer = undefined } }, 1000)
}
watch(retryAt, updateCooldown, { flush: 'sync' })
const retrySeconds = computed(() => Math.max(0, Math.ceil((retryAt.value - clock.value) / 1000)))
const failureDetails = ref(false)
const advancedFilters = ref(false)
const boards = ref<Board[]>(discoverState.boards); const lists = ref<Songlist[]>(discoverState.playlists); const listPlatform = ref<string | null>(discoverState.playlistPlatform); const listPage = ref(discoverState.playlistPage); const listTotal = ref<number | null>(discoverState.playlistTotal); const listMore = ref(discoverState.playlistMore); const listLoading = ref(false)
const sortId = ref(discoverState.playlistSortId); const tagId = ref(discoverState.playlistTagId); const tagName = ref(discoverState.playlistTagName); const categoriesExpanded = ref(discoverState.playlistCategoriesExpanded); const importShow = ref(false)
const listError = ref<ApiError | null>(null)
const songlistTags = computed(() => listPlatform.value ? discoverState.songlistTagsByPlatform[listPlatform.value] : undefined)
const hasTagFilters = computed(() => !!(songlistTags.value?.hotTags.length || songlistTags.value?.categories.length))
const selectedTagName = computed(() => {
  if (!tagId.value) return ''
  const tags = songlistTags.value
  return tags?.hotTags.find(tag => tag.id === tagId.value)?.name || tags?.categories.flatMap(group => group.tags).find(tag => tag.id === tagId.value)?.name || tagName.value || tagId.value
})
const selectedOutsideHotTags = computed(() => !!tagId.value && !songlistTags.value?.hotTags.some(tag => tag.id === tagId.value))
let controller: AbortController | null = null
let listController: AbortController | null = null
let tagsController: AbortController | null = null
const resultCount = computed(() => kind.value === 'tracks' ? trackResults.value.length : kind.value === 'artists' ? artistResults.value.length : albumResults.value.length)
async function load(): Promise<void> {
  const response = await api<{ items: Platform[] }>('/catalog/platforms'); platforms.value = response.items; selectedPlatforms.value = response.items.map(platform => platform.id)
  if (!response.items.some(platform => platform.id === listPlatform.value)) listPlatform.value = response.items[0]?.id ?? null
  platformsReady.value = true
  if (!boards.value.length) boards.value = (await api<{ items: Board[] }>('/catalog/boards', { method: 'POST' })).items
}
async function search(page = 1): Promise<void> {
  controller?.abort()
  if (retrySeconds.value > 0) throw new ApiError({ code: 'rate_limited', message: '搜索平台仍在限频，请等待倒计时后重试', retryAfterMs: retrySeconds.value * 1000 })
  if (!query.value.trim()) throw new Error('请输入搜索关键词')
  if (!selectedPlatforms.value.length) throw new Error('请至少选择一个平台')
  const current = new AbortController(); controller = current; searching.value = true; searchPage.value = page
  trackResults.value = []; artistResults.value = []; albumResults.value = []; failures.value = {}; completed.value = []
  const payload = { query: query.value, platforms: selectedPlatforms.value, page, limit: 30 }
  const seen = new Set<string>()
  function complete(platform: string, failure: ErrorDetail | null): void { if (current.signal.aborted) return; if (!completed.value.includes(platform)) completed.value.push(platform); if (failure) failures.value[platform] = new ApiError(failure) }
  function unique<T>(items: T[], key: (item: T) => string): T[] { return items.filter(item => { const id = key(item); if (seen.has(id)) return false; seen.add(id); return true }) }
  try {
    if (kind.value === 'tracks') await searchStream<Track>('tracks', payload, line => { if (current.signal.aborted) return; complete(line.platform, line.error); trackResults.value.push(...unique(line.items, track => track.id)) }, current.signal)
    else if (kind.value === 'artists') await searchStream<ArtistRef>('artists', payload, line => { if (current.signal.aborted) return; complete(line.platform, line.error); artistResults.value.push(...unique(line.items, artist => `${artist.platform}:${artist.id || artist.name.trim().replace(/\s+/g, ' ').toLowerCase()}`)) }, current.signal)
    else await searchStream<AlbumRef>('albums', payload, line => { if (current.signal.aborted) return; complete(line.platform, line.error); albumResults.value.push(...unique(line.items, album => `${album.platform}:${album.id || `${album.name}:${album.artist}`}`)) }, current.signal)
  } finally { if (controller === current) searching.value = false }
}
async function openBoard(board: Board): Promise<void> { const response = await api<{ board: Board; items: Track[] }>('/catalog/board', { method: 'POST', body: { id: board.id } }); openTracks(response.board.name, response.items) }
async function loadSonglistTags(platform: string): Promise<void> {
  tagsController?.abort()
  if (discoverState.songlistTagsByPlatform[platform]) return
  const current = new AbortController(); tagsController = current
  try {
    const response = await api<SonglistTagsResponse>('/catalog/songlist-tags', { method: 'POST', body: { platform }, signal: current.signal })
    if (current.signal.aborted || tagsController !== current || listPlatform.value !== platform) return
    discoverState.songlistTagsByPlatform[platform] = response
  } catch { /* 标签是渐进增强；失败时保留默认浏览与手动 ID 筛选。 */ }
}
async function browseLists(page = 1): Promise<void> {
  if (!listPlatform.value) return
  listController?.abort(); const current = new AbortController(); listController = current; listLoading.value = true; listError.value = null; listPage.value = page
  try {
    const response = await api<Page<Songlist>>('/catalog/songlists', { method: 'POST', body: { platform: listPlatform.value, page, sortId: sortId.value || null, tagId: tagId.value || null }, signal: current.signal })
    if (current.signal.aborted || listController !== current) return
    lists.value = response.items; listTotal.value = response.total; listMore.value = response.hasMore
  } catch (cause) {
    if (!current.signal.aborted && listController === current) listError.value = asApiError(cause)
  } finally { if (listController === current) listLoading.value = false }
}
function chooseSort(id: string): void { sortId.value = id; void browseLists() }
function chooseTag(tag: SonglistOption | null): void { tagId.value = tag?.id ?? ''; tagName.value = tag?.name ?? ''; categoriesExpanded.value = false; void browseLists() }
function openList(list: Songlist): void { if (listPlatform.value) openSonglist(listPlatform.value, list.id, list.name) }
watch([tab, listPlatform, platformsReady], ([value, platform, ready], [previousTab, previousPlatform, previousReady]) => {
  if (platform !== previousPlatform && previousPlatform !== undefined) {
    sortId.value = ''; tagId.value = ''; tagName.value = ''; categoriesExpanded.value = false; listPage.value = 1
    lists.value = []; listTotal.value = null; listMore.value = false; listError.value = null
  }
  if (value !== 'songlists') { listController?.abort(); tagsController?.abort(); return }
  if (ready && platform && (previousTab !== value || previousPlatform !== platform || !previousReady)) { void loadSonglistTags(platform); void browseLists(listPage.value) }
}, { immediate: true })
function choosePlatforms(values: (string | number)[]): void { selectedPlatforms.value = values.filter((value): value is string => typeof value === 'string') }
function cancelSearch(): void { controller?.abort() }
onMounted(() => { void run(load); const q = route.query.q; if (typeof q === 'string' && q.trim() && q !== discoverState.query) { tab.value = 'search'; kind.value = 'tracks'; query.value = q; void run(async () => { await load(); await search() }) } })
watch(() => route.query.q, q => { if (typeof q === 'string' && q.trim() && q !== query.value) { tab.value = 'search'; kind.value = 'tracks'; query.value = q; void run(async () => { if (!platforms.value.length) await load(); await search() }) } })
watch([query, kind, tab, trackResults, artistResults, albumResults, boards, lists, listPlatform, listPage, listTotal], () => { discoverState.query = query.value; discoverState.searchType = kind.value; discoverState.tab = tab.value; discoverState.searchResults = { tracks: trackResults.value, artists: artistResults.value, albums: albumResults.value, platforms: selectedPlatforms.value }; discoverState.boards = boards.value; discoverState.playlists = lists.value; discoverState.playlistPlatform = listPlatform.value; discoverState.playlistPage = listPage.value; discoverState.playlistTotal = listTotal.value }, { deep: true })
watch([listMore, sortId, tagId, tagName, categoriesExpanded], () => { discoverState.playlistMore = listMore.value; discoverState.playlistSortId = sortId.value; discoverState.playlistTagId = tagId.value; discoverState.playlistTagName = tagName.value; discoverState.playlistCategoriesExpanded = categoriesExpanded.value })
watch(tagId, () => { if (!tagId.value || !songlistTags.value?.categories.some(group => group.tags.some(tag => tag.id === tagId.value && tag.name === tagName.value))) tagName.value = '' })
onUnmounted(() => { controller?.abort(); listController?.abort(); tagsController?.abort(); clearInterval(cooldownTimer) })
</script>
<template><page-heading title="发现下一首喜欢" description="跨平台搜索、完整榜单与在线歌单，所有结果都来自已启用的平台插件。"><n-button @click="importShow = true">导入歌单</n-button></page-heading><error-notice :error="error" /><n-tabs v-model:value="tab" type="line" animated><n-tab-pane name="search" tab="多平台搜歌"><n-card :bordered="false" class="search-card"><form class="inline-row" @submit.prevent="run(() => search())"><n-select v-model:value="kind" :options="[{ label: '曲目', value: 'tracks' }, { label: '歌手', value: 'artists' }, { label: '专辑', value: 'albums' }]" class="search-kind" :disabled="searching" /><n-input v-model:value="query" placeholder="搜索歌名、歌手或专辑" size="large" clearable><template #prefix><glyph name="search" /></template></n-input><n-button type="primary" attr-type="submit" size="large" :loading="searching || (busy && !resultCount)" :disabled="busy || retrySeconds > 0">{{ retrySeconds ? `${retrySeconds} 秒后重试` : '搜索' }}</n-button><n-button v-if="searching" @click="cancelSearch">停止</n-button></form><n-checkbox-group :value="selectedPlatforms" @update:value="choosePlatforms"><n-space class="platform-selection"><n-checkbox v-for="platform in platforms" :key="platform.id" :value="platform.id" :label="platform.name" /></n-space></n-checkbox-group><p v-if="!platforms.length" class="muted">尚无就绪平台，请联系管理员安装或启用平台插件。</p></n-card><div class="section-toolbar inline-row"><span class="muted">{{ searching ? '结果实时到达中' : '搜索结果' }} · {{ resultCount }} 项</span><span v-if="completed.length" class="muted" role="status">已返回 {{ completed.length - Object.keys(failures).length }} 个平台 · {{ Object.keys(failures).length }} 个平台暂不可用</span><n-button v-if="Object.keys(failures).length" text size="small" :aria-expanded="failureDetails" @click="failureDetails = !failureDetails">{{ failureDetails ? '收起详情' : '展开详情' }}</n-button><n-button v-if="trackResults.length" size="small" @click="run(() => playAll(trackResults))">播放全部</n-button></div><template v-if="failureDetails"><div v-for="(failure, platform) in failures" :key="platform"><small class="muted">{{ platform }} 平台</small><error-notice :error="failure" /></div></template><track-table v-if="kind === 'tracks'" :tracks="trackResults" play-context="single" /><div v-else-if="kind === 'artists'" class="record-grid"><button v-for="artist in artistResults" :key="`${artist.platform}-${artist.id || artist.name}`" class="record-card text-button" @click="openArtist(artist)"><cover :target="{ artist }" :size="96" /><strong>{{ artist.name }}</strong><small class="muted">{{ artist.platform }}</small></button></div><div v-else class="record-grid"><button v-for="album in albumResults" :key="`${album.platform}-${album.id || album.name}`" class="record-card text-button" @click="openAlbum(album)"><cover :target="{ album }" :size="96" /><strong>{{ album.name }}</strong><small class="muted">{{ album.artist }} · {{ album.platform }}</small></button></div><n-empty v-if="kind !== 'tracks' && !resultCount" description="输入关键词，开始发现音乐" class="empty-state" /><n-space v-if="completed.length" justify="end" class="section-toolbar"><n-button :disabled="searchPage <= 1 || busy || retrySeconds > 0" @click="run(() => search(searchPage - 1))">上一页</n-button><span class="muted">第 {{ searchPage }} 页</span><n-button :disabled="busy || retrySeconds > 0" @click="run(() => search(searchPage + 1))">搜索下一页</n-button></n-space></n-tab-pane><n-tab-pane name="boards" tab="榜单"><n-space justify="space-between" class="section-toolbar"><span class="muted">仅展示管理员开放的榜单；打开后读取整榜。</span><n-button :loading="busy" @click="run(async () => { boards = (await api<{ items: Board[] }>('/catalog/boards', { method: 'POST' })).items })">刷新榜单</n-button></n-space><n-spin :show="busy"><div class="board-grid"><button v-for="board in boards" :key="board.id" class="board-card text-button" @click="run(() => openBoard(board))"><cover :target="{ boardId: board.id }" :size="72" /><div><small class="eyebrow">{{ board.platform }}</small><h3>{{ board.name }}</h3><span class="muted">{{ board.updatedAt === 0 ? '待加载' : `${board.trackCount} 首` }}</span></div></button></div><n-empty v-if="!boards.length" description="暂无可见榜单" class="empty-state" /></n-spin></n-tab-pane><n-tab-pane name="songlists" tab="歌单广场"><div class="inline-row section-toolbar songlist-toolbar"><n-select v-model:value="listPlatform" aria-label="歌单平台" :options="platforms.map(platform => ({ label: platform.name, value: platform.id }))" style="width: 180px" /><n-button :aria-expanded="advancedFilters" @click="advancedFilters = !advancedFilters">高级筛选（手动 ID）</n-button><n-button type="primary" :loading="listLoading" :disabled="listLoading" @click="browseLists()">浏览</n-button></div><div v-if="songlistTags?.sorts.length" class="songlist-filter-row" role="group" aria-label="歌单排序"><span class="songlist-filter-label">排序</span><button class="filter-pill" :class="{ selected: !sortId }" :aria-pressed="!sortId" @click="chooseSort('')">默认</button><button v-for="sort in songlistTags.sorts" :key="sort.id" class="filter-pill" :class="{ selected: sortId === sort.id }" :aria-pressed="sortId === sort.id" @click="chooseSort(sort.id)">{{ sort.name }}</button></div><div v-if="hasTagFilters" class="songlist-filters"><div class="songlist-filter-row" role="group" aria-label="歌单标签"><span class="songlist-filter-label">标签</span><button class="filter-pill" :class="{ selected: !tagId }" :aria-pressed="!tagId" @click="chooseTag(null)">全部</button><button v-for="tag in songlistTags?.hotTags" :key="tag.id" class="filter-pill" :class="{ selected: tagId === tag.id }" :aria-pressed="tagId === tag.id" @click="chooseTag(tag)">{{ tag.name }}</button><button v-if="selectedOutsideHotTags" class="filter-pill selected" :aria-label="`清除标签：${selectedTagName}`" @click="chooseTag(null)">{{ selectedTagName }} <span aria-hidden="true">×</span></button><button v-if="songlistTags?.categories.length" class="filter-pill category-toggle" :aria-expanded="categoriesExpanded" aria-controls="songlist-categories" @click="categoriesExpanded = !categoriesExpanded">全部分类 <span aria-hidden="true">{{ categoriesExpanded ? '▴' : '▾' }}</span></button></div><div v-if="categoriesExpanded && songlistTags?.categories.length" id="songlist-categories" class="songlist-categories"><section v-for="group in songlistTags.categories" :key="group.name" class="songlist-category"><h3>{{ group.name }}</h3><div class="songlist-category-tags"><button v-for="tag in group.tags" :key="tag.id" class="filter-pill" :class="{ selected: tagId === tag.id }" :aria-pressed="tagId === tag.id" @click="chooseTag(tag)">{{ tag.name }}</button></div></section></div></div><div v-if="advancedFilters" class="inline-row section-toolbar songlist-toolbar"><n-input v-model:value="sortId" aria-label="排序 ID" placeholder="排序 ID（可选）" /><n-input v-model:value="tagId" aria-label="标签 ID" placeholder="标签 ID（可选）" /></div><error-notice :error="listError" /><n-spin :show="listLoading"><div class="record-grid"><button v-for="list in lists" :key="list.id" class="record-card text-button" @click="openList(list)"><span class="online-record-icon"><glyph name="playlist" :size="38" /></span><strong>{{ list.name }}</strong><small class="muted">{{ list.author || '在线歌单' }}<span v-if="list.playCount !== null"> · {{ list.playCount }} 次播放</span></small></button></div><n-empty v-if="!lists.length && !listLoading" description="选择平台并浏览在线歌单" class="empty-state" /></n-spin><n-space justify="end" class="section-toolbar"><span class="muted">第 {{ listPage }} 页<span v-if="listTotal !== null"> · 共 {{ listTotal }} 个在线歌单</span></span><n-button :disabled="listPage <= 1 || listLoading" @click="browseLists(listPage - 1)">上一页</n-button><n-button :disabled="!listMore || listLoading" @click="browseLists(listPage + 1)">下一页</n-button></n-space></n-tab-pane></n-tabs><import-modal v-model:show="importShow" /></template>
