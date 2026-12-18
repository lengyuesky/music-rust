<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { NAlert, NButton, NCard, NSpace, NTag } from 'naive-ui'
import type { Service } from '../types'
import { auth, services } from '../state/auth'
import { useTask } from '../state/tasks'
import { label, statusType } from '../utils/format'
import { copyText, serviceUrls } from '../utils/urls'
import PageHeading from '../components/PageHeading.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
import Glyph from '../components/Glyph.vue'

const router = useRouter()
const origin = window.location.origin
const { run, busy, error } = useTask()
const serviceList = ref<Service[]>([])
const loaded = ref(false)
async function load(): Promise<void> { serviceList.value = (await services()).items; loaded.value = true }
onMounted(() => { void run(load) })
</script>

<template>
  <page-heading title="客户端接入" description="查看和复制已启用客户端服务的接入地址，服务配置由管理员维护。">
    <n-button :loading="busy" @click="run(load)"><glyph name="refresh" :size="16" />刷新地址</n-button>
  </page-heading>
  <error-notice :error="error" />
  <n-card title="已启用的客户端服务" :bordered="false" class="section-card">
    <p>当前用户名 <strong>{{ auth.user?.name }}</strong>。客户端可使用账户口令或个人 API key；请优先在可信 HTTPS 地址下连接。</p>
    <n-button text type="primary" @click="router.push('/account#keys')">管理个人 API key <glyph name="chevronRight" :size="16" /></n-button>
    <p v-if="busy && !serviceList.length" class="muted section-toolbar" role="status">正在读取客户端服务…</p>
    <article v-for="service in serviceList" :key="service.id" class="service-card">
      <n-space align="center"><h3>{{ service.label || service.name || service.id }}</h3><n-tag size="small" :type="statusType(service.state)">{{ label(service.state) }}</n-tag></n-space>
      <p v-if="service.state !== 'ready'" class="muted">服务尚未就绪，以下地址暂不可连接。</p>
      <div v-for="url in serviceUrls(origin, service)" :key="url" class="service-address"><code>{{ url }}</code><n-button size="small" @click="run(() => copyText(url), '地址已复制')"><glyph name="copy" :size="16" />复制</n-button></div>
      <dl class="client-connection-guide"><dt>服务器地址</dt><dd>填写上方复制的服务地址；客户端要求根地址时，请按客户端说明选择已列出的根路径或服务前缀。</dd><dt>用户名</dt><dd>使用当前账户用户名：<strong>{{ auth.user?.name }}</strong>。</dd><dt>密码</dt><dd>填写账户口令，或在客户端支持时使用个人 API key；不要把 key 分享给他人。</dd><dt>兼容客户端</dt><dd>{{ /subsonic/i.test(`${service.id} ${service.name} ${service.label}`) ? '选择支持 Subsonic API 的客户端，将上述地址作为服务器地址，并使用你的用户名与账户口令/API key。' : /飞牛|fnos|fn/i.test(`${service.id} ${service.name} ${service.label}`) ? '选择飞牛音乐服务对应的客户端入口，将上述地址作为服务器地址，并使用你的用户名与账户口令/API key。' : '请在客户端选择与此服务相符的连接类型，并按客户端字段说明填写上述服务器地址、用户名和密码/API key。' }}</dd></dl>
      <small v-if="!service.rootMount" class="muted">根路径挂载已关闭，仅使用 /{{ service.segment }} 前缀。</small>
    </article>
    <n-alert v-if="loaded && !busy && !serviceList.length" type="info" class="section-toolbar">暂无已启用的客户端服务，请联系管理员安装或启用服务。</n-alert>
  </n-card>
</template>
