<script setup lang="ts">
import { ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { NAlert, NButton, NForm, NFormItem, NInput } from 'naive-ui'
import { api } from '../api'
import type { Session } from '../types'
import { acceptSession, auth, services, sessionError } from '../state/auth'
import { useTask } from '../state/tasks'
import { returnTarget } from '../utils/urls'
import ErrorNotice from '../components/ErrorNotice.vue'
import Glyph from '../components/Glyph.vue'
const route = useRoute(); const router = useRouter()
const username = ref(''); const password = ref('')
const { run, busy, error, retrySeconds } = useTask()
async function login(): Promise<void> {
  if (!username.value.trim() || !password.value) throw new Error('请填写用户名和口令')
  const response = await api<Session>('/auth/login', { method: 'POST', body: { username: username.value, password: password.value } })
  password.value = ''; acceptSession(response, true); auth.onboardingSkipped = false
  const responseServices = await services()
  const target = returnTarget(route.query.redirect)
  await router.replace(response.user.isAdmin && responseServices.installedCount === 0 ? { path: '/onboarding', query: { redirect: target } } : target)
}
</script>
<template><div class="login-art" aria-hidden="true"><div class="art-orbit orbit-one"></div><div class="art-orbit orbit-two"></div><div class="art-disc"><glyph name="music" :size="76" /></div><p>把喜欢的音乐<br />留在自己的空间。</p><small>多平台发现 · 私人歌单 · 自由接入</small></div><section class="login-panel"><div class="login-brand"><glyph name="music" :size="32" /><strong>lxsc</strong><span>音乐空间</span></div><p class="eyebrow">欢迎回来</p><h1>登录你的音乐空间</h1><p class="muted">使用管理员创建的账户，继续探索和聆听。</p><n-alert v-if="route.query.restored === '1'" type="success" class="section-toolbar" role="status">已恢复，请使用备份时的账号重新登录</n-alert><error-notice :error="error || sessionError" /><n-form label-placement="top" @submit.prevent="run(login)"><n-form-item label="用户名"><n-input v-model:value="username" :input-props="{ autocomplete: 'username' }" autofocus placeholder="请输入用户名" size="large" /></n-form-item><n-form-item label="口令"><n-input v-model:value="password" type="password" :input-props="{ autocomplete: 'current-password' }" show-password-on="click" placeholder="请输入口令" size="large" /></n-form-item><n-button type="primary" attr-type="submit" block size="large" :loading="busy" :disabled="retrySeconds > 0">{{ retrySeconds ? `${retrySeconds} 秒后可重试` : '进入音乐空间' }}</n-button></n-form><p class="login-footnote muted">会话仅通过同源 HttpOnly Cookie 保存。首次使用请联系管理员获取账户。</p></section></template>
