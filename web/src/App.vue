<script setup lang="ts">
import { computed, h, onUnmounted, ref, watch } from 'vue'
import { RouterView, useRoute, useRouter } from 'vue-router'
import { NAlert, NAvatar, NButton, NConfigProvider, NDrawer, NDrawerContent, NDropdown, NMenu, NModal, NSpace, NSwitch, NTag, darkTheme, dateZhCN, zhCN, type MenuOption } from 'naive-ui'
import { api } from './api'
import { auth, clearSession, refreshSession } from './state/auth'
import { flash, notify, useTask } from './state/tasks'
import { restoreQueue, player, togglePlay, nextTrack, setMuted, nowPlayingOpen } from './state/player'
import Glyph from './components/Glyph.vue'
import PlayerBar from './components/PlayerBar.vue'
import CatalogDrawer from './components/CatalogDrawer.vue'
import CommandPalette from './components/CommandPalette.vue'
const route = useRoute(); const router = useRouter()
const { run } = useTask()
const theme = ref(localStorage.getItem('lxsc_theme') || (window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'))
const collapsed = ref(false)
const mobileMenu = ref(false)
const commandOpen = ref(false)
const shortcutsOpen = ref(false)
const isLogin = computed(() => route.path === '/login')
const dark = computed(() => theme.value === 'dark')
function toggleTheme(): void { theme.value = dark.value ? 'light' : 'dark' }
window.addEventListener('lxsc:toggle-theme', toggleTheme)
watch(theme, value => {
  localStorage.setItem('lxsc_theme', value); document.documentElement.dataset.theme = value
  document.querySelectorAll('meta[name="theme-color"]').forEach(meta => meta.setAttribute('content', value === 'dark' ? '#13151e' : '#f6f7fa'))
}, { immediate: true })
const overrides = computed(() => ({ common: { primaryColor: dark.value ? '#9ea9ff' : '#5264d8', primaryColorHover: dark.value ? '#b7beff' : '#687ae8', primaryColorPressed: dark.value ? '#8996f5' : '#4052c5', primaryColorSuppl: '#5264d8', borderRadius: '10px', fontFamily: 'system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif' } }))
const icon = (name: string) => () => h(Glyph, { name })
const navigation = computed<MenuOption[]>(() => [
  { label: '发现与搜歌', key: '/discover', icon: icon('discover') }, { label: '我的歌单', key: '/playlists', icon: icon('playlist') },
  { label: '收藏与历史', key: '/collection', icon: icon('heart') }, { label: '听歌与诊断', key: '/stats', icon: icon('chart') },
  { label: '个人账户', key: '/account', icon: icon('user') },
  ...(!auth.user?.isAdmin ? [{ label: '客户端', key: '/clients', icon: icon('client') }] : []),
  ...(auth.user?.isAdmin ? [{ type: 'divider', key: 'admin-divider' }, { label: '管理概览', key: '/admin/overview', icon: icon('overview') }, { label: '音源', key: '/admin/sources', icon: icon('source') }, { label: '客户端', key: '/admin/clients', icon: icon('client') }, { label: '用户管理', key: '/admin/users', icon: icon('user') }, { label: '备份与恢复', key: '/admin/backups', icon: icon('refresh') }, { label: '系统设置', key: '/admin/settings', icon: icon('settings') }] : []),
])
const activeNav = computed(() => {
  if (route.path.startsWith('/playlists/')) return '/playlists'
  if (route.path === '/admin/sources' || route.path.startsWith('/admin/sources/')) return '/admin/sources'
  if (route.path === '/admin/clients' || route.path.startsWith('/admin/clients/')) return '/admin/clients'
  return route.path
})
function navigate(key: string): void { mobileMenu.value = false; void router.push(key) }
async function accountAction(key: string | number): Promise<void> {
  if (key === 'logout') { await api('/auth/logout', { method: 'POST' }); clearSession(); await router.push('/login') }
  else await router.push(`/account#${String(key)}`)
}
watch(() => auth.user?.id, id => { if (id) void restoreQueue().catch(error => notify(error.message || '队列读取失败', 'error')) })
function globalKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (!auth.user || isLogin.value) return
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') { event.preventDefault(); commandOpen.value = !commandOpen.value; return }
  if (!player.shortcutsEnabled || commandOpen.value || shortcutsOpen.value || document.querySelector('.n-modal-mask')) return
  const target = event.target
  if (target instanceof HTMLElement && (['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName) || target.isContentEditable || target.closest('[contenteditable="true"]'))) return
  const plain = !event.ctrlKey && !event.metaKey && !event.altKey
  if (plain && event.code === 'Space') { event.preventDefault(); togglePlay() }
  else if (!event.ctrlKey && !event.metaKey && !event.altKey && ((event.shiftKey && event.key === 'ArrowRight') || (!event.shiftKey && event.key === ']'))) { event.preventDefault(); void nextTrack(1) }
  else if (!event.ctrlKey && !event.metaKey && !event.altKey && ((event.shiftKey && event.key === 'ArrowLeft') || (!event.shiftKey && event.key === '['))) { event.preventDefault(); void nextTrack(-1) }
  else if (plain && event.key.toLowerCase() === 'm') setMuted(!player.muted)
  else if (plain && event.key.toLowerCase() === 'l') nowPlayingOpen.value = !nowPlayingOpen.value
  else if (!event.ctrlKey && !event.metaKey && !event.altKey && event.key === '?') shortcutsOpen.value = true
}
window.addEventListener('keydown', globalKeydown)
// 定期刷新角色与默认音质；权限变动仍由后端逐请求校验。
const sessionTimer = setInterval(() => { if (auth.user && !auth.backupRestoring) void refreshSession().catch(() => undefined) }, 60000)
onUnmounted(() => { clearInterval(sessionTimer); window.removeEventListener('keydown', globalKeydown); window.removeEventListener('lxsc:toggle-theme', toggleTheme) })
</script>
<template><n-config-provider :theme="dark ? darkTheme : null" :theme-overrides="overrides" :locale="zhCN" :date-locale="dateZhCN">
  <div v-if="isLogin" class="login-shell"><router-view :key="route.path" /></div>
  <div v-else-if="auth.user" class="app-shell" :class="{ collapsed }">
    <aside class="sidebar"><button class="brand text-button" aria-label="回到发现" @click="navigate('/discover')"><glyph name="music" :size="28" /><span v-if="!collapsed">lxsc <small>音乐空间</small></span></button><n-menu :value="activeNav" :options="navigation" :collapsed="collapsed" :collapsed-width="76" :collapsed-icon-size="22" @update:value="navigate" /><div class="sidebar-footer"><n-button text :aria-label="collapsed ? '展开导航栏' : '折叠导航栏'" @click="collapsed = !collapsed"><glyph name="menu" /><span v-if="!collapsed">折叠导航</span></n-button></div></aside>
    <div class="main-shell"><header class="topbar"><n-button text class="mobile-toggle" aria-label="打开导航菜单" @click="mobileMenu = true"><glyph name="menu" /></n-button><span class="breadcrumb">音乐空间 <span>/</span> {{ route.meta.title }}</span><n-space align="center" :size="16"><n-button class="command-trigger" @click="commandOpen = true">搜曲 / 跳转… <kbd>⌘K</kbd></n-button><n-button text :aria-label="dark ? '切换浅色主题' : '切换深色主题'" @click="toggleTheme"><glyph :name="dark ? 'sun' : 'moon'" /></n-button><n-tag v-if="auth.user.isAdmin" size="small" :bordered="false" class="admin-badge">管理员</n-tag><n-dropdown trigger="click" :options="[{ label: '默认音质', key: 'quality' }, { label: '修改口令', key: 'password' }, { label: 'API key', key: 'keys' }, { type: 'divider', key: 'divider' }, { label: '登出', key: 'logout' }]" @select="key => run(() => accountAction(key))"><button class="account-button text-button"><n-avatar round :size="30">{{ auth.user.name.slice(0, 1).toUpperCase() }}</n-avatar><span>{{ auth.user.name }}</span></button></n-dropdown></n-space></header><main class="page-content"><n-alert v-if="flash.text" :type="flash.type" :bordered="false" class="flash-notice" role="status">{{ flash.text }}</n-alert><router-view :key="route.path" /></main></div>
    <player-bar /><catalog-drawer /><command-palette v-model:show="commandOpen" @open-shortcuts="shortcutsOpen = true" /><n-modal v-model:show="shortcutsOpen" preset="card" title="键盘快捷键" class="shortcuts-modal"><ul><li><kbd>⌘ / Ctrl + K</kbd> 打开命令面板</li><li><kbd>Space</kbd> 播放 / 暂停</li><li><kbd>Shift + ← / →</kbd> 上一首 / 下一首</li><li><kbd>[ / ]</kbd> 上一首 / 下一首</li><li><kbd>M</kbd> 静音切换</li><li><kbd>L</kbd> 沉浸播放页</li><li><kbd>?</kbd> 打开本说明</li></ul><label class="inline-row"><span>启用全局播放快捷键</span><n-switch v-model:value="player.shortcutsEnabled" /></label></n-modal>
    <n-drawer v-model:show="mobileMenu" placement="left" :width="280"><n-drawer-content title="lxsc 音乐空间" closable><n-menu :value="activeNav" :options="navigation" @update:value="navigate" /></n-drawer-content></n-drawer>
  </div><div v-else class="boot-state">正在连接音乐空间…</div>
</n-config-provider></template>
