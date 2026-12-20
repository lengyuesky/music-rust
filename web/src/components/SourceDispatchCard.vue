<script setup lang="ts">
import { computed } from 'vue'
import { NButton, NDropdown, NSpin, type DropdownOption } from 'naive-ui'
import { label, platformName, qualityOptions, statusType } from '../utils/format'
import { dispatchHighestQualities, dispatchMoveOptions, dispatchPlatforms, dispatchQualityShort, dispatchSupportsPlatform, type DispatchEntry, type DispatchTarget } from '../utils/plugins'

const props = defineProps<{ entry: DispatchEntry; entries: DispatchEntry[]; platform: string | null; locked: boolean; saving: boolean; dragging: boolean; order?: number }>()
const emit = defineEmits<{ move: [target: DispatchTarget]; startDrag: [event: DragEvent]; endDrag: [] }>()
const state = computed(() => !props.entry.plugin.enabled ? 'disabled' : props.entry.plugin.state !== 'ready' ? props.entry.plugin.state : !props.entry.instance.enabled ? 'disabled' : props.entry.instance.state)
const stateTone = computed(() => !props.entry.scopeEnabled ? 'default' : statusType(state.value))
const unsupported = computed(() => Boolean(props.platform && !dispatchSupportsPlatform(props.entry.instance, props.platform, props.entry.scope)))
const platforms = computed(() => dispatchPlatforms([props.entry], props.entry.scope))
const highestQualities = computed(() => dispatchHighestQualities(props.entry.instance, props.platform, props.entry.scope))
const qualityShort = computed(() => highestQualities.value.map(dispatchQualityShort).join(' / '))
const qualityFull = computed(() => highestQualities.value.map(quality => qualityOptions.find(option => option.value === quality)?.label ?? quality).join(' / '))
const isLossless = computed(() => highestQualities.value.some(quality => !['128k', '192k', '320k'].includes(quality)))
const issueText = computed(() => {
  if (props.entry.inactive) return props.entry.inactive
  if (unsupported.value && props.platform) return `不支持${platformName(props.platform)}`
  if (state.value !== 'ready') return label(state.value)
  return ''
})
const moves = computed(() => dispatchMoveOptions(props.entries, props.entry))
const menu = computed<DropdownOption[]>(() => moves.value.flatMap((option, index) => {
  const prev = index > 0 ? moves.value[index - 1] : null
  const divider = prev && prev.group !== option.group ? [{ type: 'divider' as const, key: `divider-${option.group}-${index}` }] : []
  return [
    ...divider,
    { key: option.key, label: `${option.label}${option.current ? '（当前）' : ''}`, disabled: props.locked || option.current },
  ]
}))
const positionLabel = computed(() => !props.entry.scopeEnabled
  ? `${props.entry.scope === 'tx' ? 'QQ 音乐' : '其他平台'}不参与`
  : `${props.entry.role === 'normal' ? '主力' : '兜底'}第 ${props.entry.tier} 层${props.order ? `第 ${props.order} 顺位` : ''}`)
function select(key: string | number): void { const option = moves.value.find(item => item.key === key); if (option && !props.locked && !option.current) emit('move', option.target) }
</script>

<template>
  <article
    class="dispatch-card"
    :class="[`is-${entry.role}`, { 'is-excluded': !entry.scopeEnabled, 'is-inactive': entry.inactive, 'is-unsupported': unsupported, 'is-saving': saving, 'is-dragging': dragging }]"
    tabindex="0"
    :data-dispatch-id="entry.instance.id"
    :draggable="!locked"
    :aria-busy="saving"
    :aria-label="`${entry.instance.name || '未命名实例'}，${positionLabel}，状态${label(state)}；拖动或使用更多操作菜单调整编排`"
    @dragstart="emit('startDrag', $event)"
    @dragend="emit('endDrag')"
  >
    <div class="dispatch-card-head">
      <span class="dispatch-drag-handle" aria-hidden="true" :title="entry.scopeEnabled ? '拖动到其他泳道、层级或不参与区' : '拖动回主力或兜底即可恢复参与'">⠿</span>
      <span v-if="order !== undefined" class="dispatch-order-badge tabular" :title="`同层第 ${order} 个依次尝试`">#{{ order }}</span>
      <span class="dispatch-status-dot" :class="`is-${stateTone}`" :title="`状态：${label(state)}`" aria-hidden="true"></span>
      <strong class="dispatch-card-title" :title="entry.instance.name || '未命名实例'">{{ entry.instance.name || '未命名实例' }}</strong>
      <n-spin v-if="saving" :size="12" class="dispatch-saving-spin" aria-label="保存中" />
      <n-dropdown trigger="click" :options="menu" :disabled="locked" @select="select">
        <span class="dispatch-menu-guard" draggable="false" @dragstart.stop.prevent>
          <n-button quaternary size="small" class="dispatch-menu" :disabled="locked" :aria-label="`${entry.instance.name} 的更多编排操作`" aria-haspopup="menu">
            <span aria-hidden="true">⋯</span>
          </n-button>
        </span>
      </n-dropdown>
    </div>
    <div class="dispatch-card-meta">
      <span class="dispatch-card-plugin muted" :title="entry.plugin.name || entry.plugin.id">{{ entry.plugin.name || entry.plugin.id }}</span>
      <span
        v-if="qualityShort"
        class="dispatch-quality-badge"
        :class="{ 'is-lossless': isLossless }"
        :title="`声明最高音质：${qualityFull}`"
      >{{ qualityShort }}</span>
      <span v-else class="dispatch-quality-badge is-empty" title="未声明取链音质">音质未知</span>
    </div>
    <div v-if="platforms.length" class="dispatch-platform-tags">
      <span v-for="id in platforms" :key="id" :class="{ 'is-selected': platform === id }">{{ platformName(id) }}</span>
    </div>
    <div v-if="issueText" class="dispatch-card-issue" :class="`is-${entry.inactive ? stateTone : 'default'}`">{{ issueText }}</div>
  </article>
</template>
