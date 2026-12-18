<script setup lang="ts">
import { computed, nextTick, onMounted, ref, shallowRef, watch } from 'vue'
import { NButton, NDrawer, NDrawerContent, NEmpty, NSelect, NSlider, NSpace, NSpin, NTooltip } from 'naive-ui'
import { api, asApiError } from '../api'
import type { Lyrics, Quality } from '../types'
import { dismissQueueReplace, dismissQueueSyncNotice, nextTrack, nowPlayingOpen, playbackError, player, queueReplacedNotice, queueSyncNotice, reportError, restoreQueue, seek, setMuted, setQuality, setVolume, togglePlay, undoQueueReplace } from '../state/player'
import { useDrawerWidth, useTask } from '../state/tasks'
import { activeLyric, combineLyrics } from '../utils/lrc'
import { libraryMeta, loadLibraryMeta, toggleTrackStar } from '../state/library'
import { openArtist } from '../state/catalog'
import { artistRef, duration, qualityOptions } from '../utils/format'
import Cover from './Cover.vue'
import Glyph from './Glyph.vue'
import ErrorNotice from './ErrorNotice.vue'
import QueuePanel from './QueuePanel.vue'
import NowPlayingOverlay from './NowPlayingOverlay.vue'
const { run, error } = useTask()
onMounted(() => { void loadLibraryMeta().catch(() => undefined) })
const queueWidth = useDrawerWidth(420)
const lyricsWidth = useDrawerWidth(520)
const lyrics = ref<Lyrics | null>(null)
const lyricLoading = ref(false)
const lyricError = shallowRef<Error | null>(null)
const lyricRoot = ref<HTMLElement | null>(null)
const lines = computed(() => lyrics.value ? combineLyrics(lyrics.value) : [])
const active = computed(() => activeLyric(lines.value, player.position * 1000))
const hiddenError = ref(false)
watch([playbackError, error, reportError], () => { hiddenError.value = false })
let controller: AbortController | null = null
watch([() => player.lyricsOpen, () => player.current?.id], async ([show, id]) => {
  controller?.abort(); lyrics.value = null; lyricError.value = null; lyricLoading.value = false
  if (!show || !id) return
  const current = new AbortController(); controller = current; lyricLoading.value = true
  try { const response = await api<Lyrics>('/catalog/lyric', { method: 'POST', body: { trackId: id }, signal: current.signal }); if (!current.signal.aborted && controller === current) lyrics.value = response }
  catch (cause) { if (!current.signal.aborted) lyricError.value = asApiError(cause) }
  finally { if (controller === current) lyricLoading.value = false }
})
watch(active, async index => { await nextTick(); lyricRoot.value?.querySelector(`[data-line="${index}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' }) })
function mode(): void { player.mode = player.mode === 'order' ? 'repeat' : player.mode === 'repeat' ? 'shuffle' : 'order' }
function quality(value: string): void { void run(() => setQuality(value as Quality | '')) }
async function control(action: () => Promise<void>): Promise<void> {
  error.value = null
  try { await action() } catch (cause) { const failure = asApiError(cause); if (failure.code !== 'cancelled') error.value = failure }
}
const playerError = computed(() => playbackError.value || error.value || reportError.value)
const modeName = computed(() => ({ order: '顺序播放', repeat: '单曲循环', shuffle: '随机播放' })[player.mode])
</script>
<template>
  <section class="player-bar" aria-label="网页播放器">
    <div class="player-track"><n-button text aria-label="打开沉浸播放页" :disabled="!player.current" @click="nowPlayingOpen = true"><cover :target="player.current ? { trackId: player.current.id } : null" :size="48" /></n-button><div class="track-text"><strong>{{ player.current?.name || '还没有开始播放' }}</strong><small class="muted"><template v-if="player.current"><button v-for="(artist, index) in player.current.artists" :key="index" class="text-button muted" @click="openArtist(artistRef(player.current!, index))">{{ index ? ' / ' : '' }}{{ artist.name }}</button></template><span v-else>从发现或歌单选择一首曲目</span></small></div><n-button v-if="player.current" text :type="libraryMeta.stars.has(player.current.id) ? 'primary' : 'default'" aria-label="收藏当前曲目" @click="run(() => toggleTrackStar(player.current!))"><glyph name="heart" :size="18" /></n-button></div>
    <div class="player-center"><div class="player-controls"><n-tooltip><template #trigger><n-button text :aria-label="modeName" @click="mode"><glyph :name="player.mode" :size="18" /></n-button></template>{{ modeName }}</n-tooltip><n-button text aria-label="上一首" :disabled="!player.trackIds.length" @click="control(() => nextTrack(-1))"><glyph name="prev" /></n-button><n-button circle type="primary" :aria-label="player.playing || player.loading ? '暂停' : '播放'" :disabled="!player.current && !player.trackIds.length" @click="control(togglePlay)"><n-spin v-if="player.loading" :size="18" /><glyph v-else :name="player.playing ? 'pause' : 'play'" /><span v-if="player.loading" class="sr-only" role="status">音频加载中，可以暂停</span></n-button><n-button text aria-label="下一首" :disabled="!player.trackIds.length" @click="control(() => nextTrack())"><glyph name="next" /></n-button><n-button text aria-label="打开沉浸播放页" :disabled="!player.current" @click="nowPlayingOpen = true"><glyph name="lyrics" :size="18" /></n-button></div><div class="player-progress"><span>{{ duration(player.position * 1000) }}</span><n-slider :value="player.position" :max="Math.max(1, player.duration)" :step="1" :tooltip="false" :disabled="!player.current" aria-label="播放进度" @update:value="seek" /><span>{{ duration(player.duration * 1000) }}</span></div></div>
    <div class="player-tools"><n-select :value="player.quality" :options="[{ label: '默认音质', value: '' }, ...qualityOptions]" size="small" class="quality-select" @update:value="quality" /><n-button text :aria-label="player.muted ? '取消静音' : '静音'" @click="setMuted(!player.muted)"><glyph :name="player.muted ? 'mute' : 'volume'" :size="18" /></n-button><n-slider :value="player.volume" :min="0" :max="1" :step="0.01" :tooltip="false" class="volume-slider" aria-label="音量" @update:value="setVolume" /><n-button text aria-label="播放队列" @click="player.queueOpen = true"><span class="queue-button-icon"><glyph name="queue" /><small>{{ player.trackIds.length }}</small></span></n-button></div>
  </section>
  <div v-if="playerError && !hiddenError" class="player-error"><error-notice :error="playerError" /><n-space><n-button size="tiny" @click="hiddenError = true">关闭</n-button><n-button v-if="playbackError && player.quality !== '128k'" size="tiny" type="primary" @click="quality('128k')">切换 128k 重播</n-button></n-space></div>
  <div v-if="queueReplacedNotice" class="queue-replaced-notice" role="status"><span>已切换到「{{ queueReplacedNotice.label }}」播放列表（{{ queueReplacedNotice.count }} 首）</span><n-button size="small" @click="control(undoQueueReplace)">撤销恢复原队列</n-button><n-button text aria-label="关闭队列替换提示" @click="dismissQueueReplace()"><glyph name="close" :size="16" /></n-button></div>
  <div v-if="queueSyncNotice" class="queue-sync-notice" role="status"><span>播放队列已在其他窗口更新，本次进度未覆盖</span><n-button size="small" @click="control(restoreQueue)">同步最新队列</n-button><n-button text aria-label="关闭队列同步提示" @click="dismissQueueSyncNotice()"><glyph name="close" :size="16" /></n-button></div>
  <n-drawer v-model:show="player.queueOpen" :width="queueWidth"><n-drawer-content title="播放队列" closable><queue-panel /></n-drawer-content></n-drawer>
  <now-playing-overlay />
  <n-drawer v-model:show="player.lyricsOpen" :width="lyricsWidth"><n-drawer-content :title="player.current?.name || '歌词'" closable><error-notice :error="lyricError" /><n-spin :show="lyricLoading"><div ref="lyricRoot" class="lyrics-scroll"><template v-if="lines.length"><button v-for="(line, index) in lines" :key="`${line.at}-${index}`" :data-line="index" class="lyric-line text-button" :class="{ active: index === active }" @click="seek(line.at / 1000)"><strong>{{ line.text }}</strong><span v-if="line.translation">{{ line.translation }}</span><small v-if="line.romanization">{{ line.romanization }}</small></button></template><pre v-else-if="lyrics?.lyric || lyrics?.lxlyric" class="plain-lyrics">{{ lyrics.lyric || lyrics.lxlyric }}</pre><n-empty v-else-if="!lyricLoading" description="暂时没有可用歌词" /></div></n-spin></n-drawer-content></n-drawer>
</template>
