<script setup lang="ts">
import { computed } from 'vue'
import { NButton, NDropdown, NSpin, type DropdownOption } from 'naive-ui'
import { label, platformName, qualityOptions, statusType } from '../utils/format'
import { dispatchHighestQualities, dispatchMoveOptions, dispatchPlatforms, dispatchSupportsPlatform, type DispatchEntry, type DispatchTarget } from '../utils/plugins'

const props = defineProps<{ entry: DispatchEntry; entries: DispatchEntry[]; platform: string | null; locked: boolean; saving: boolean; dragging: boolean }>()
const emit = defineEmits<{ move: [target: DispatchTarget]; startDrag: [event: DragEvent]; endDrag: [] }>()
const state = computed(() => !props.entry.plugin.enabled ? 'disabled' : props.entry.plugin.state !== 'ready' ? props.entry.plugin.state : !props.entry.instance.enabled ? 'disabled' : props.entry.instance.state)
const unsupported = computed(() => Boolean(props.platform && !dispatchSupportsPlatform(props.entry.instance, props.platform)))
const platforms = computed(() => dispatchPlatforms([props.entry]))
const qualities = computed(() => dispatchHighestQualities(props.entry.instance, props.platform).map(quality => qualityOptions.find(option => option.value === quality)!.label).join(' / '))
const moves = computed(() => dispatchMoveOptions(props.entries, props.entry))
const menu = computed<DropdownOption[]>(() => moves.value.flatMap((option, index) => [
  ...(index === moves.value.length - 1 ? [{ type: 'divider' as const, key: 'divider' }] : []),
  { key: option.key, label: `${option.label}${option.current ? '（当前）' : ''}`, disabled: props.locked || option.current },
]))
function select(key: string | number): void { const option = moves.value.find(item => item.key === key); if (option && !props.locked && !option.current) emit('move', option.target) }
</script>

<template>
  <article class="dispatch-card" :class="{ 'is-inactive': entry.inactive, 'is-unsupported': unsupported, 'is-saving': saving, 'is-dragging': dragging }" tabindex="0" :data-dispatch-id="entry.instance.id" :draggable="!locked" :aria-busy="saving" :aria-label="`${entry.instance.name}，${entry.role === 'normal' ? '主力' : '兜底'}第 ${entry.tier} 层；使用更多操作菜单调整编排`" @dragstart="emit('startDrag', $event)" @dragend="emit('endDrag')">
    <div class="dispatch-card-heading">
      <span class="dispatch-drag-handle" aria-hidden="true" title="拖动到其他泳道或层级">⠿</span>
      <div class="dispatch-card-name"><strong>{{ entry.instance.name || '未命名实例' }}</strong><small class="muted">{{ entry.plugin.name || entry.plugin.id }}</small></div>
      <n-dropdown trigger="click" :options="menu" :disabled="locked" @select="select"><span class="dispatch-menu-guard" draggable="false" @dragstart.stop.prevent><n-button quaternary size="small" class="dispatch-menu" :disabled="locked" :aria-label="`${entry.instance.name} 的更多编排操作`" aria-haspopup="menu"><span aria-hidden="true">⋯</span></n-button></span></n-dropdown>
    </div>
    <div class="dispatch-card-status"><span class="dispatch-status-dot" :class="`is-${statusType(state)}`" aria-hidden="true"></span><span>{{ label(state) }}</span><span v-if="saving" class="dispatch-saving"><n-spin :size="12" />保存中</span></div>
    <div v-if="platforms.length" class="dispatch-platform-tags"><span v-for="id in platforms" :key="id" :class="{ 'is-selected': platform === id }">{{ platformName(id) }}</span></div>
    <small class="dispatch-quality muted">{{ qualities ? `声明最高：${qualities}` : '未声明取链音质' }}</small>
    <small v-if="entry.inactive" class="dispatch-card-reason">不参与：{{ entry.inactive }}</small>
    <small v-if="unsupported" class="dispatch-card-reason">不支持该平台</small>
  </article>
</template>
