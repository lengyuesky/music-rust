<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { NInput, NModal } from 'naive-ui'
import { allPages } from '../api'
import type { Playlist } from '../types'
import { auth, onSessionReset } from '../state/auth'
import { nowPlayingOpen } from '../state/player'

const props = defineProps<{ show: boolean }>()
const emit = defineEmits<{ 'update:show': [value: boolean]; openShortcuts: [] }>()
const router = useRouter()
const keyword = ref('')
const input = ref<{ focus: () => void } | null>(null)
const playlists = ref<Playlist[]>([])
const playlistsLoaded = ref(false)
const activeIndex = ref(0)
interface Action { label: string; hint?: string; path?: string; action?: () => void; group: string }
const actions = computed<Action[]>(() => {
  const q = keyword.value.trim().toLocaleLowerCase()
  const result: Action[] = []
  if (q) result.push({ group: '搜曲动作', label: `全平台搜索「${keyword.value.trim()}」`, action: () => { void router.push({ path: '/discover', query: { q: keyword.value.trim() } }) } })
  result.push(...playlists.value.filter(item => !q || item.name.toLocaleLowerCase().includes(q)).map(item => ({ group: '我的歌单', label: item.name, hint: '打开歌单', path: `/playlists/${encodeURIComponent(item.id)}` })))
  const pages: Action[] = [
    { group: '常用页面与快捷动作', label: '发现与搜歌', path: '/discover' }, { group: '常用页面与快捷动作', label: '我的歌单', path: '/playlists' },
    { group: '常用页面与快捷动作', label: '收藏与历史', path: '/collection' }, { group: '常用页面与快捷动作', label: '听歌与诊断', path: '/stats' },
    { group: '常用页面与快捷动作', label: '个人账户', path: '/account' }, { group: '常用页面与快捷动作', label: auth.user?.isAdmin ? '客户端接入' : '客户端接入', path: auth.user?.isAdmin ? '/admin/clients' : '/clients' },
    { group: '常用页面与快捷动作', label: '切换深色/浅色主题', action: () => window.dispatchEvent(new Event('lxsc:toggle-theme')) },
    { group: '常用页面与快捷动作', label: '打开沉浸播放页', action: () => { nowPlayingOpen.value = true } },
    { group: '常用页面与快捷动作', label: '查看键盘快捷键', action: () => emit('openShortcuts') },
  ]
  if (auth.user?.isAdmin) pages.push(...[
    ['/playlists?scope=all', '全部用户歌单'], ['/admin/overview', '管理概览'], ['/admin/sources', '音源管理'], ['/admin/clients', '客户端管理'], ['/admin/users', '用户管理'], ['/admin/backups', '备份与恢复'], ['/admin/settings', '系统设置'],
  ].map(([path, label]) => ({ group: '管理页面', path: path!, label: label! })))
  result.push(...pages.filter(item => !q || item.label.toLocaleLowerCase().includes(q)))
  return result
})
const groups = computed(() => [...new Set(actions.value.map(item => item.group))])
let playlistLoadGeneration = 0
function resetPlaylists(): void {
  playlistLoadGeneration++
  playlists.value = []
  playlistsLoaded.value = false
  emit('update:show', false)
}
onSessionReset(resetPlaylists)
watch(() => auth.user?.id, () => resetPlaylists())
watch(() => props.show, async show => {
  if (!show) return
  activeIndex.value = 0
  await nextTick(); input.value?.focus()
  if (auth.user && !playlistsLoaded.value) {
    const userId = auth.user.id
    const token = ++playlistLoadGeneration
    playlistsLoaded.value = true
    try {
      const loaded = await allPages<Playlist>('/library/playlists')
      if (token === playlistLoadGeneration && auth.user?.id === userId) playlists.value = loaded
    } catch {
      if (token === playlistLoadGeneration && auth.user?.id === userId) playlists.value = []
    }
  }
})
watch(keyword, () => { activeIndex.value = 0 })
function close(): void { emit('update:show', false) }
function run(item: Action): void { close(); if (item.action) item.action(); else if (item.path) void router.push(item.path) }
function keydown(event: KeyboardEvent): void {
  if (event.key === 'ArrowDown') { event.preventDefault(); activeIndex.value = (activeIndex.value + 1) % Math.max(1, actions.value.length) }
  else if (event.key === 'ArrowUp') { event.preventDefault(); activeIndex.value = (activeIndex.value - 1 + actions.value.length) % Math.max(1, actions.value.length) }
  else if (event.key === 'Enter') { event.preventDefault(); const item = actions.value[activeIndex.value]; if (item) run(item) }
}
</script>
<template><n-modal :show="show" preset="card" title="搜曲 / 跳转" class="command-palette" :mask-closable="true" @update:show="value => emit('update:show', value)"><n-input ref="input" v-model:value="keyword" autofocus placeholder="搜索歌曲、歌单或页面…" @keydown="keydown" /><div class="command-results"><template v-for="group in groups" :key="group"><h3>{{ group }}</h3><button v-for="item in actions.filter(action => action.group === group)" :key="item.label" class="command-item" :class="{ active: actions.indexOf(item) === activeIndex }" @mouseenter="activeIndex = actions.indexOf(item)" @click="run(item)"><span>{{ item.label }}</span><small>{{ item.hint || item.path || '执行' }}</small></button></template><p v-if="!actions.length" class="muted">没有匹配结果</p></div></n-modal></template>
