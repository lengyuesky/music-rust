<script setup lang="ts">
import { computed } from 'vue'
import { NButton, NDropdown, NSpin, type DropdownOption } from 'naive-ui'
import { label, platformName, qualityOptions, statusType } from '../utils/format'
import { dispatchActiveCount, dispatchMoveOptions, dispatchPlatforms, dispatchPluginHighestQualities, dispatchQualityShort, dispatchSupportsPlatform, type DispatchEntry, type DispatchTarget } from '../utils/plugins'

const props = defineProps<{ entry: DispatchEntry; entries: DispatchEntry[]; platform: string | null; locked: boolean; saving: boolean; dragging: boolean; order?: number }>()
const emit = defineEmits<{ move: [target: DispatchTarget]; open: []; startDrag: [event: DragEvent]; endDrag: [] }>()
const name = computed(() => props.entry.plugin.name || props.entry.plugin.id)
const activeCount = computed(() => dispatchActiveCount(props.entry, props.platform))
const state = computed(() => !props.entry.plugin.enabled ? 'disabled' : props.entry.plugin.state !== 'ready' ? props.entry.plugin.state : props.entry.inactive ? 'unconfigured' : 'ready')
const stateTone = computed(() => statusType(state.value))
const unsupported = computed(() => Boolean(props.platform && !props.entry.instances.some(item => dispatchSupportsPlatform(item.instance, props.platform))))
const platforms = computed(() => dispatchPlatforms([props.entry]))
const highestQualities = computed(() => dispatchPluginHighestQualities(props.entry, props.platform))
const qualityShort = computed(() => highestQualities.value.map(dispatchQualityShort).join(' / '))
const qualityFull = computed(() => highestQualities.value.map(quality => qualityOptions.find(option => option.value === quality)?.label ?? quality).join(' / '))
const isLossless = computed(() => highestQualities.value.some(quality => !['128k', '192k', '320k'].includes(quality)))
const instanceSummary = computed(() => !props.entry.instances.length ? '未配置实例' : props.entry.instances.length === 1 && activeCount.value === 1 ? '1 个实例 · 参与' : `${activeCount.value}/${props.entry.instances.length} 参与`)
const issueText = computed(() => props.entry.inactive || (unsupported.value && props.platform ? `不支持${platformName(props.platform)}` : props.platform && !activeCount.value ? '当前平台无可用实例' : ''))
const moves = computed(() => dispatchMoveOptions(props.entries, props.entry))
const menu = computed<DropdownOption[]>(() => [
  { key: 'open', label: '查看具体音源' },
  ...(moves.value.length ? [{ type: 'divider' as const, key: 'view-divider' }] : []),
  ...moves.value.flatMap((option, index) => [
    ...(index === 9 ? [{ type: 'divider' as const, key: 'role-divider' }] : []),
    { key: option.key, label: `${option.label}${option.current ? '（当前）' : ''}`, disabled: props.locked || option.current },
  ]),
])
let dragEndedAt = 0
function open(): void { if (!props.dragging && Date.now() - dragEndedAt > 200) emit('open') }
function keydown(event: KeyboardEvent): void {
  if (event.target !== event.currentTarget || !['Enter', ' '].includes(event.key)) return
  event.preventDefault(); event.stopPropagation(); open()
}
function endDrag(): void { dragEndedAt = Date.now(); emit('endDrag') }
function select(key: string | number): void {
  if (key === 'open') { open(); return }
  const option = moves.value.find(item => item.key === key)
  if (option && !props.locked && !option.current) emit('move', option.target)
}
</script>

<template>
  <article
    class="dispatch-card"
    :class="[`is-${entry.role}`, { 'is-inactive': entry.inactive, 'is-unsupported': unsupported, 'is-saving': saving, 'is-dragging': dragging }]"
    role="button"
    tabindex="0"
    aria-haspopup="dialog"
    :data-dispatch-id="entry.plugin.id"
    :draggable="!locked && entry.instances.length > 0"
    :aria-busy="saving"
    :aria-label="`${name}，${entry.role === 'normal' ? '主力' : '兜底'}第 ${entry.tier} 层${order ? `，插件顺位 ${order}` : ''}，${instanceSummary}，${issueText || label(state)}${entry.mixed ? '，实例跨层分布' : ''}；点击查看具体音源，使用更多操作调整编排`"
    @click="open"
    @keydown="keydown"
    @dragstart="emit('startDrag', $event)"
    @dragend="endDrag"
  >
    <div class="dispatch-card-head">
      <span class="dispatch-drag-handle" :class="{ 'is-disabled': locked || !entry.instances.length }" aria-hidden="true" :title="entry.instances.length ? '拖动插件，统一所有实例的角色与层级' : '配置实例后可编排'">⠿</span>
      <span v-if="order !== undefined" class="dispatch-order-badge tabular" :title="`兜底插件顺位 ${order}，实际按实例调度`">#{{ order }}</span>
      <span class="dispatch-status-dot" :class="`is-${stateTone}`" :title="issueText || `状态：${label(state)}`" aria-hidden="true"></span>
      <strong class="dispatch-card-title" :title="name">{{ name }}</strong>
      <n-spin v-if="saving" :size="12" class="dispatch-saving-spin" aria-label="保存中" />
      <n-dropdown trigger="click" :options="menu" @select="select">
        <span class="dispatch-menu-guard" draggable="false" @click.stop @keydown.stop @dragstart.stop.prevent>
          <n-button quaternary size="small" class="dispatch-menu" :aria-label="`${name} 的更多编排操作`" aria-haspopup="menu">
            <span aria-hidden="true">⋯</span>
          </n-button>
        </span>
      </n-dropdown>
    </div>
    <div class="dispatch-card-meta">
      <span class="dispatch-card-plugin muted">{{ instanceSummary }}</span>
      <span v-if="qualityShort" class="dispatch-quality-badge" :class="{ 'is-lossless': isLossless }" :title="`聚合声明最高音质：${qualityFull}`">{{ qualityShort }}</span>
      <span v-else class="dispatch-quality-badge is-empty" title="未声明取链音质">音质未知</span>
    </div>
    <div v-if="platforms.length" class="dispatch-platform-tags">
      <span v-for="id in platforms" :key="id" :class="{ 'is-selected': platform === id }">{{ platformName(id) }}</span>
    </div>
    <div v-if="issueText" class="dispatch-card-issue" :class="`is-${entry.inactive ? stateTone : 'default'}`">{{ issueText }}</div>
    <div v-if="entry.mixed" class="dispatch-card-issue is-warning">实例跨层分布，拖动可统一</div>
    <div class="dispatch-card-open muted"><span>查看具体音源</span><span aria-hidden="true">›</span></div>
  </article>
</template>
