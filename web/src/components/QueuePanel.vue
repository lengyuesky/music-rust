<script setup lang="ts">
import { ref, computed } from 'vue'
import { NButton, NEmpty, NInput, NModal, NSelect, NSlider, NSpace } from 'naive-ui'
import type { Quality } from '../types'
import { api } from '../api'
import { clearQueue, playQueueIndex, player, removeQueue, reorderQueue, setMuted, setQuality, setVolume } from '../state/player'
import { useTask } from '../state/tasks'
import { artists, qualityOptions } from '../utils/format'
import Cover from './Cover.vue'
import Glyph from './Glyph.vue'
import ErrorNotice from './ErrorNotice.vue'
const { run, busy, error } = useTask()
const filter = ref('')
const saveOpen = ref(false)
const playlistName = ref('')
const dragged = ref<number | null>(null)
const list = ref<HTMLOListElement | null>(null)
const visible = computed(() => player.trackIds.map((id, index) => ({ id, index, track: player.tracks.get(id) })).filter(item => !filter.value.trim() || `${item.track?.name || item.id} ${item.track ? artists(item.track) : ''}`.toLocaleLowerCase().includes(filter.value.trim().toLocaleLowerCase())))
async function saveAsPlaylist(): Promise<void> { const name = playlistName.value.trim(); if (!name) throw new Error('请填写歌单名称'); await api('/library/playlists', { method: 'POST', body: { name, trackIds: [...player.trackIds] } }); saveOpen.value = false; playlistName.value = '' }
async function locateCurrent(): Promise<void> { const item = list.value?.querySelector(`[data-queue-index="${player.index}"]`); item?.scrollIntoView({ behavior: 'smooth', block: 'center' }) }
function drop(to: number): void { if (dragged.value !== null) void run(() => reorderQueue(dragged.value!, to)); dragged.value = null }
</script>
<template><error-notice :error="error" /><div class="queue-tools"><n-input v-model:value="filter" clearable placeholder="筛选队列歌曲 / 歌手" /><n-button size="small" :disabled="player.index < 0" @click="locateCurrent">定位当前</n-button><n-button size="small" :disabled="!player.trackIds.length" @click="saveOpen = true">存为新歌单</n-button><n-button size="small" :disabled="!player.trackIds.length || busy" @click="run(clearQueue, '已清空队列')">清空队列</n-button></div><label class="inline-row section-toolbar queue-audio-control"><span class="muted">播放音质</span><n-select :value="player.quality" :options="[{ label: '默认音质', value: '' }, ...qualityOptions]" :disabled="busy" style="max-width: 200px" @update:value="value => run(() => setQuality(value as Quality | ''))" /></label><div class="inline-row section-toolbar queue-audio-control"><span class="muted">播放音量</span><n-slider :value="player.volume" :min="0" :max="1" :step="0.01" :tooltip="false" aria-label="播放音量" style="max-width: 200px; flex: 1" @update:value="setVolume" /><n-button size="small" :aria-label="player.muted ? '取消静音' : '静音'" @click="setMuted(!player.muted)">{{ player.muted ? '取消静音' : '静音' }}</n-button></div><n-empty v-if="!player.trackIds.length" description="队列为空，发现一些好音乐吧" class="empty-state" /><ol v-if="visible.length" ref="list" class="queue-list"><li v-for="item in visible" :key="`${item.id}-${item.index}`" :data-queue-index="item.index" :draggable="!filter.trim()" :class="{ selected: player.index === item.index, 'dragging': dragged === item.index }" @dragstart="dragged = item.index" @dragover.prevent @drop.prevent="drop(item.index)" @dragend="dragged = null"><button class="queue-track text-button" @click="run(() => playQueueIndex(item.index))"><cover :target="{ trackId: item.id }" :size="40" /><span><strong>{{ item.track?.name || item.id }}</strong><small class="muted">{{ item.track ? artists(item.track) : '曲目元数据待读取' }}</small></span></button><n-button text :disabled="busy" aria-label="从队列移除" @click="run(() => removeQueue(item.index))"><glyph name="close" :size="16" /></n-button></li></ol><n-empty v-else description="没有匹配的队列曲目" class="empty-state" /><n-modal v-model:show="saveOpen" preset="card" title="存为新歌单" class="form-modal"><n-input v-model:value="playlistName" placeholder="歌单名称" maxlength="100" /><template #footer><n-space justify="end"><n-button @click="saveOpen = false">取消</n-button><n-button type="primary" :loading="busy" @click="run(saveAsPlaylist, '队列已保存为歌单')">保存</n-button></n-space></template></n-modal></template>
