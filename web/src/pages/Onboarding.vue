<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { NAlert, NButton, NCard, NTag } from 'naive-ui'
import { api } from '../api'
import { auth, services } from '../state/auth'
import type { Plugin, SourcePlugin } from '../types'
import { useTask } from '../state/tasks'
import { returnTarget } from '../utils/urls'
import PageHeading from '../components/PageHeading.vue'
import Market from '../components/Market.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
const route = useRoute(); const router = useRouter()
const { run, busy, error } = useTask()
const plugins = ref<Plugin[]>([]); const sources = ref<SourcePlugin[]>([])
const enabledPlatforms = computed(() => plugins.value.filter(item => item.kind === 'platform' && item.enabled).length)
const enabledSources = computed(() => sources.value.flatMap(item => item.instances).filter(item => item.enabled).length)
const done = computed(() => [enabledPlatforms.value > 0, enabledSources.value > 0, false, false])
async function load(): Promise<void> { const [pluginResponse, sourceResponse] = await Promise.all([api<{ items: Plugin[] }>('/plugins'), api<{ items: SourcePlugin[] }>('/sources')]); plugins.value = pluginResponse.items; sources.value = sourceResponse.items }
async function continueToApp(): Promise<void> { await services(); auth.onboardingSkipped = true; await router.replace(returnTarget(route.query.redirect)) }
onMounted(() => { void run(load) })
</script>
<template><page-heading title="让音乐空间开始工作" description="按需完成检查清单；可以跳过，之后仍可回来继续。" eyebrow="首次启动 · 插件引导"><n-button @click="run(continueToApp)">跳过引导</n-button></page-heading><error-notice :error="error" /><n-alert type="info" class="section-toolbar">音源负责取链，平台负责搜索和曲目资料，服务插件负责接入第三方客户端。</n-alert><n-card :bordered="false" class="onboarding-checklist"><h2>初始化检查清单</h2><ol><li><n-tag :type="done[0] ? 'success' : 'warning'">{{ done[0] ? '已完成' : '待完成' }}</n-tag><strong>平台插件就绪</strong><span>已启用 {{ enabledPlatforms }} 个平台 / 已安装 {{ plugins.filter(item => item.kind === 'platform').length }} 个</span></li><li><n-tag :type="done[1] ? 'success' : 'warning'">{{ done[1] ? '已完成' : '待完成' }}</n-tag><strong>音源插件与实例就绪</strong><span>{{ enabledSources }} 个已启用音源实例</span></li><li><n-tag type="info">待验证</n-tag><strong>试播验证</strong><span>在发现页搜索一首歌曲并试播</span><n-button size="small" @click="router.push('/discover')">前往发现与搜歌</n-button></li><li><n-tag type="default">可选</n-tag><strong>客户端服务</strong><span>可选接入 Subsonic / 飞牛等客户端</span><n-button size="small" @click="router.push('/admin/clients')">客户端接入</n-button></li></ol></n-card><n-card :bordered="false" class="section-card">
  <div class="plugin-section-heading">
    <h2>快速启用插件</h2>
    <router-link :to="{ path: '/admin/settings', query: { redirect: route.query.redirect } }">配置插件镜像</router-link>
  </div>
  <Market @installed="auth.installedCount = (auth.installedCount || 0) + 1" /></n-card><n-button type="primary" class="section-toolbar" :loading="busy" @click="run(continueToApp)">进入控制台</n-button></template>
