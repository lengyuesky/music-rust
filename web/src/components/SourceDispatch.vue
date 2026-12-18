<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { NAlert, NCard } from 'naive-ui'
import { api } from '../api'
import type { RuntimeSettings, SettingsView, SourceInstance, SourcePlugin } from '../types'
import { useTask } from '../state/tasks'
import { platformName } from '../utils/format'
import { dispatchEntries, dispatchLanes, dispatchPlatforms, dispatchPreview, dispatchSameTarget, dispatchSummary, dispatchWithMove, type DispatchEntry, type DispatchLane, type DispatchTarget, type DispatchTierGroup } from '../utils/plugins'
import ErrorNotice from './ErrorNotice.vue'
import SourceDispatchCard from './SourceDispatchCard.vue'

const props = defineProps<{ plugins: SourcePlugin[] }>()
const emit = defineEmits<{ updated: [instance: SourceInstance] }>()
const { run, busy, error, retrySeconds } = useTask()
const pending = ref<{ id: string; target: DispatchTarget } | null>(null)
const platform = ref<string | null>(null)
const settings = ref<Pick<RuntimeSettings, 'sourceConcurrency' | 'sourceSelection'> | null>(null)
const canvas = ref<HTMLElement | null>(null)
const draggingId = ref<string | null>(null)
const hovered = ref<string | null>(null)
const entries = computed(() => dispatchWithMove(dispatchEntries(props.plugins), pending.value))
const summary = computed(() => dispatchSummary(entries.value))
const preview = computed(() => dispatchPreview(entries.value))
const platforms = computed(() => dispatchPlatforms(entries.value))
const lanes = computed(() => dispatchLanes(entries.value, platform.value))
const normalLane = computed(() => lanes.value[0]!)
const fallbackLane = computed(() => lanes.value[1]!)
const locked = computed(() => busy.value || retrySeconds.value > 0)
const dragged = computed(() => entries.value.find(entry => entry.instance.id === draggingId.value))
const settingsRequest = new AbortController()
watch(platforms, available => { if (platform.value && !available.includes(platform.value)) platform.value = null })
onMounted(async () => {
  try { settings.value = (await api<SettingsView>('/settings', { signal: settingsRequest.signal })).settings }
  catch { /* 设置仅作说明，读取失败不能阻断编排。 */ }
})
onUnmounted(() => settingsRequest.abort())
function targetKey(target: DispatchTarget): string { return `${target.role}:${target.tier}` }
function clearDrag(): void { draggingId.value = null; hovered.value = null }
async function focusCard(id: string): Promise<void> {
  await nextTick()
  Array.from(canvas.value?.querySelectorAll<HTMLElement>('[data-dispatch-id]') ?? []).find(card => card.dataset.dispatchId === id)?.focus()
}
function move(entry: DispatchEntry, target: DispatchTarget, keyboard = false): void {
  if (locked.value || dispatchSameTarget(entry, target)) return
  clearDrag()
  void run(async () => {
    // 临时覆盖展示位置，不改父组件数据；失败时移除覆盖即可回到服务端位置。
    pending.value = { id: entry.instance.id, target }
    if (keyboard) void focusCard(entry.instance.id)
    try {
      const saved = await api<SourceInstance>(`/sources/instances/${encodeURIComponent(entry.instance.id)}`, { method: 'PATCH', body: target })
      emit('updated', saved)
      await nextTick()
    } finally {
      pending.value = null
      if (keyboard) await focusCard(entry.instance.id)
    }
  }, '调度编排已保存')
}
function startDrag(event: DragEvent, entry: DispatchEntry): void {
  if (locked.value || !event.dataTransfer) { event.preventDefault(); return }
  event.dataTransfer.effectAllowed = 'move'
  event.dataTransfer.setData('text/plain', entry.instance.id)
  draggingId.value = entry.instance.id
}
function canDrop(target: DispatchTarget): boolean { return !locked.value && Boolean(dragged.value && !dispatchSameTarget(dragged.value, target)) }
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
  if (!group.activeCount) return '暂无参与音源'
  if (group.activeCount === 1) return '单个音源'
  if (lane.role === 'fallback') return `逐个尝试 · ${group.activeCount} 个`
  return settings.value ? `同时请求（最多 ${settings.value.sourceConcurrency} 个）` : '同时请求'
}
</script>

<template>
  <section aria-labelledby="source-dispatch-title" class="source-dispatch-section">
    <div class="plugin-section-heading"><h2 id="source-dispatch-title">播放调度</h2><span class="muted">{{ summary.total }} 个音源实例 · 主力 {{ summary.normal }} · 兜底 {{ summary.fallback }} · 未参与 {{ summary.inactive }}</span></div>
    <n-card :bordered="false" class="dispatch-board">
      <div class="dispatch-board-heading"><div><h3>取链路径</h3><p class="muted">按箭头读取失败后的路径；任一步取得可用链接即可播放。</p></div><span class="dispatch-edit-hint">拖动卡片编排，或使用「⋯」菜单</span></div>
      <p v-if="settings" class="dispatch-settings muted">选源策略：{{ settings.sourceSelection === 'quality' ? '音质优先' : '速度优先' }} · 同层最多同时 {{ settings.sourceConcurrency }} 个<span>在 <router-link to="/admin/settings">系统设置 › 选源与音频交付</router-link> 中修改</span></p>
      <div class="dispatch-filters" role="group" aria-label="按歌曲平台查看取链音源"><button type="button" :aria-pressed="platform === null" :class="{ 'is-selected': platform === null }" @click="platform = null">全部平台</button><button v-for="id in platforms" :key="id" type="button" :aria-pressed="platform === id" :class="{ 'is-selected': platform === id }" @click="platform = id">{{ platformName(id) }}</button></div>
      <p class="dispatch-filter-note muted">{{ platform ? `高亮支持${platformName(platform)}取链的音源；其他平台音源仍可能在换源阶段使用。` : '主力先匹配歌曲所在平台；此处展示所有实例的角色与层级，不代表每首歌都会调用全部音源。' }}</p>
      <n-alert v-if="preview.warning" type="warning" class="section-toolbar">{{ preview.warning }}</n-alert>
      <error-notice :error="error" />
      <p v-if="retrySeconds" class="security-note muted" role="status">请在 {{ retrySeconds }} 秒后重试编排。</p>
      <p class="sr-only" role="status">播放请求，先查链接缓存与换源结论缓存，命中直接播放。缓存未命中：{{ preview.text || '暂无可参与取链的音源' }}。各阶段全部失败才会无法播放。{{ platform ? `当前高亮${platformName(platform)}取链能力。` : '' }}</p>
      <div ref="canvas" class="dispatch-stages" @keydown.esc="clearDrag">
        <div class="dispatch-stage-row dispatch-stage-request">
          <span class="dispatch-stage-marker" aria-hidden="true">①</span>
          <div class="dispatch-stage-content dispatch-stage-compact"><strong>播放请求</strong><small>先查链接缓存 / 换源结论缓存，命中直接播放。</small></div>
        </div>
        <div class="dispatch-stage-connector"><span class="dispatch-connector-mark" :class="{ 'is-active': normalLane.activeCount > 0 }" aria-hidden="true"></span><small class="dispatch-connector-label">缓存未命中</small></div>
        <section class="dispatch-stage-row dispatch-stage-lane" :class="{ 'is-active': normalLane.activeCount > 0 }" aria-label="主力泳道">
          <span class="dispatch-stage-marker" aria-hidden="true">②</span>
          <div class="dispatch-stage-content">
            <header class="dispatch-stage-heading"><div><h3>主力 · 同层同时请求<span class="dispatch-lane-count">{{ normalLane.activeCount }} 个参与{{ platform ? '本平台取链' : '调度' }}</span></h3><small class="muted">同层受并发上限限制，全部失败才进入下一层</small></div></header>
            <div class="dispatch-lane-groups">
              <template v-for="(group, index) in normalLane.groups" :key="group.tier">
                <div class="dispatch-tier-step">
                  <div class="dispatch-tier" :class="[dropClass({ role: 'normal', tier: group.tier }), { 'has-active': group.activeCount > 0 }]" @dragenter="dragOver($event, { role: 'normal', tier: group.tier })" @dragover="dragOver($event, { role: 'normal', tier: group.tier })" @dragleave="dragLeave" @drop="drop($event, { role: 'normal', tier: group.tier })">
                    <div class="dispatch-tier-heading"><strong>第 {{ group.tier }} 层</strong><small>{{ tierHint(normalLane, group) }}</small></div>
                    <div class="dispatch-tier-cards"><source-dispatch-card v-for="entry in group.entries" :key="entry.instance.id" :entry="entry" :entries="entries" :platform="platform" :locked="locked" :saving="pending?.id === entry.instance.id" :dragging="draggingId === entry.instance.id" @move="move(entry, $event, true)" @start-drag="startDrag($event, entry)" @end-drag="clearDrag" /></div>
                  </div>
                  <div v-if="index < normalLane.groups.length - 1" class="dispatch-flow-arrow dispatch-tier-arrow" :class="{ 'is-active': group.activeCount > 0 && (normalLane.groups[index + 1]?.activeCount ?? 0) > 0 }" aria-hidden="true"><small>全部失败</small><i></i></div>
                </div>
              </template>
              <div v-if="normalLane.nextTier !== null" class="dispatch-new-tier" :class="[dropClass({ role: 'normal', tier: normalLane.nextTier }), { 'is-empty': !normalLane.groups.length }]" @dragenter="dragOver($event, { role: 'normal', tier: normalLane.nextTier })" @dragover="dragOver($event, { role: 'normal', tier: normalLane.nextTier })" @dragleave="dragLeave" @drop="drop($event, { role: 'normal', tier: normalLane.nextTier })"><span aria-hidden="true">＋</span><strong>{{ normalLane.groups.length ? '新的一层' : '暂无主力音源' }}</strong><small>拖到这里，放入第 {{ normalLane.nextTier }} 层</small><small v-if="!normalLane.groups.length" class="muted">也可用卡片菜单切换角色</small></div>
            </div>
          </div>
        </section>
        <div class="dispatch-stage-connector"><span class="dispatch-connector-mark" :class="{ 'is-active': normalLane.activeCount > 0 && summary.normal > 0 }" aria-hidden="true"></span><small class="dispatch-connector-label">本平台主力全部失败</small></div>
        <section class="dispatch-stage-row dispatch-stage-cross" :class="{ 'is-active': summary.normal > 0 }" aria-label="其他平台换源">
          <span class="dispatch-stage-marker" aria-hidden="true">③</span>
          <div class="dispatch-stage-content dispatch-stage-compact"><strong>其他平台换源</strong><small>搜索其他平台同名歌曲，主力再试一轮；本平台近期持续失败时，换源会与本平台竞速。</small><span v-if="!summary.normal" class="dispatch-stage-state muted">暂无可参与的主力</span></div>
        </section>
        <div class="dispatch-stage-connector"><span class="dispatch-connector-mark" :class="{ 'is-active': summary.normal > 0 && fallbackLane.activeCount > 0 }" aria-hidden="true"></span><small class="dispatch-connector-label">主力与换源均失败</small></div>
        <section class="dispatch-stage-row dispatch-stage-lane" :class="{ 'is-active': fallbackLane.activeCount > 0 }" aria-label="兜底泳道">
          <span class="dispatch-stage-marker" aria-hidden="true">④</span>
          <div class="dispatch-stage-content">
            <header class="dispatch-stage-heading"><div><h3>兜底 · 逐个依次尝试<span class="dispatch-lane-count">{{ fallbackLane.activeCount }} 个参与{{ platform ? '本平台取链' : '调度' }}</span></h3><small class="muted">不竞速，每个实例试完整条音质链再轮到下一个</small></div></header>
            <div class="dispatch-lane-groups">
              <template v-for="(group, index) in fallbackLane.groups" :key="group.tier">
                <div class="dispatch-tier-step">
                  <div class="dispatch-tier" :class="[dropClass({ role: 'fallback', tier: group.tier }), { 'has-active': group.activeCount > 0 }]" @dragenter="dragOver($event, { role: 'fallback', tier: group.tier })" @dragover="dragOver($event, { role: 'fallback', tier: group.tier })" @dragleave="dragLeave" @drop="drop($event, { role: 'fallback', tier: group.tier })">
                    <div class="dispatch-tier-heading"><strong>第 {{ group.tier }} 层</strong><small>{{ tierHint(fallbackLane, group) }}</small></div>
                    <div class="dispatch-tier-cards"><template v-for="(entry, cardIndex) in group.entries" :key="entry.instance.id"><small v-if="cardIndex" class="dispatch-serial" :class="{ 'is-active': !entry.inactive }" aria-hidden="true">↓ 依次</small><source-dispatch-card :entry="entry" :entries="entries" :platform="platform" :locked="locked" :saving="pending?.id === entry.instance.id" :dragging="draggingId === entry.instance.id" @move="move(entry, $event, true)" @start-drag="startDrag($event, entry)" @end-drag="clearDrag" /></template></div>
                    <small v-if="group.entries.length > 1" class="dispatch-tier-footnote muted">按创建时间 → 实例 ID 排序</small>
                  </div>
                  <div v-if="index < fallbackLane.groups.length - 1" class="dispatch-flow-arrow dispatch-tier-arrow" :class="{ 'is-active': group.activeCount > 0 && (fallbackLane.groups[index + 1]?.activeCount ?? 0) > 0 }" aria-hidden="true"><small>全部失败</small><i></i></div>
                </div>
              </template>
              <div v-if="fallbackLane.nextTier !== null" class="dispatch-new-tier" :class="[dropClass({ role: 'fallback', tier: fallbackLane.nextTier }), { 'is-empty': !fallbackLane.groups.length }]" @dragenter="dragOver($event, { role: 'fallback', tier: fallbackLane.nextTier })" @dragover="dragOver($event, { role: 'fallback', tier: fallbackLane.nextTier })" @dragleave="dragLeave" @drop="drop($event, { role: 'fallback', tier: fallbackLane.nextTier })"><span aria-hidden="true">＋</span><strong>{{ fallbackLane.groups.length ? '新的一层' : '暂无兜底音源' }}</strong><small>拖到这里，放入第 {{ fallbackLane.nextTier }} 层</small><small v-if="!fallbackLane.groups.length" class="muted">也可用卡片菜单切换角色</small></div>
            </div>
          </div>
        </section>
        <div class="dispatch-stage-connector"><span class="dispatch-connector-mark" :class="{ 'is-active': fallbackLane.activeCount > 0 }" aria-hidden="true"></span><small class="dispatch-connector-label">全部失败</small></div>
        <div class="dispatch-stage-row dispatch-stage-end"><span class="dispatch-stage-marker" aria-hidden="true">⑤</span><div class="dispatch-stage-content dispatch-stage-compact"><strong>无法播放</strong><small>所有可用路径均失败。</small></div></div>
      </div>
      <div class="dispatch-board-footer muted"><span><i class="dispatch-legend-line" aria-hidden="true"></i>实线卡片参与取链 · 虚线卡片不参与 / 不支持所选平台</span><span>{{ busy ? '正在保存，请稍候…' : '修改即时保存；拖放只调整角色与层级，不改变同层内的实际顺序' }}</span></div>
      <p v-if="settings?.sourceSelection === 'quality'" class="dispatch-strategy-note muted">音质优先：同层内先试能提供更高音质的音源，取得结果后会短暂等待更高音质；实际结果还取决于歌曲与音源的可用音质。</p>
    </n-card>
  </section>
</template>
