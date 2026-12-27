<script setup lang="ts">
import { computed, onUnmounted, ref } from 'vue'
import { NAlert } from 'naive-ui'
import { asApiError } from '../api'
const props = defineProps<{ error?: unknown; hideReason?: boolean }>()
const now = ref(Date.now())
const timer = setInterval(() => { now.value = Date.now() }, 250)
onUnmounted(() => clearInterval(timer))
const problem = computed(() => props.error ? asApiError(props.error) : null)
const reason = computed(() => ({ no_source: '尚未配置可用音源', exhausted: '所有音源及换平台候选均已失败', timeout: '播放准备超时', decoder_unavailable: '媒体解码器不可用' })[problem.value?.reason as 'no_source' | 'exhausted' | 'timeout' | 'decoder_unavailable'] || problem.value?.reason)
const seconds = computed(() => Math.max(0, Math.ceil(((problem.value?.retryAt ?? 0) - now.value) / 1000)))
</script>
<template><n-alert v-if="problem" type="error" class="error-notice" :title="problem.message" role="alert"><span v-if="seconds">请在 {{ seconds }} 秒后重试。</span><span v-else-if="problem.code === 'conflict'">请刷新内容后再操作，避免覆盖其他客户端的修改。</span><span v-else-if="!hideReason && reason">原因：{{ reason }}</span></n-alert></template>
