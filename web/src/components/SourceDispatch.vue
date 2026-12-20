<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, reactive, ref, watch } from 'vue'
import { NAlert, NCard } from 'naive-ui'
import { api } from '../api'
import type { DispatchScope, RuntimeSettings, SettingsView, SourceInstance, SourcePlugin } from '../types'
import { useTask } from '../state/tasks'
import { platformName } from '../utils/format'
import {
  dispatchEntries,
  dispatchExcluded,
  dispatchLanes,
  dispatchParticipates,
  dispatchPatchBody,
  dispatchPlatformCounts,
  dispatchPlatforms,
  dispatchPreview,
  dispatchSameTarget,
  dispatchSummary,
  dispatchWithMove,
  type DispatchEntry,
  type DispatchLane,
  type DispatchTarget,
  type DispatchTierGroup,
} from '../utils/plugins'
import ErrorNotice from './ErrorNotice.vue'
import SourceDispatchCard from './SourceDispatchCard.vue'

const props = defineProps<{ plugins: SourcePlugin[] }>()
const emit = defineEmits<{ updated: [instance: SourceInstance] }>()
const { run, busy, error, retrySeconds } = useTask()
const scope = ref<DispatchScope>('default')
const pending = ref<{ id: string; scope: DispatchScope; target: DispatchTarget } | null>(null)
const platform = ref<string | null>(null)
const onlyActive = ref(false)
const keyword = ref('')
const collapsed = reactive<Record<string, boolean>>({})
const settings = ref<Pick<RuntimeSettings, 'sourceConcurrency' | 'sourceSelection'> | null>(null)
const canvas = ref<HTMLElement | null>(null)
const draggingId = ref<string | null>(null)
const hovered = ref<string | null>(null)

const defaultEntries = computed(() => dispatchWithMove(dispatchEntries(props.plugins, 'default'), pending.value))
const txEntries = computed(() => dispatchWithMove(dispatchEntries(props.plugins, 'tx'), pending.value))
const defaultSummary = computed(() => dispatchSummary(defaultEntries.value))
const txSummary = computed(() => dispatchSummary(txEntries.value))

const entries = computed(() => scope.value === 'tx' ? txEntries.value : defaultEntries.value)
const summary = computed(() => scope.value === 'tx' ? txSummary.value : defaultSummary.value)
const activePlatform = computed(() => scope.value === 'tx' ? 'tx' : platform.value)
const preview = computed(() => dispatchPreview(entries.value))
const platforms = computed(() => scope.value === 'tx' ? [] : dispatchPlatforms(entries.value, 'default'))
const platformCounts = computed(() => dispatchPlatformCounts(entries.value, scope.value))
const lanes = computed(() => dispatchLanes(entries.value, activePlatform.value))
const normalLane = computed(() => lanes.value[0]!)
const fallbackLane = computed(() => lanes.value[1]!)
const excludedEntries = computed(() => dispatchExcluded(entries.value))
const locked = computed(() => busy.value || retrySeconds.value > 0)
const dragged = computed(() => entries.value.find(entry => entry.instance.id === draggingId.value))
const hasFilterableDimmed = computed(() => Boolean(platform.value || summary.value.inactive > 0))
const query = computed(() => keyword.value.trim().toLowerCase())
const scopeName = computed(() => scope.value === 'tx' ? 'QQ 音乐' : '其他平台')
const settingsRequest = new AbortController()

const scopeTabs = computed<{ id: DispatchScope; label: string; active: number; total: number }[]>(() => [
  { id: 'default', label: '其他平台', active: defaultSummary.value.normal + defaultSummary.value.fallback, total: defaultSummary.value.total },
  { id: 'tx', label: 'QQ 音乐', active: txSummary.value.normal + txSummary.value.fallback, total: txSummary.value.total },
])

watch(scope, () => {
  platform.value = null
  clearDrag()
})
watch(platforms, available => { if (platform.value && !available.includes(platform.value)) platform.value = null })
watch(hasFilterableDimmed, canFilter => { if (!canFilter) onlyActive.value = false })

onMounted(async () => {
  try { settings.value = (await api<SettingsView>('/settings', { signal: settingsRequest.signal })).settings }
  catch { /* 设置仅作说明，读取失败不能阻断编排。 */ }
})
onUnmounted(() => settingsRequest.abort())

function targetKey(target: DispatchTarget): string {
  return target.enabled === false ? 'exclude' : `${target.role}:${target.tier}`
}
function clearDrag(): void { draggingId.value = null; hovered.value = null }
function isCollapsed(role: DispatchLane['role'], tier: number): boolean { return Boolean(collapsed[`${scope.value}:${role}:${tier}`]) }
function toggleCollapsed(role: DispatchLane['role'], tier: number): void { const key = `${scope.value}:${role}:${tier}`; collapsed[key] = !collapsed[key] }

interface VisibleCard { entry: DispatchEntry; order: number }
function matchesQuery(entry: DispatchEntry): boolean {
  const q = query.value
  if (!q) return true
  const hay = `${entry.instance.name} ${entry.plugin.name} ${entry.plugin.id}`.toLowerCase()
  return hay.includes(q)
}
function visibleCards(group: DispatchTierGroup): VisibleCard[] {
  const list: VisibleCard[] = []
  group.entries.forEach((entry, index) => {
    if (onlyActive.value && !dispatchParticipates(entry, activePlatform.value)) return
    if (!matchesQuery(entry)) return
    list.push({ entry, order: index + 1 })
  })
  return list
}
const visibleExcluded = computed(() => excludedEntries.value.filter(entry => !onlyActive.value && matchesQuery(entry)))

async function focusCard(id: string): Promise<void> {
  await nextTick()
  Array.from(canvas.value?.querySelectorAll<HTMLElement>('[data-dispatch-id]') ?? []).find(card => card.dataset.dispatchId === id)?.focus()
}
function move(entry: DispatchEntry, target: DispatchTarget, keyboard = false): void {
  const normalized: DispatchTarget = { role: target.role, tier: target.tier, enabled: target.enabled ?? true }
  if (locked.value || dispatchSameTarget(entry, normalized)) return
  clearDrag()
  const activeScope = entry.scope
  void run(async () => {
    // 仅覆盖当前分区的展示位置；失败时移除覆盖即可回到服务端位置。
    pending.value = { id: entry.instance.id, scope: activeScope, target: normalized }
    if (keyboard) void focusCard(entry.instance.id)
    try {
      const saved = await api<SourceInstance>(`/sources/instances/${encodeURIComponent(entry.instance.id)}`, {
        method: 'PATCH',
        body: dispatchPatchBody(activeScope, normalized),
      })
      emit('updated', saved)
      await nextTick()
    } finally {
      pending.value = null
      if (keyboard) await focusCard(entry.instance.id)
    }
  }, normalized.enabled ? `${activeScope === 'tx' ? 'QQ 音乐' : '其他平台'}调度编排已保存` : `已设为在${activeScope === 'tx' ? 'QQ 音乐' : '其他平台'}中不参与`)
}
function startDrag(event: DragEvent, entry: DispatchEntry): void {
  if (locked.value || !event.dataTransfer) { event.preventDefault(); return }
  event.dataTransfer.effectAllowed = 'move'
  event.dataTransfer.setData('text/plain', entry.instance.id)
  draggingId.value = entry.instance.id
}
function canDrop(target: DispatchTarget): boolean {
  return !locked.value && Boolean(dragged.value && !dispatchSameTarget(dragged.value, target))
}
function canDropExclude(): boolean {
  return !locked.value && Boolean(dragged.value && dragged.value.scopeEnabled)
}
function dragOver(event: DragEvent, target: DispatchTarget): void {
  if (!canDrop(target)) return
  event.preventDefault()
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'move'
  hovered.value = targetKey(target)
}
function dragOverExclude(event: DragEvent): void {
  if (!canDropExclude()) return
  event.preventDefault()
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'move'
  hovered.value = 'exclude'
}
function dragLeave(event: DragEvent): void {
  if (event.currentTarget instanceof Node && event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return
  hovered.value = null
}
function drop(event: DragEvent, target: DispatchTarget): void {
  event.preventDefault()
  const entry = dragged.value
  if (entry && canDrop(target)) move(entry, target)
  clearDrag()
}
function dropExclude(event: DragEvent): void {
  event.preventDefault()
  const entry = dragged.value
  if (entry && canDropExclude()) move(entry, { role: entry.role, tier: entry.tier, enabled: false })
  clearDrag()
}
function dropClass(target: DispatchTarget): Record<string, boolean> { return { 'can-drop': canDrop(target), 'is-over': hovered.value === targetKey(target) && canDrop(target) } }
function excludeDropClass(): Record<string, boolean> { return { 'can-drop': canDropExclude(), 'is-over': hovered.value === 'exclude' && canDropExclude() } }
function tierHint(lane: DispatchLane, group: DispatchTierGroup): string {
  if (!group.activeCount) return '暂无参与音源'
  if (group.activeCount === 1) return '单个音源'
  if (lane.role === 'fallback') return '按 #1 → #N（创建时间 / ID）依次尝试'
  return settings.value ? `同层并发（最多 ${settings.value.sourceConcurrency} 个）` : '同层同时请求'
}
function collapsedPreview(group: DispatchTierGroup): string {
  const names = group.entries.slice(0, 5).map(entry => entry.instance.name || '未命名实例')
  return group.entries.length > 5 ? `${names.join('、')} 等 ${group.entries.length} 个音源` : names.join('、')
}
</script>

<template>
  <section aria-labelledby="source-dispatch-title" class="source-dispatch-section">
    <div class="plugin-section-heading">
      <h2 id="source-dispatch-title">播放调度</h2>
      <span class="muted tabular">{{ scopeName }}：{{ summary.total }} 个音源 · 主力 {{ summary.normal }} · 兜底 {{ summary.fallback }}<template v-if="summary.excluded"> · 本区不参与 {{ summary.excluded }}</template><template v-else-if="summary.inactive"> · 未参与 {{ summary.inactive }}</template></span>
    </div>
    <n-card :bordered="false" class="dispatch-board" :class="{ 'is-dragging-any': draggingId !== null }">
      <div class="dispatch-scope-bar">
        <div class="dispatch-scope-tabs" role="tablist" aria-label="调度分区">
          <button
            v-for="tab in scopeTabs"
            :key="tab.id"
            type="button"
            role="tab"
            class="dispatch-scope-tab"
            :aria-selected="scope === tab.id"
            :class="{ 'is-selected': scope === tab.id }"
            @click="scope = tab.id"
          >
            <span>{{ tab.label }}</span>
            <span class="dispatch-filter-count tabular">{{ tab.active }}/{{ tab.total }}</span>
          </button>
        </div>
        <span class="dispatch-scope-note muted">
          {{ scope === 'tx' ? '仅控制 QQ 音乐（含跨平台换源到 QQ 音乐）的取链编排，与其他平台互不干扰' : '控制网易云、酷我、酷狗、咪咕等除 QQ 音乐外所有平台的取链编排' }}
        </span>
      </div>

      <div class="dispatch-board-heading">
        <div class="dispatch-board-title">
          <h3>{{ scopeName }} · 取链路径</h3>
          <span v-if="settings" class="dispatch-strategy-chip">
            {{ settings.sourceSelection === 'quality' ? '音质优先' : '速度优先' }} · 并发 ≤ {{ settings.sourceConcurrency }}
            <router-link to="/admin/settings">调整</router-link>
          </span>
        </div>
        <span class="dispatch-edit-hint">拖动卡片编排 · 或点「⋯」调整层级、角色与是否参与</span>
      </div>

      <div v-if="platforms.length || hasFilterableDimmed || summary.total >= 8" class="dispatch-controls">
        <div v-if="platforms.length" class="dispatch-filters" role="group" aria-label="按歌曲平台查看取链音源">
          <button type="button" :aria-pressed="platform === null" :class="{ 'is-selected': platform === null }" @click="platform = null">
            全部其他平台<span class="dispatch-filter-count tabular">{{ summary.normal + summary.fallback }}</span>
          </button>
          <button v-for="id in platforms" :key="id" type="button" :aria-pressed="platform === id" :class="{ 'is-selected': platform === id }" @click="platform = id">
            {{ platformName(id) }}<span class="dispatch-filter-count tabular">{{ platformCounts[id] ?? 0 }}</span>
          </button>
        </div>
        <div v-if="hasFilterableDimmed || summary.total >= 8" class="dispatch-tools">
          <button v-if="hasFilterableDimmed" type="button" class="dispatch-toggle" :aria-pressed="onlyActive" :class="{ 'is-selected': onlyActive }" @click="onlyActive = !onlyActive">
            仅看参与
          </button>
          <div v-if="summary.total >= 8" class="dispatch-search-wrap">
            <input v-model="keyword" type="search" class="dispatch-search" placeholder="筛选音源…" aria-label="按名称筛选调度卡片" />
            <button v-if="keyword" type="button" class="dispatch-search-clear" aria-label="清空筛选" @click="keyword = ''">×</button>
          </div>
        </div>
      </div>

      <p v-if="scope === 'default' && platform" class="dispatch-filter-note muted">
        当前高亮支持{{ platformName(platform) }}取链的音源；其他平台音源仍可能在换源阶段使用。
      </p>

      <n-alert v-if="preview.warning" type="warning" class="dispatch-alert">{{ preview.warning }}</n-alert>
      <error-notice :error="error" />
      <p v-if="retrySeconds" class="security-note muted" role="status">请在 {{ retrySeconds }} 秒后重试编排。</p>
      <p class="sr-only" role="status">当前分区：{{ scopeName }}。播放请求，先查链接缓存与换源结论缓存，命中直接播放。缓存未命中：{{ preview.text || '暂无可参与取链的音源' }}。各阶段全部失败才会无法播放。</p>

      <div ref="canvas" class="dispatch-stages" @keydown.esc="clearDrag">
        <!-- ① 播放请求 -->
        <div class="dispatch-stage-row dispatch-stage-node is-active">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">1</span>
          <div class="dispatch-node-pill">
            <strong>{{ scope === 'tx' ? 'QQ 音乐播放请求' : '其他平台播放请求' }}</strong>
            <span class="muted">先查链接缓存 / 换源结论缓存，命中直接播放；任一步取得可用链接即终止后续流程。</span>
          </div>
        </div>

        <div class="dispatch-stage-connector">
          <span class="dispatch-connector-mark" :class="{ 'is-active': normalLane.activeCount > 0 }" aria-hidden="true"></span>
          <span class="dispatch-connector-label">缓存未命中</span>
        </div>

        <!-- ② 主力泳道 -->
        <section class="dispatch-stage-row dispatch-stage-lane is-normal" :class="{ 'is-active': normalLane.activeCount > 0 }" aria-label="主力泳道">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">2</span>
          <div class="dispatch-stage-content">
            <header class="dispatch-stage-heading">
              <div class="dispatch-stage-heading-main">
                <h3>主力 · 同层同时请求</h3>
                <span class="dispatch-lane-count tabular">{{ normalLane.activeCount }} 个参与{{ activePlatform ? `${platformName(activePlatform)}取链` : '调度' }}</span>
              </div>
              <small class="muted">先匹配歌曲所在平台；同层按自适应评分阶梯对冲竞速，全部失败才进入下一层</small>
            </header>

            <div class="dispatch-lane-groups">
              <template v-for="(group, index) in normalLane.groups" :key="group.tier">
                <div
                  class="dispatch-tier"
                  :class="[dropClass({ role: 'normal', tier: group.tier, enabled: true }), { 'has-active': group.activeCount > 0, 'is-collapsed': isCollapsed('normal', group.tier) }]"
                  @dragenter="dragOver($event, { role: 'normal', tier: group.tier, enabled: true })"
                  @dragover="dragOver($event, { role: 'normal', tier: group.tier, enabled: true })"
                  @dragleave="dragLeave"
                  @drop="drop($event, { role: 'normal', tier: group.tier, enabled: true })"
                >
                  <div class="dispatch-tier-heading">
                    <div class="dispatch-tier-title">
                      <span class="dispatch-tier-badge tabular">第 {{ group.tier }} 层</span>
                      <span class="dispatch-tier-stat tabular">{{ group.activeCount }} / {{ group.entries.length }} 参与</span>
                      <span class="dispatch-tier-hint muted">{{ tierHint(normalLane, group) }}</span>
                    </div>
                    <button
                      v-if="group.entries.length > 10"
                      type="button"
                      class="dispatch-collapse-btn"
                      :aria-expanded="!isCollapsed('normal', group.tier)"
                      @click="toggleCollapsed('normal', group.tier)"
                    >
                      {{ isCollapsed('normal', group.tier) ? `展开 (${group.entries.length})` : '收起' }}
                    </button>
                  </div>

                  <p v-if="isCollapsed('normal', group.tier)" class="dispatch-collapsed-summary muted">{{ collapsedPreview(group) }}</p>
                  <template v-else>
                    <div v-if="visibleCards(group).length" class="dispatch-tier-cards">
                      <source-dispatch-card
                        v-for="item in visibleCards(group)"
                        :key="item.entry.instance.id"
                        :entry="item.entry"
                        :entries="entries"
                        :platform="activePlatform"
                        :locked="locked"
                        :saving="pending?.id === item.entry.instance.id && pending?.scope === scope"
                        :dragging="draggingId === item.entry.instance.id"
                        @move="move(item.entry, $event, true)"
                        @start-drag="startDrag($event, item.entry)"
                        @end-drag="clearDrag"
                      />
                    </div>
                    <p v-else class="dispatch-filtered-empty muted">当前筛选条件下隐藏了本层 {{ group.entries.length }} 个音源（仍可拖放卡片到此层）。</p>
                  </template>
                </div>

                <div
                  v-if="index < normalLane.groups.length - 1"
                  class="dispatch-tier-connector"
                  :class="{ 'is-active': group.activeCount > 0 && (normalLane.groups[index + 1]?.activeCount ?? 0) > 0 }"
                  aria-hidden="true"
                >
                  <i></i><span>全部失败 · 进入第 {{ normalLane.groups[index + 1]?.tier }} 层</span><i></i>
                </div>
              </template>

              <div
                v-if="normalLane.nextTier !== null"
                class="dispatch-new-tier"
                :class="[dropClass({ role: 'normal', tier: normalLane.nextTier, enabled: true }), { 'is-empty': !normalLane.groups.length }]"
                @dragenter="dragOver($event, { role: 'normal', tier: normalLane.nextTier, enabled: true })"
                @dragover="dragOver($event, { role: 'normal', tier: normalLane.nextTier, enabled: true })"
                @dragleave="dragLeave"
                @drop="drop($event, { role: 'normal', tier: normalLane.nextTier, enabled: true })"
              >
                <span class="dispatch-new-tier-plus" aria-hidden="true">＋</span>
                <strong>{{ normalLane.groups.length ? `新建第 ${normalLane.nextTier} 层` : '暂无主力音源' }}</strong>
                <span class="muted">{{ normalLane.groups.length ? '拖放卡片到这里，作为下一顺位层' : '拖放卡片到这里放入第 1 层，或用卡片「⋯」切换角色' }}</span>
              </div>
            </div>
          </div>
        </section>

        <div class="dispatch-stage-connector">
          <span class="dispatch-connector-mark" :class="{ 'is-active': normalLane.activeCount > 0 && summary.normal > 0 }" aria-hidden="true"></span>
          <span class="dispatch-connector-label">本平台主力全部失败</span>
        </div>

        <!-- ③ 其他平台换源 -->
        <section class="dispatch-stage-row dispatch-stage-node dispatch-stage-cross" :class="{ 'is-active': summary.normal > 0 }" aria-label="其他平台换源">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">3</span>
          <div class="dispatch-node-pill">
            <strong>其他平台换源</strong>
            <span class="muted">搜索其他平台同名歌曲，按目标平台所属分区的主力编排再试一轮；本平台近期持续失败时，换源会与本平台竞速。</span>
            <span v-if="!summary.normal" class="dispatch-stage-state muted">暂无可用主力</span>
          </div>
        </section>

        <div class="dispatch-stage-connector">
          <span class="dispatch-connector-mark" :class="{ 'is-active': summary.normal > 0 && fallbackLane.activeCount > 0 }" aria-hidden="true"></span>
          <span class="dispatch-connector-label">主力与换源均失败</span>
        </div>

        <!-- ④ 兜底泳道 -->
        <section class="dispatch-stage-row dispatch-stage-lane is-fallback" :class="{ 'is-active': fallbackLane.activeCount > 0 }" aria-label="兜底泳道">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">4</span>
          <div class="dispatch-stage-content">
            <header class="dispatch-stage-heading">
              <div class="dispatch-stage-heading-main">
                <h3>兜底 · 逐个依次尝试</h3>
                <span class="dispatch-lane-count tabular">{{ fallbackLane.activeCount }} 个参与{{ activePlatform ? `${platformName(activePlatform)}取链` : '调度' }}</span>
              </div>
              <small class="muted">不竞速，每个实例按 #1 → #N 顺位试完整条音质链再轮到下一个</small>
            </header>

            <div class="dispatch-lane-groups">
              <template v-for="(group, index) in fallbackLane.groups" :key="group.tier">
                <div
                  class="dispatch-tier is-fallback"
                  :class="[dropClass({ role: 'fallback', tier: group.tier, enabled: true }), { 'has-active': group.activeCount > 0, 'is-collapsed': isCollapsed('fallback', group.tier) }]"
                  @dragenter="dragOver($event, { role: 'fallback', tier: group.tier, enabled: true })"
                  @dragover="dragOver($event, { role: 'fallback', tier: group.tier, enabled: true })"
                  @dragleave="dragLeave"
                  @drop="drop($event, { role: 'fallback', tier: group.tier, enabled: true })"
                >
                  <div class="dispatch-tier-heading">
                    <div class="dispatch-tier-title">
                      <span class="dispatch-tier-badge is-fallback tabular">第 {{ group.tier }} 层</span>
                      <span class="dispatch-tier-stat tabular">{{ group.activeCount }} / {{ group.entries.length }} 参与</span>
                      <span class="dispatch-tier-hint muted">{{ tierHint(fallbackLane, group) }}</span>
                    </div>
                    <button
                      v-if="group.entries.length > 10"
                      type="button"
                      class="dispatch-collapse-btn"
                      :aria-expanded="!isCollapsed('fallback', group.tier)"
                      @click="toggleCollapsed('fallback', group.tier)"
                    >
                      {{ isCollapsed('fallback', group.tier) ? `展开 (${group.entries.length})` : '收起' }}
                    </button>
                  </div>

                  <p v-if="isCollapsed('fallback', group.tier)" class="dispatch-collapsed-summary muted">{{ collapsedPreview(group) }}</p>
                  <template v-else>
                    <div v-if="visibleCards(group).length" class="dispatch-tier-cards">
                      <source-dispatch-card
                        v-for="item in visibleCards(group)"
                        :key="item.entry.instance.id"
                        :entry="item.entry"
                        :entries="entries"
                        :platform="activePlatform"
                        :locked="locked"
                        :saving="pending?.id === item.entry.instance.id && pending?.scope === scope"
                        :dragging="draggingId === item.entry.instance.id"
                        :order="item.order"
                        @move="move(item.entry, $event, true)"
                        @start-drag="startDrag($event, item.entry)"
                        @end-drag="clearDrag"
                      />
                    </div>
                    <p v-else class="dispatch-filtered-empty muted">当前筛选条件下隐藏了本层 {{ group.entries.length }} 个音源（仍可拖放卡片到此层）。</p>
                  </template>
                </div>

                <div
                  v-if="index < fallbackLane.groups.length - 1"
                  class="dispatch-tier-connector is-fallback"
                  :class="{ 'is-active': group.activeCount > 0 && (fallbackLane.groups[index + 1]?.activeCount ?? 0) > 0 }"
                  aria-hidden="true"
                >
                  <i></i><span>全部失败 · 进入第 {{ fallbackLane.groups[index + 1]?.tier }} 层</span><i></i>
                </div>
              </template>

              <div
                v-if="fallbackLane.nextTier !== null"
                class="dispatch-new-tier is-fallback"
                :class="[dropClass({ role: 'fallback', tier: fallbackLane.nextTier, enabled: true }), { 'is-empty': !fallbackLane.groups.length }]"
                @dragenter="dragOver($event, { role: 'fallback', tier: fallbackLane.nextTier, enabled: true })"
                @dragover="dragOver($event, { role: 'fallback', tier: fallbackLane.nextTier, enabled: true })"
                @dragleave="dragLeave"
                @drop="drop($event, { role: 'fallback', tier: fallbackLane.nextTier, enabled: true })"
              >
                <span class="dispatch-new-tier-plus" aria-hidden="true">＋</span>
                <strong>{{ fallbackLane.groups.length ? `新建第 ${fallbackLane.nextTier} 层` : '暂无兜底音源' }}</strong>
                <span class="muted">{{ fallbackLane.groups.length ? '拖放卡片到这里，作为下一兜底层' : '拖放卡片到这里放入第 1 层，或用卡片「⋯」切换角色' }}</span>
              </div>
            </div>
          </div>
        </section>

        <div class="dispatch-stage-connector">
          <span class="dispatch-connector-mark" :class="{ 'is-active': fallbackLane.activeCount > 0 }" aria-hidden="true"></span>
          <span class="dispatch-connector-label">全部失败</span>
        </div>

        <!-- ⑤ 无法播放 -->
        <div class="dispatch-stage-row dispatch-stage-node dispatch-stage-end">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">5</span>
          <div class="dispatch-node-pill">
            <strong>无法播放</strong>
            <span class="muted">所有可用路径均失败。</span>
          </div>
        </div>
      </div>

      <!-- 单边排除区（独立于取链路径之外） -->
      <section
        class="dispatch-excluded-zone"
        :class="[excludeDropClass(), { 'has-items': excludedEntries.length > 0 }]"
        :aria-label="`${scopeName}不参与音源`"
        @dragenter="dragOverExclude"
        @dragover="dragOverExclude"
        @dragleave="dragLeave"
        @drop="dropExclude"
      >
        <div class="dispatch-excluded-heading">
          <div class="dispatch-tier-title">
            <span class="dispatch-tier-badge is-excluded tabular">{{ scopeName }}不参与</span>
            <span class="dispatch-tier-stat tabular">{{ excludedEntries.length }} 个音源</span>
            <span class="dispatch-tier-hint muted">仅在{{ scopeName }}中跳过，不影响{{ scope === 'tx' ? '其他平台' : 'QQ 音乐' }}；拖动卡片进来即可单边排除</span>
          </div>
        </div>
        <div v-if="visibleExcluded.length" class="dispatch-tier-cards">
          <source-dispatch-card
            v-for="entry in visibleExcluded"
            :key="entry.instance.id"
            :entry="entry"
            :entries="entries"
            :platform="activePlatform"
            :locked="locked"
            :saving="pending?.id === entry.instance.id && pending?.scope === scope"
            :dragging="draggingId === entry.instance.id"
            @move="move(entry, $event, true)"
            @start-drag="startDrag($event, entry)"
            @end-drag="clearDrag"
          />
        </div>
        <p v-else-if="excludedEntries.length" class="dispatch-filtered-empty muted">
          当前筛选条件下隐藏了 {{ excludedEntries.length }} 个本分区不参与音源。
        </p>
        <p v-else class="dispatch-excluded-empty muted">
          暂无单边排除的音源；拖放卡片到这里或点卡片「⋯」即可在{{ scopeName }}中停用。
        </p>
      </section>

      <div class="dispatch-board-footer muted">
        <div class="dispatch-legend">
          <span><i class="dispatch-legend-line is-normal" aria-hidden="true"></i>主力</span>
          <span><i class="dispatch-legend-line is-fallback" aria-hidden="true"></i>兜底</span>
          <span><i class="dispatch-legend-line is-dashed" aria-hidden="true"></i>未参与 / 单边排除</span>
        </div>
        <span>{{ busy ? '正在保存编排…' : '修改即时保存 · 两份分区编排独立生效' }}</span>
      </div>
      <p v-if="settings?.sourceSelection === 'quality'" class="dispatch-strategy-note muted">
        音质优先：同层先试更高音质音源，取得结果后会短暂等待更高音质；实际结果取决于歌曲与音源可用音质。
      </p>
    </n-card>
  </section>
</template>
