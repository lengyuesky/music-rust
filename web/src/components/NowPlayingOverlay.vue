<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { api } from '../api'
import type { Lyrics } from '../types'
import { nowPlayingOpen, player, seek, setSleepTimer, togglePlay } from '../state/player'
import { activeLyric, combineLyrics } from '../utils/lrc'
import { coverUrl } from '../utils/urls'
import Cover from './Cover.vue'
const lyrics = ref<Lyrics | null>(null)
const offset = ref(0)
const root = ref<HTMLElement | null>(null)
const lines = computed(() => lyrics.value ? combineLyrics(lyrics.value) : [])
const active = computed(() => activeLyric(lines.value, player.position * 1000 + offset.value))
let controller: AbortController | null = null
watch(() => player.current?.id, async id => { offset.value = 0; controller?.abort(); lyrics.value = null; if (!id) return; const current = new AbortController(); controller = current; try { lyrics.value = await api<Lyrics>('/catalog/lyric', { method: 'POST', body: { trackId: id }, signal: current.signal }) } catch { /* 无歌词时保留空状态。 */ } })
watch(active, async value => { const element = root.value?.querySelector(`[data-line="${value}"]`) as HTMLElement | null; const container = root.value; if (!element || !container) return; const top = element.offsetTop; const bottom = top + element.offsetHeight; if (top < container.scrollTop + 48 || bottom > container.scrollTop + container.clientHeight - 48) element.scrollIntoView({ block: 'center', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' }) })
function close(): void { nowPlayingOpen.value = false }
function changeSleepTimer(event: Event): void { const value = (event.target as HTMLSelectElement).value; setSleepTimer(value === 'off' || value === 'track' ? value : Number(value) as 15 | 30 | 60) }
function adjustOffset(amount: number): void { offset.value += amount }
function resetOffset(): void { offset.value = 0 }
const offsetLabel = computed(() => `${offset.value > 0 ? '+' : ''}${(offset.value / 1000).toFixed(1)}s`)
function escape(event: KeyboardEvent): void { if (event.key === 'Escape' && nowPlayingOpen.value) close() }
onMounted(() => window.addEventListener('keydown', escape)); onUnmounted(() => { window.removeEventListener('keydown', escape); controller?.abort() })
const background = computed(() => player.current ? `url("${coverUrl({ trackId: player.current.id }, 300)}")` : '')
</script>
<template><Teleport to="body"><section v-if="nowPlayingOpen" class="now-playing-overlay" role="dialog" aria-modal="true" aria-label="正在播放" :style="{ '--now-playing-cover': background }"><header><button @click="close">收起</button><span>{{ player.contextLabel || '正在播放' }}</span><select :value="player.sleepTimerMode === 'timed' ? player.sleepRemainingSec / 60 : player.sleepTimerMode" aria-label="睡眠定时器" @change="changeSleepTimer"><option value="off">关闭定时</option><option value="track">播完本曲</option><option value="15">15 分钟</option><option value="30">30 分钟</option><option value="60">60 分钟</option></select><button @click="player.queueOpen = true; close()">打开队列</button></header><main><section class="now-playing-detail"><Cover :target="player.current ? { trackId: player.current.id } : null" :size="280" /><h1>{{ player.current?.name || '尚未播放' }}</h1><p>{{ player.current?.artists.map(a => a.name).join(' / ') }}</p><button @click="togglePlay()">{{ player.playing ? '暂停' : '播放' }}</button></section><section ref="root" class="now-playing-lyrics"><div class="lyrics-toolbar" aria-label="歌词设置"><div class="lyrics-offset" aria-label="歌词时间偏移"><button type="button" aria-label="歌词提前 0.5 秒" @click="adjustOffset(-500)">−0.5s</button><button type="button" class="lyrics-offset-value" :aria-label="`当前歌词偏移 ${offsetLabel}，点击归零`" @click="resetOffset">{{ offsetLabel }}</button><button type="button" aria-label="歌词延后 0.5 秒" @click="adjustOffset(500)">+0.5s</button></div><button type="button" class="lyrics-toggle" :aria-pressed="player.showTranslatedLyrics" @click="player.showTranslatedLyrics = !player.showTranslatedLyrics">译文 {{ player.showTranslatedLyrics ? '开' : '关' }}</button><button type="button" class="lyrics-toggle" :aria-pressed="player.showRomanizedLyrics" @click="player.showRomanizedLyrics = !player.showRomanizedLyrics">罗马音 {{ player.showRomanizedLyrics ? '开' : '关' }}</button></div><button v-for="(line, index) in lines" :key="`${line.at}-${index}`" :data-line="index" :class="{ active: active === index }" @click="seek(Math.max(0, (line.at - offset) / 1000))"><strong>{{ line.text }}</strong><span v-if="player.showTranslatedLyrics && line.translation">{{ line.translation }}</span><small v-if="player.showRomanizedLyrics && line.romanization">{{ line.romanization }}</small></button><p v-if="!lines.length">暂时没有可用歌词</p></section></main></section></Teleport></template>
