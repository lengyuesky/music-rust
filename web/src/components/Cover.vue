<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type { CoverTarget } from '../types'
import { coverTier, coverUrl } from '../utils/urls'
import Glyph from './Glyph.vue'
const props = withDefaults(defineProps<{ target?: CoverTarget | null; size?: number; label?: string }>(), { size: 64, label: '音乐封面' })
const failed = ref(false)
const url = computed(() => props.target ? coverUrl(props.target, coverTier(props.size)) : '')
watch(url, () => { failed.value = false })
</script>
<template><div class="cover" :style="{ width: `${size}px`, height: `${size}px` }"><img v-if="url && !failed" :src="url" :alt="label" loading="lazy" referrerpolicy="no-referrer" @error="failed = true" /><glyph v-else name="music" :size="Math.max(20, size / 3)" /></div></template>
