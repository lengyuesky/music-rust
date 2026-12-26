import { createRouter, createWebHistory } from 'vue-router'
import { asApiError, setUnauthorizedHandler } from './api'
import { auth, clearSession, ensureSession, services, sessionError } from './state/auth'
import { returnTarget } from './utils/urls'

export const router = createRouter({
  history: createWebHistory('/web/'),
  routes: [
    { path: '/', redirect: '/discover' },
    { path: '/login', component: () => import('./pages/Login.vue'), meta: { title: '登录', public: true } },
    { path: '/onboarding', component: () => import('./pages/Onboarding.vue'), meta: { title: '首次引导', admin: true } },
    { path: '/discover', component: () => import('./pages/Discover.vue'), meta: { title: '发现与搜歌' } },
    { path: '/playlists', component: () => import('./pages/Playlists.vue'), meta: { title: '我的歌单' } },
    { path: '/playlists/:id', component: () => import('./pages/PlaylistDetail.vue'), meta: { title: '歌单详情' } },
    { path: '/collection', component: () => import('./pages/Collection.vue'), meta: { title: '收藏与历史' } },
    { path: '/stats', component: () => import('./pages/Stats.vue'), meta: { title: '听歌与诊断' } },
    { path: '/account', component: () => import('./pages/Account.vue'), meta: { title: '个人账户' } },
    { path: '/clients', component: () => import('./pages/ClientAccess.vue'), meta: { title: '客户端接入' } },
    { path: '/admin/overview', component: () => import('./pages/AdminOverview.vue'), meta: { title: '管理概览', admin: true } },
    { path: '/admin/plugins', redirect: '/admin/sources' },
    { path: '/admin/sources', component: () => import('./pages/Sources.vue'), meta: { title: '音源管理', admin: true } },
    { path: '/admin/sources/:id', component: () => import('./pages/PluginDetail.vue'), meta: { title: '音源插件设置', admin: true } },
    { path: '/admin/clients', component: () => import('./pages/Clients.vue'), meta: { title: '客户端管理', admin: true } },
    { path: '/admin/clients/:id', component: () => import('./pages/PluginDetail.vue'), meta: { title: '客户端插件设置', admin: true } },
    { path: '/admin/users', component: () => import('./pages/Users.vue'), meta: { title: '用户管理', admin: true } },
    { path: '/admin/backups', component: () => import('./pages/Backups.vue'), meta: { title: '备份与恢复', admin: true } },
    { path: '/admin/settings', component: () => import('./pages/Settings.vue'), meta: { title: '系统设置', admin: true } },
    { path: '/:pathMatch(.*)*', redirect: '/discover' },
  ],
  scrollBehavior: (to, from) => to.hash ? { el: to.hash, top: 84 } : to.path === from.path ? undefined : { top: 0 },
})
setUnauthorizedHandler(() => {
  if (auth.backupRestoring) return
  const target = router.currentRoute.value.fullPath
  clearSession()
  if (router.currentRoute.value.path !== '/login') void router.replace({ path: '/login', query: { redirect: returnTarget(target) } })
})
router.beforeEach(async to => {
  try {
    const loggedIn = await ensureSession()
    if (!loggedIn && !to.meta.public) return { path: '/login', query: { redirect: returnTarget(to.fullPath) } }
    if (loggedIn && to.path === '/login') return returnTarget(to.query.redirect)
    if (loggedIn && auth.user?.isAdmin && to.path === '/clients') return '/admin/clients'
    if (to.meta.admin && !auth.user?.isAdmin) return '/discover'
    if (loggedIn && auth.user?.isAdmin && to.path !== '/onboarding' && !auth.onboardingSkipped) {
      if (auth.installedCount === null) await services()
      // 首次安装可能需要先在系统设置中配置插件镜像。
      if (auth.installedCount === 0 && to.path !== '/admin/settings') return { path: '/onboarding', query: { redirect: returnTarget(to.fullPath) } }
    }
    sessionError.value = null
    document.title = `${String(to.meta.title ?? '音乐空间')} · lxsc`
  } catch (error) {
    sessionError.value = asApiError(error)
    if (to.path !== '/login') return { path: '/login', query: { redirect: returnTarget(to.fullPath) } }
  }
  return true
})
