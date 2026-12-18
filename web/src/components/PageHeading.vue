<script setup lang="ts">
defineProps<{ title: string; description?: string; eyebrow?: string }>()
</script>
<template><header class="page-heading"><div><p class="eyebrow">{{ eyebrow || '你的音乐，自由相连' }}</p><h1>{{ title }}</h1><p v-if="description" class="muted">{{ description }}</p></div><div class="heading-actions"><slot /></div></header></template>
