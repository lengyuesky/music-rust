<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { NButton, NCard, NSpin } from 'naive-ui'
import { api, asApiError, type ApiError } from '../api'
import type { DispatchPlan, DispatchPlanItem, SourceDispatchSlot, SourceInstance, SourcePlugin, SourceRole } from '../types'
import { useTask } from '../state/tasks'
import { platformName, qualityOptions } from '../utils/format'
import {
  dispatchActions, dispatchAvailableCount, dispatchBatches, dispatchBatchHint, dispatchBatchTitle, dispatchHighestQualities, dispatchOthers,
  dispatchPatchBody, dispatchPlatforms, dispatchRoleSaved, dispatchScope, dispatchScopeText, dispatchSlot, dispatchStatus, dispatchVisible, pluginDetailPath, qualityName,
  type DispatchAction, type DispatchOther, type DispatchPlugin, type DispatchTone,
} from '../utils/plugins'
import ErrorNotice from './ErrorNotice.vue'
import Glyph from './Glyph.vue'
import SourceDispatchTag from './SourceDispatchTag.vue'

const refreshInterval = 15000
const visibleLimit = 8
const props = defineProps<{ plugins: SourcePlugin[] }>()
const emit = defineEmits<{ updated: [instance: SourceInstance] }>()
const { run, busy, error, retrySeconds } = useTask()

const selected = ref<string | null>(null)
// 每个平台各留一份上次结果，切回来先看到旧内容，再等新结果替换。
const plans = ref(new Map<string, DispatchPlan>())
const planError = ref<ApiError | null>(null)
const loading = ref(false)
const now = ref(Date.now())
const openId = ref<string | null>(null)
const savingId = ref<string | null>(null)
const draggingId = ref<string | null>(null)
const hovered = ref<SourceRole | null>(null)
const expanded = ref(new Set<string>())
const board = ref<HTMLElement | null>(null)
let revision = 0
let request: AbortController | null = null

const platforms = computed(() => dispatchPlatforms(props.plugins))
const platform = computed(() => selected.value && platforms.value.includes(selected.value) ? selected.value : platforms.value[0] ?? null)
const scope = computed(() => dispatchScope(platform.value ?? ''))
const scopeText = computed(() => dispatchScopeText(scope.value))
const plan = computed(() => platform.value ? plans.value.get(platform.value) ?? null : null)
const locked = computed(() => busy.value || retrySeconds.value > 0)
const known = computed(() => new Map(props.plugins.flatMap(plugin => plugin.instances.map(instance => [instance.id, { plugin: plugin as DispatchPlugin, instance }] as const))))
const others = computed(() => plan.value ? dispatchOthers(props.plugins, plan.value) : [])
const strategy = computed(() => {
  const current = plan.value
  if (!current) return ''
  const first = current.normal.filter(item => item.startMs === 0).length
  const delay = first < current.concurrency && first < current.normal.length ? ` · ${current.hedgeMs} 毫秒后追加` : ''
  const wave = first ? ` · 首批 ${first} 个${delay}` : ''
  return `${current.selection === 'quality' ? '音质优先' : '速度优先'} · 最多同时请求 ${current.concurrency} 个${wave} · 按 ${qualityName(current.quality)} 排序`
})

interface Detail { label: string; value: string; ratio?: number }
interface Tag {
  id: string; name: string; order?: number; tone: DispatchTone; status: string; note?: string
  details: Detail[]; actions: DispatchAction[]; settingsPath: string | null
}
function commonDetails(id: string): Detail[] {
  const entry = known.value.get(id)
  if (!entry || !platform.value) return []
  const qualities = dispatchHighestQualities(entry.instance, platform.value).map(quality => qualityOptions.find(option => option.value === quality)?.label ?? quality)
  return [{ label: '插件', value: entry.plugin.name || entry.plugin.id }, ...(qualities.length ? [{ label: '最高音质', value: qualities.join(' / ') }] : [])]
}
function settingsPath(id: string): string | null {
  const entry = known.value.get(id)
  return entry ? pluginDetailPath({ id: entry.plugin.id, kind: 'source' }) : null
}
function planTag(item: DispatchPlanItem, role: SourceRole, order?: number): Tag {
  const status = dispatchStatus(item, role, now.value)
  const details: Detail[] = []
  if (role === 'normal' && status.tone !== 'paused') details.push({ label: '顺序', value: dispatchBatchHint(item.startMs) })
  if (role === 'fallback' && order) details.push({ label: '顺序', value: `主力拿不到时，第 ${order} 个尝试` })
  if (item.successRate !== null && item.samples) details.push({ label: '成功率', value: `${Math.round(item.successRate * 100)}%（最近 ${item.samples} 次）`, ratio: item.successRate })
  if (item.typicalMs) details.push({ label: '通常耗时', value: `${(item.typicalMs / 1000).toFixed(1)} 秒` })
  return {
    id: item.instanceId, name: item.name || '未命名音源', order, tone: status.tone, status: status.text, note: status.tone === 'paused' ? status.text : undefined,
    details: [...details, ...commonDetails(item.instanceId)], actions: dispatchActions({ enabled: true, role }, scope.value), settingsPath: settingsPath(item.instanceId),
  }
}
function otherTag(other: DispatchOther): Tag {
  return {
    id: other.instance.id, name: other.instance.name || '未命名音源', tone: 'off', status: other.reason, note: other.reason,
    details: commonDetails(other.instance.id), actions: dispatchActions(dispatchSlot(other.instance, scope.value), scope.value), settingsPath: settingsPath(other.instance.id),
  }
}
function clip<T>(key: string, items: readonly T[], limit = visibleLimit): { items: T[]; hidden: number } {
  const count = dispatchVisible(items.length, limit, expanded.value.has(key))
  return { items: items.slice(0, count), hidden: items.length - count }
}
const normal = computed(() => {
  const { items, hidden } = clip('normal', plan.value?.normal ?? [])
  return { batches: dispatchBatches(items).map(batch => ({ key: String(batch.startMs), waiting: batch.startMs === null, title: dispatchBatchTitle(batch.startMs), hint: dispatchBatchHint(batch.startMs), tags: batch.items.map(({ item, order }) => planTag(item, 'normal', order)) })), hidden }
})
const paused = computed(() => { const { items, hidden } = clip('paused', plan.value?.paused ?? [], 4); return { tags: items.map(item => planTag(item, 'normal')), hidden } })
const fallback = computed(() => { const { items, hidden } = clip('fallback', plan.value?.fallback ?? []); return { tags: items.map((item, index) => planTag(item, 'fallback', index + 1)), hidden } })
const otherTags = computed(() => others.value.map(otherTag))
const normalNotice = computed(() => {
  if (!plan.value || plan.value.normal.length) return ''
  if (plan.value.paused.length) return '主力都在暂停中，播放会直接去找其他平台的同一首歌。'
  return '这个平台没有可用的主力音源，播放会直接去找其他平台的同一首歌。'
})

async function loadPlan(): Promise<void> {
  const id = platform.value
  if (!id) return
  // 只认最后一次请求，慢回来的旧结果和旧错误都丢弃。
  const current = ++revision
  request?.abort()
  request = new AbortController()
  loading.value = true
  try {
    const next = await api<DispatchPlan>(`/sources/dispatch?platform=${encodeURIComponent(id)}`, { signal: request.signal })
    if (current !== revision) return
    plans.value.set(id, next); planError.value = null; now.value = Date.now()
  } catch (cause) {
    if (current === revision) planError.value = asApiError(cause)
  } finally {
    if (current === revision) loading.value = false
  }
}
/** 正在看详情、拖动或保存时不刷新，免得内容在手底下变化。 */
function refreshQuietly(): void {
  if (document.visibilityState !== 'visible' || busy.value || openId.value || draggingId.value) return
  void loadPlan()
}
function choose(id: string): void {
  if (platform.value === id) return
  selected.value = id
}
function toggle(key: string): void { if (!expanded.value.delete(key)) expanded.value.add(key) }
function setOpen(id: string, open: boolean): void { if (open) openId.value = id; else if (openId.value === id) openId.value = null }
function tagProps(tag: Tag) {
  return {
    ...tag, scopeText: scopeText.value, open: openId.value === tag.id, locked: locked.value, saving: savingId.value === tag.id, dragging: draggingId.value === tag.id, movable: known.value.has(tag.id),
    'onUpdate:open': (open: boolean) => setOpen(tag.id, open), onAct: (action: DispatchAction) => { void act(tag.id, action) }, onStartDrag: (event: DragEvent) => startDrag(event, tag.id), onEndDrag: clearDrag,
  }
}

async function save(id: string, slot: SourceDispatchSlot, success: string): Promise<void> {
  if (locked.value) return
  const target = scope.value
  openId.value = null
  await run(async () => {
    savingId.value = id
    try {
      emit('updated', await api<SourceInstance>(`/sources/instances/${encodeURIComponent(id)}`, { method: 'PATCH', body: dispatchPatchBody(target, slot) }))
      // 同一套设置管着多个平台，其他平台的旧顺序也不能再用。
      for (const key of [...plans.value.keys()]) if (key !== platform.value && dispatchScope(key) === target) plans.value.delete(key)
      await loadPlan()
    } finally { savingId.value = null }
  }, success)
}
/** 从弹出框操作后标签会换位置，把焦点还给它；收起时交给展开按钮。 */
async function act(id: string, action: DispatchAction): Promise<void> {
  await save(id, action.slot, action.success)
  await nextTick()
  if (document.activeElement && document.activeElement !== document.body) return
  const tags = Array.from(board.value?.querySelectorAll<HTMLElement>('[data-dispatch-id]') ?? [])
  const target = tags.find(tag => tag.dataset.dispatchId === id) ?? board.value?.querySelector<HTMLElement>('.dispatch-others-toggle')
  target?.focus()
}

function currentSlot(id: string): SourceDispatchSlot | null {
  const entry = known.value.get(id)
  return entry ? dispatchSlot(entry.instance, scope.value) : null
}
function startDrag(event: DragEvent, id: string): void {
  if (locked.value || !event.dataTransfer || !currentSlot(id)) { event.preventDefault(); return }
  event.dataTransfer.effectAllowed = 'move'
  event.dataTransfer.setData('text/plain', id)
  openId.value = null; draggingId.value = id
}
function clearDrag(): void { draggingId.value = null; hovered.value = null }
function canDrop(role: SourceRole): boolean {
  const slot = draggingId.value ? currentSlot(draggingId.value) : null
  return Boolean(slot && !locked.value && !(slot.enabled && slot.role === role))
}
function dragOver(event: DragEvent, role: SourceRole): void {
  if (!canDrop(role)) return
  event.preventDefault()
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'move'
  hovered.value = role
}
function dragLeave(event: DragEvent): void {
  if (event.currentTarget instanceof Node && event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return
  hovered.value = null
}
function drop(event: DragEvent, role: SourceRole): void {
  event.preventDefault()
  const id = draggingId.value
  const allowed = canDrop(role)
  clearDrag()
  if (!id || !allowed) return
  void save(id, { enabled: true, role }, dispatchRoleSaved(role, scope.value))
}
function dropClass(role: SourceRole): Record<string, boolean> { return { 'can-drop': canDrop(role), 'is-over': hovered.value === role && canDrop(role) } }

watch(platform, () => { openId.value = null; planError.value = null; expanded.value.clear(); clearDrag(); void loadPlan() })
// 外层重新读取实例列表后，顺序也可能变了；自己保存时已经重新读取，不重复。
watch(() => props.plugins, () => { if (!busy.value) void loadPlan() })
onMounted(() => { void loadPlan(); document.addEventListener('visibilitychange', refreshQuietly) })
const refreshTimer = setInterval(refreshQuietly, refreshInterval)
const clockTimer = setInterval(() => { if (plan.value?.paused.length) now.value = Date.now() }, 1000)
onUnmounted(() => {
  clearInterval(refreshTimer); clearInterval(clockTimer)
  document.removeEventListener('visibilitychange', refreshQuietly)
  revision++; request?.abort()
})
</script>

<template>
  <section aria-labelledby="source-dispatch-title" class="source-dispatch-section">
    <div class="plugin-section-heading">
      <h2 id="source-dispatch-title">播放调度</h2>
      <span v-if="strategy" class="muted">{{ strategy }} · <router-link to="/admin/settings">去设置调整</router-link></span>
    </div>
    <n-card :bordered="false" class="dispatch-board">
      <p v-if="!platforms.length" class="dispatch-empty muted">还没有能取链的音源。先在上面的插件里添加并启用音源实例。</p>
      <template v-else>
        <div class="dispatch-platforms" role="group" aria-label="选择歌曲平台">
          <button v-for="id in platforms" :key="id" type="button" :aria-pressed="platform === id" :class="{ 'is-selected': platform === id }" @click="choose(id)">
            {{ platformName(id) }}<span class="tabular" :aria-label="`${dispatchAvailableCount(plugins, id)} 个可用`">{{ dispatchAvailableCount(plugins, id) }}</span>
          </button>
        </div>

        <error-notice :error="error" />
        <p v-if="retrySeconds" class="dispatch-notice" role="status">请在 {{ retrySeconds }} 秒后再试。</p>
        <p v-if="planError" class="dispatch-notice is-warning" role="status">
          {{ plan ? '没能刷新顺序，下面是上次的结果' : '没能读取顺序' }}：{{ planError.message }}
          <n-button text type="primary" size="small" :loading="loading" @click="loadPlan">重试</n-button>
        </p>

        <div v-if="plan" ref="board" class="dispatch-blocks" @keydown.esc="clearDrag">
          <section class="dispatch-block is-normal" :class="dropClass('normal')" aria-labelledby="dispatch-normal-title" @dragenter="dragOver($event, 'normal')" @dragover="dragOver($event, 'normal')" @dragleave="dragLeave" @drop="drop($event, 'normal')">
            <div class="dispatch-stage"><span class="dispatch-node"><glyph name="bolt" :size="17" /></span><h3 id="dispatch-normal-title">主力</h3></div>
            <div class="dispatch-block-body">
              <p v-if="normalNotice" class="dispatch-empty muted">{{ normalNotice }}</p>
              <div v-if="normal.batches.length" class="dispatch-flow">
                <div v-for="(batch, index) in normal.batches" :key="batch.key" class="dispatch-batch" :class="{ 'is-waiting': batch.waiting }" role="group" :aria-label="batch.title">
                  <span class="dispatch-batch-title tabular" :title="batch.hint">{{ batch.title }}</span>
                  <div class="dispatch-tags">
                    <source-dispatch-tag v-for="tag in batch.tags" :key="tag.id" v-bind="tagProps(tag)" />
                    <button v-if="index === normal.batches.length - 1 && (normal.hidden || expanded.has('normal'))" type="button" class="dispatch-more" :aria-expanded="expanded.has('normal')" :aria-label="normal.hidden ? `显示其余 ${normal.hidden} 个主力音源` : '收起主力音源'" @click="toggle('normal')">{{ normal.hidden ? `+${normal.hidden}` : '收起' }}</button>
                  </div>
                </div>
              </div>
              <div v-if="paused.tags.length" class="dispatch-paused" role="group" aria-label="暂停中，先跳过">
                <span class="dispatch-paused-title"><glyph name="pause" :size="12" />暂停中，先跳过</span>
                <div class="dispatch-tags">
                  <source-dispatch-tag v-for="tag in paused.tags" :key="tag.id" v-bind="tagProps(tag)" />
                  <button v-if="paused.hidden || expanded.has('paused')" type="button" class="dispatch-more" :aria-expanded="expanded.has('paused')" :aria-label="paused.hidden ? `显示其余 ${paused.hidden} 个暂停中的音源` : '收起暂停中的音源'" @click="toggle('paused')">{{ paused.hidden ? `+${paused.hidden}` : '收起' }}</button>
                </div>
              </div>
            </div>
          </section>

          <p class="dispatch-between"><span class="dispatch-stage"><span class="dispatch-node"><glyph name="swap" :size="14" /></span></span><span class="muted">主力都没拿到时，先换其他平台的同一首歌再试</span></p>

          <section class="dispatch-block is-fallback" :class="[dropClass('fallback'), { 'is-empty': !fallback.tags.length }]" aria-labelledby="dispatch-fallback-title" @dragenter="dragOver($event, 'fallback')" @dragover="dragOver($event, 'fallback')" @dragleave="dragLeave" @drop="drop($event, 'fallback')">
            <div class="dispatch-stage"><span class="dispatch-node"><glyph name="shield" :size="17" /></span><h3 id="dispatch-fallback-title">兜底</h3></div>
            <div class="dispatch-block-body">
              <p v-if="!fallback.tags.length" class="dispatch-empty muted">还没有指定兜底音源。点一个主力音源选「设为兜底」，或把它拖到这里。</p>
              <div v-else class="dispatch-tags is-sequence" role="group" aria-label="按顺序逐个尝试">
                <source-dispatch-tag v-for="tag in fallback.tags" :key="tag.id" v-bind="tagProps(tag)" />
                <button v-if="fallback.hidden || expanded.has('fallback')" type="button" class="dispatch-more" :aria-expanded="expanded.has('fallback')" :aria-label="fallback.hidden ? `显示其余 ${fallback.hidden} 个兜底音源` : '收起兜底音源'" @click="toggle('fallback')">{{ fallback.hidden ? `+${fallback.hidden}` : '收起' }}</button>
              </div>
            </div>
          </section>

          <div v-if="otherTags.length" class="dispatch-others">
            <button type="button" class="dispatch-others-toggle" :aria-expanded="expanded.has('others')" @click="toggle('others')"><glyph name="chevronRight" :size="13" />{{ otherTags.length }} 个不参与<span aria-hidden="true">{{ expanded.has('others') ? '收起' : '展开' }}</span></button>
            <div v-if="expanded.has('others')" class="dispatch-tags">
              <source-dispatch-tag v-for="tag in otherTags" :key="tag.id" v-bind="tagProps(tag)" />
            </div>
          </div>
        </div>
        <n-spin v-else-if="loading" class="dispatch-loading" size="small" />
      </template>
    </n-card>
  </section>
</template>
