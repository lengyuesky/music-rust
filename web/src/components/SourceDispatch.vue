<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, reactive, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { NAlert, NButton, NCard, NDrawer, NDrawerContent, NEmpty, NTag } from 'naive-ui'
import { api, ApiError, asApiError } from '../api'
import type { RuntimeSettings, SettingsView, SourceInstance, SourcePlugin } from '../types'
import { useDrawerWidth, useTask } from '../state/tasks'
import { label, platformName, statusType } from '../utils/format'
import {
  dispatchActiveCount,
  dispatchCanMove,
  dispatchEntries,
  dispatchLanes,
  dispatchMatches,
  dispatchInstanceParticipates,
  dispatchPlatformCounts,
  dispatchPlatforms,
  dispatchPreview,
  dispatchQualityShort,
  dispatchSaveMove,
  dispatchSummary,
  dispatchSupportsPlatform,
  dispatchWithMove,
  pluginDetailPath,
  sourceCapabilityGroups,
  sourceInstanceMetadata,
  type DispatchEntry,
  type DispatchLane,
  type DispatchTarget,
  type DispatchTierGroup,
} from '../utils/plugins'
import ErrorNotice from './ErrorNotice.vue'
import SourceDispatchCard from './SourceDispatchCard.vue'

const props = defineProps<{ plugins: SourcePlugin[] }>()
const emit = defineEmits<{ updated: [instance: SourceInstance] }>()
const router = useRouter()
const drawerWidth = useDrawerWidth(680)
const selectedId = ref<string | null>(null)
const { run, busy, error, retrySeconds } = useTask()
const pending = ref<{ id: string; target: DispatchTarget } | null>(null)
const platform = ref<string | null>(null)
const onlyActive = ref(false)
const keyword = ref('')
const collapsed = reactive<Record<string, boolean>>({})
const settings = ref<Pick<RuntimeSettings, 'sourceConcurrency' | 'sourceSelection'> | null>(null)
const canvas = ref<HTMLElement | null>(null)
const draggingId = ref<string | null>(null)
const hovered = ref<string | null>(null)

const entries = computed(() => dispatchWithMove(dispatchEntries(props.plugins), pending.value))
const summary = computed(() => dispatchSummary(entries.value))
const preview = computed(() => dispatchPreview(entries.value))
const platforms = computed(() => dispatchPlatforms(entries.value))
const platformCounts = computed(() => dispatchPlatformCounts(entries.value))
const lanes = computed(() => dispatchLanes(entries.value, platform.value))
const normalLane = computed(() => lanes.value[0]!)
const fallbackLane = computed(() => lanes.value[1]!)
const fallbackOrders = computed(() => new Map(fallbackLane.value.groups.flatMap(group => group.entries).map((entry, index) => [entry.plugin.id, index + 1])))
const locked = computed(() => busy.value || pending.value !== null || retrySeconds.value > 0)
const dragged = computed(() => entries.value.find(entry => entry.plugin.id === draggingId.value))
const selected = computed(() => entries.value.find(entry => entry.plugin.id === selectedId.value) ?? null)
const instanceRows = computed(() => selected.value?.instances.map(item => ({ ...item, script: sourceInstanceMetadata(item.instance), capabilityGroups: sourceCapabilityGroups(item.instance.capabilities), participating: dispatchInstanceParticipates(item, platform.value), unsupported: Boolean(platform.value && !dispatchSupportsPlatform(item.instance, platform.value)) })) ?? [])
const runtimeNormal = computed(() => entries.value.some(entry => entry.instances.some(item => item.role === 'normal' && !item.inactive)))
const settingsRequest = new AbortController()

watch(platforms, available => { if (platform.value && !available.includes(platform.value)) platform.value = null })
watch(selected, entry => { if (!entry) selectedId.value = null })

onMounted(async () => {
  try { settings.value = (await api<SettingsView>('/settings', { signal: settingsRequest.signal })).settings }
  catch { /* 设置仅作说明，读取失败不能阻断编排。 */ }
})
onUnmounted(() => settingsRequest.abort())

function targetKey(target: DispatchTarget): string { return `${target.role}:${target.tier}` }
function clearDrag(): void { draggingId.value = null; hovered.value = null }
function isCollapsed(role: DispatchLane['role'], tier: number): boolean { return Boolean(collapsed[`${role}:${tier}`]) }
function toggleCollapsed(role: DispatchLane['role'], tier: number): void { const key = `${role}:${tier}`; collapsed[key] = !collapsed[key] }

interface VisibleCard { entry: DispatchEntry; order: number }
function visibleCards(group: DispatchTierGroup): VisibleCard[] {
  return group.entries.map(entry => ({ entry, order: fallbackOrders.value.get(entry.plugin.id) ?? 0 }))
    .filter(({ entry }) => dispatchMatches(entry, keyword.value, onlyActive.value, platform.value))
}

async function focusCard(id: string): Promise<void> {
  await nextTick()
  Array.from(canvas.value?.querySelectorAll<HTMLElement>('[data-dispatch-id]') ?? []).find(card => card.dataset.dispatchId === id)?.focus()
}
function openPlugin(entry: DispatchEntry): void { clearDrag(); selectedId.value = entry.plugin.id }
function enterSettings(entry: DispatchEntry): void { void router.push(pluginDetailPath({ id: entry.plugin.id, kind: 'source' })) }
function move(entry: DispatchEntry, target: DispatchTarget, keyboard = false): void {
  if (locked.value || !dispatchCanMove(entry, target)) return
  clearDrag()
  void run(async () => {
    // 插件整体乐观移动；每个成功结果立即同步父组件，最终移除覆盖后保留真实的局部结果。
    pending.value = { id: entry.plugin.id, target }
    if (keyboard && !selected.value) void focusCard(entry.plugin.id)
    try {
      const result = await dispatchSaveMove(entry, target,
        (instance, body) => api<SourceInstance>(`/sources/instances/${encodeURIComponent(instance.id)}`, { method: 'PATCH', body }),
        instance => emit('updated', instance))
      if (result.failures.length) {
        const failures = result.failures.map(item => ({ ...item, error: asApiError(item.cause) }))
        const problem = failures.reduce((latest, item) => item.error.retryAt > latest.retryAt ? item.error : latest, failures[0]!.error)
        const detail = failures.slice(0, 3).map(item => `${item.instance.name || item.instance.id}：${item.error.message}`).join('；')
        throw new ApiError({ code: problem.code, message: `编排未完全保存：${result.saved} 个实例成功、${failures.length} 个失败。成功更新已保留；${detail}${failures.length > 3 ? '；其余失败实例可重试' : ''}`, retryAfterMs: Math.max(0, problem.retryAt - Date.now()) }, problem.status)
      }
    } finally {
      // 等待逐项 updated 的父组件回写，不能让清理覆盖抢在服务端结果之前。
      await nextTick()
      pending.value = null
      if (keyboard && !selected.value) await focusCard(entry.plugin.id)
    }
  }, '插件下所有实例的调度编排已保存')
}
function startDrag(event: DragEvent, entry: DispatchEntry): void {
  if (locked.value || !entry.instances.length || !event.dataTransfer) { event.preventDefault(); return }
  event.dataTransfer.effectAllowed = 'move'
  event.dataTransfer.setData('text/plain', entry.plugin.id)
  draggingId.value = entry.plugin.id
}
function canDrop(target: DispatchTarget): boolean { return !locked.value && Boolean(dragged.value && dispatchCanMove(dragged.value, target)) }
function dragOver(event: DragEvent, target: DispatchTarget): void {
  if (!canDrop(target)) return
  event.preventDefault()
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'move'
  hovered.value = targetKey(target)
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
function dropClass(target: DispatchTarget): Record<string, boolean> { return { 'can-drop': canDrop(target), 'is-over': hovered.value === targetKey(target) && canDrop(target) } }
function tierHint(lane: DispatchLane, group: DispatchTierGroup): string {
  if (!group.activeCount) return '暂无参与插件'
  if (lane.role === 'fallback') return '按插件归属排序，实际逐实例依次尝试'
  return settings.value ? `实例同层并发（最多 ${settings.value.sourceConcurrency} 个）` : '实例同层同时请求'
}
function collapsedPreview(group: DispatchTierGroup): string {
  const names = group.entries.slice(0, 5).map(entry => entry.plugin.name || entry.plugin.id)
  return group.entries.length > 5 ? `${names.join('、')} 等 ${group.entries.length} 个插件` : names.join('、')
}
</script>

<template>
  <section aria-labelledby="source-dispatch-title" class="source-dispatch-section">
    <div class="plugin-section-heading">
      <h2 id="source-dispatch-title">播放调度</h2>
      <span class="muted tabular">{{ summary.total }} 个音源插件 · {{ summary.instances }} 个实例 · 主力插件 {{ summary.normal }} · 兜底插件 {{ summary.fallback }}<template v-if="summary.inactive"> · 未参与 {{ summary.inactive }}</template></span>
    </div>
    <n-card :bordered="false" class="dispatch-board" :class="{ 'is-dragging-any': draggingId !== null }">
      <div class="dispatch-board-heading">
        <div class="dispatch-board-title">
          <h3>取链路径</h3>
          <span v-if="settings" class="dispatch-strategy-chip">
            {{ settings.sourceSelection === 'quality' ? '音质优先' : '速度优先' }} · 并发 ≤ {{ settings.sourceConcurrency }}
            <router-link to="/admin/settings">调整</router-link>
          </span>
        </div>
        <span class="dispatch-edit-hint">点击插件查看音源 · 拖动或点「⋯」统一编排</span>
      </div>

      <div class="dispatch-controls">
        <div class="dispatch-filters" role="group" aria-label="按歌曲平台查看取链音源">
          <button type="button" :aria-pressed="platform === null" :class="{ 'is-selected': platform === null }" @click="platform = null">
            全部平台<span class="dispatch-filter-count tabular">{{ summary.normal + summary.fallback }}</span>
          </button>
          <button v-for="id in platforms" :key="id" type="button" :aria-pressed="platform === id" :class="{ 'is-selected': platform === id }" @click="platform = id">
            {{ platformName(id) }}<span class="dispatch-filter-count tabular">{{ platformCounts[id] ?? 0 }}</span>
          </button>
        </div>
        <div class="dispatch-tools">
          <button type="button" class="dispatch-toggle" :aria-pressed="onlyActive" :class="{ 'is-selected': onlyActive }" @click="onlyActive = !onlyActive">
            仅看参与
          </button>
          <div class="dispatch-search-wrap">
            <input v-model="keyword" type="search" class="dispatch-search" placeholder="筛选插件或音源…" aria-label="按插件名称、ID 或音源名称筛选调度卡片" />
            <button v-if="keyword" type="button" class="dispatch-search-clear" aria-label="清空筛选" @click="keyword = ''">×</button>
          </div>
        </div>
      </div>

      <p v-if="platform" class="dispatch-filter-note muted">
        当前高亮支持{{ platformName(platform) }}取链的插件；数字为可参与插件数，其他平台音源仍可能在换源阶段使用。
      </p>

      <n-alert v-if="preview.warning" type="warning" class="dispatch-alert">{{ preview.warning }}</n-alert>
      <error-notice :error="error" />
      <p v-if="retrySeconds" class="security-note muted" role="status">请在 {{ retrySeconds }} 秒后重试编排。</p>
      <p class="sr-only" role="status">播放请求，先查链接缓存与换源结论缓存，命中直接播放。缓存未命中：{{ preview.text || '暂无可参与取链的音源' }}。各阶段全部失败才会无法播放。{{ platform ? `当前高亮${platformName(platform)}取链能力。` : '' }}</p>

      <div ref="canvas" class="dispatch-stages" @keydown.esc="clearDrag">
        <!-- ① 播放请求 -->
        <div class="dispatch-stage-row dispatch-stage-node is-active">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">1</span>
          <div class="dispatch-node-pill">
            <strong>播放请求</strong>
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
                <span class="dispatch-lane-count tabular">{{ normalLane.activeCount }} 个插件参与{{ platform ? `${platformName(platform)}取链` : '调度' }}</span>
              </div>
              <small class="muted">先匹配歌曲所在平台；同层按并发上限竞速，全部失败才进入下一层</small>
            </header>

            <div class="dispatch-lane-groups">
              <template v-for="(group, index) in normalLane.groups" :key="group.tier">
                <div
                  class="dispatch-tier"
                  :class="[dropClass({ role: 'normal', tier: group.tier }), { 'has-active': group.activeCount > 0, 'is-collapsed': isCollapsed('normal', group.tier) }]"
                  @dragenter="dragOver($event, { role: 'normal', tier: group.tier })"
                  @dragover="dragOver($event, { role: 'normal', tier: group.tier })"
                  @dragleave="dragLeave"
                  @drop="drop($event, { role: 'normal', tier: group.tier })"
                >
                  <div class="dispatch-tier-heading">
                    <div class="dispatch-tier-title">
                      <span class="dispatch-tier-badge tabular">第 {{ group.tier }} 层</span>
                      <span class="dispatch-tier-stat tabular">{{ group.activeCount }} / {{ group.entries.length }} 插件参与</span>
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
                        :key="item.entry.plugin.id"
                        :entry="item.entry"
                        :entries="entries"
                        :platform="platform"
                        :locked="locked"
                        :saving="pending?.id === item.entry.plugin.id"
                        :dragging="draggingId === item.entry.plugin.id"
                        @open="openPlugin(item.entry)"
                        @move="move(item.entry, $event, true)"
                        @start-drag="startDrag($event, item.entry)"
                        @end-drag="clearDrag"
                      />
                    </div>
                    <p v-else class="dispatch-filtered-empty muted">当前筛选条件下隐藏了本层 {{ group.entries.length }} 个插件（仍可拖放卡片到此层）。</p>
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
                :class="[dropClass({ role: 'normal', tier: normalLane.nextTier }), { 'is-empty': !normalLane.groups.length }]"
                @dragenter="dragOver($event, { role: 'normal', tier: normalLane.nextTier })"
                @dragover="dragOver($event, { role: 'normal', tier: normalLane.nextTier })"
                @dragleave="dragLeave"
                @drop="drop($event, { role: 'normal', tier: normalLane.nextTier })"
              >
                <span class="dispatch-new-tier-plus" aria-hidden="true">＋</span>
                <strong>{{ normalLane.groups.length ? `新建第 ${normalLane.nextTier} 层` : '暂无主力音源' }}</strong>
                <span class="muted">{{ normalLane.groups.length ? '拖放卡片到这里，作为下一顺位层' : '拖放卡片到这里放入第 1 层，或用卡片「⋯」切换角色' }}</span>
              </div>
            </div>
          </div>
        </section>

        <div class="dispatch-stage-connector">
          <span class="dispatch-connector-mark" :class="{ 'is-active': normalLane.activeCount > 0 && runtimeNormal }" aria-hidden="true"></span>
          <span class="dispatch-connector-label">本平台主力全部失败</span>
        </div>

        <!-- ③ 其他平台换源 -->
        <section class="dispatch-stage-row dispatch-stage-node dispatch-stage-cross" :class="{ 'is-active': runtimeNormal }" aria-label="其他平台换源">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">3</span>
          <div class="dispatch-node-pill">
            <strong>其他平台换源</strong>
            <span class="muted">搜索其他平台同名歌曲，用主力再试一轮；本平台近期持续失败时，换源会与本平台竞速。</span>
            <span v-if="!runtimeNormal" class="dispatch-stage-state muted">暂无可用主力</span>
          </div>
        </section>

        <div class="dispatch-stage-connector">
          <span class="dispatch-connector-mark" :class="{ 'is-active': runtimeNormal && fallbackLane.activeCount > 0 }" aria-hidden="true"></span>
          <span class="dispatch-connector-label">主力与换源均失败</span>
        </div>

        <!-- ④ 兜底泳道 -->
        <section class="dispatch-stage-row dispatch-stage-lane is-fallback" :class="{ 'is-active': fallbackLane.activeCount > 0 }" aria-label="兜底泳道">
          <span class="dispatch-stage-marker tabular" aria-hidden="true">4</span>
          <div class="dispatch-stage-content">
            <header class="dispatch-stage-heading">
              <div class="dispatch-stage-heading-main">
                <h3>兜底 · 逐个依次尝试</h3>
                <span class="dispatch-lane-count tabular">{{ fallbackLane.activeCount }} 个插件参与{{ platform ? `${platformName(platform)}取链` : '调度' }}</span>
              </div>
              <small class="muted">插件顺位仅为概览；实际按实例的角色、层级与创建时间逐个尝试，不竞速</small>
            </header>

            <div class="dispatch-lane-groups">
              <template v-for="(group, index) in fallbackLane.groups" :key="group.tier">
                <div
                  class="dispatch-tier is-fallback"
                  :class="[dropClass({ role: 'fallback', tier: group.tier }), { 'has-active': group.activeCount > 0, 'is-collapsed': isCollapsed('fallback', group.tier) }]"
                  @dragenter="dragOver($event, { role: 'fallback', tier: group.tier })"
                  @dragover="dragOver($event, { role: 'fallback', tier: group.tier })"
                  @dragleave="dragLeave"
                  @drop="drop($event, { role: 'fallback', tier: group.tier })"
                >
                  <div class="dispatch-tier-heading">
                    <div class="dispatch-tier-title">
                      <span class="dispatch-tier-badge is-fallback tabular">第 {{ group.tier }} 层</span>
                      <span class="dispatch-tier-stat tabular">{{ group.activeCount }} / {{ group.entries.length }} 插件参与</span>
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
                        :key="item.entry.plugin.id"
                        :entry="item.entry"
                        :entries="entries"
                        :platform="platform"
                        :locked="locked"
                        :saving="pending?.id === item.entry.plugin.id"
                        :dragging="draggingId === item.entry.plugin.id"
                        :order="item.order"
                        @open="openPlugin(item.entry)"
                        @move="move(item.entry, $event, true)"
                        @start-drag="startDrag($event, item.entry)"
                        @end-drag="clearDrag"
                      />
                    </div>
                    <p v-else class="dispatch-filtered-empty muted">当前筛选条件下隐藏了本层 {{ group.entries.length }} 个插件（仍可拖放卡片到此层）。</p>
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
                :class="[dropClass({ role: 'fallback', tier: fallbackLane.nextTier }), { 'is-empty': !fallbackLane.groups.length }]"
                @dragenter="dragOver($event, { role: 'fallback', tier: fallbackLane.nextTier })"
                @dragover="dragOver($event, { role: 'fallback', tier: fallbackLane.nextTier })"
                @dragleave="dragLeave"
                @drop="drop($event, { role: 'fallback', tier: fallbackLane.nextTier })"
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

      <div class="dispatch-board-footer muted">
        <div class="dispatch-legend">
          <span><i class="dispatch-legend-line is-normal" aria-hidden="true"></i>主力</span>
          <span><i class="dispatch-legend-line is-fallback" aria-hidden="true"></i>兜底</span>
          <span><i class="dispatch-legend-line is-dashed" aria-hidden="true"></i>未参与 / 不支持当前平台</span>
        </div>
        <span>{{ busy ? '正在保存编排…' : '修改即时保存 · 拖放仅调整角色与层级，不改变同层内顺序' }}</span>
      </div>
      <p class="dispatch-strategy-note muted">每张卡片代表一个音源插件，按最靠前参与实例归属；跨层插件的实际调度仍按各实例执行。拖动会统一该插件全部实例，空插件需先配置实例。</p>
      <p v-if="settings?.sourceSelection === 'quality'" class="dispatch-strategy-note muted">
        音质优先：同层先试更高音质音源，取得结果后会短暂等待更高音质；实际结果取决于歌曲与音源可用音质。
      </p>
    </n-card>

    <n-drawer class="dispatch-plugin-drawer" :show="selected !== null" :width="drawerWidth" @update:show="value => { if (!value) selectedId = null }">
      <n-drawer-content :title="`具体音源 · ${selected?.plugin.name || selected?.plugin.id || ''}`" closable>
        <div v-if="selected" class="dispatch-board dispatch-detail">
          <header class="dispatch-detail-header">
            <div class="dispatch-detail-title">
              <h3>{{ selected.plugin.name || selected.plugin.id }}</h3>
              <span class="muted">{{ selected.plugin.version ? `v${selected.plugin.version.replace(/^v/i, '')}` : '版本未知' }}</span>
            </div>
            <code class="dispatch-detail-id muted">{{ selected.plugin.id }}</code>
            <div class="dispatch-detail-tags">
              <n-tag size="small" :type="statusType(selected.plugin.enabled ? selected.plugin.state : 'disabled')">{{ label(selected.plugin.enabled ? selected.plugin.state : 'disabled') }}</n-tag>
              <n-tag size="small" :type="selected.role === 'normal' ? 'info' : 'warning'">{{ selected.role === 'normal' ? '主力' : '兜底' }} · 第 {{ selected.tier }} 层</n-tag>
              <span class="muted">{{ dispatchActiveCount(selected, platform) }} / {{ selected.instances.length }} 个实例参与{{ platform ? platformName(platform) : '调度' }}</span>
            </div>
            <p v-if="selected.plugin.description" class="dispatch-detail-description muted">{{ selected.plugin.description }}</p>
            <n-button size="small" type="primary" secondary @click="enterSettings(selected)">进入插件设置</n-button>
          </header>

          <error-notice :error="error" />
          <p v-if="retrySeconds" class="muted" role="status">请在 {{ retrySeconds }} 秒后重试编排。</p>
          <n-alert v-if="selected.mixed" type="warning" class="dispatch-alert">
            实例跨层分布，看板归属为最靠前参与实例的位置；实际调度以各实例为准。
            <n-button size="small" class="dispatch-detail-unify" :loading="pending?.id === selected.plugin.id" :disabled="locked" @click="move(selected, { role: selected.role, tier: selected.tier })">统一所有实例到当前层</n-button>
          </n-alert>
          <p v-if="selected.inactive && selected.instances.length" class="dispatch-detail-notice muted">{{ selected.inactive }}</p>

          <div v-if="instanceRows.length" class="dispatch-detail-instances" role="list" aria-label="按调度顺位排序的具体音源实例">
            <article v-for="(item, index) in instanceRows" :key="item.instance.id" class="source-instance-card dispatch-detail-instance" role="listitem">
              <header class="source-instance-card-header">
                <div class="source-instance-card-main">
                  <div class="dispatch-detail-title">
                    <span class="dispatch-detail-order tabular">{{ index + 1 }}</span>
                    <strong class="source-instance-card-title">{{ item.instance.name || '未命名实例' }}</strong>
                  </div>
                  <small class="muted">{{ item.script.summary }}</small>
                  <small v-if="item.script.scriptName" class="muted">脚本：{{ item.script.scriptName }}</small>
                </div>
              </header>
              <div class="dispatch-detail-tags">
                <n-tag size="small" :type="item.instance.enabled ? 'success' : 'default'">{{ item.instance.enabled ? '已启用' : '已停用' }}</n-tag>
                <n-tag size="small" :type="statusType(item.instance.state)">{{ label(item.instance.state) }}</n-tag>
                <n-tag size="small" :type="item.role === 'normal' ? 'info' : 'warning'">{{ item.role === 'normal' ? '主力' : '兜底' }} · 第 {{ item.tier }} 层</n-tag>
              </div>
              <p class="dispatch-detail-notice muted">{{ item.inactive || (item.unsupported && platform ? `不支持当前筛选平台：${platformName(platform)}` : item.participating ? '参与当前调度' : '未参与当前调度') }}</p>
              <p v-if="item.inactive && item.unsupported && platform" class="dispatch-detail-notice muted">不支持当前筛选平台：{{ platformName(platform) }}</p>
              <p v-if="item.script.description" class="dispatch-detail-description muted">{{ item.script.description }}</p>
              <p v-if="item.instance.error" class="source-instance-error">{{ item.instance.error }}</p>
              <div v-if="item.capabilityGroups.length" class="capability-groups" aria-label="支持的平台、音质与能力">
                <div v-for="group in item.capabilityGroups" :key="group.key" class="capability-group" :class="{ 'is-selected': platform && group.platforms.includes(platform) }">
                  <span class="capability-platforms">{{ group.platforms.map(id => platformName(id)).join(' · ') }}</span>
                  <span class="capability-qualities">{{ group.qualities.map(dispatchQualityShort).join(' / ') || '音质未知' }}</span>
                  <span v-if="group.actions.length" class="capability-actions">{{ group.actions.map(label).join(' / ') }}</span>
                </div>
              </div>
              <p v-else class="source-instance-no-capability muted">未声明支持的平台与能力</p>
            </article>
          </div>
          <n-empty v-else description="尚未配置音源实例" class="dispatch-detail-empty">
            <template #extra>
              <p class="muted">{{ selected.plugin.source.instances === 'single' ? '插件就绪后，宿主会自动创建唯一实例。可进入设置检查配置。' : '为这个插件配置具体音源后，即可参与播放调度。' }}</p>
              <n-button type="primary" @click="enterSettings(selected)">前往配置实例</n-button>
            </template>
          </n-empty>
        </div>
      </n-drawer-content>
    </n-drawer>
  </section>
</template>
