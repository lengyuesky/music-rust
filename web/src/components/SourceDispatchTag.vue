<script setup lang="ts">
import { nextTick, ref } from 'vue'
import { RouterLink } from 'vue-router'
import { NButton, NPopover, NSpin } from 'naive-ui'
import type { DispatchAction, DispatchTone } from '../utils/plugins'

const props = defineProps<{
  id: string; name: string; order?: number; tone: DispatchTone; status: string; note?: string
  details: { label: string; value: string; ratio?: number }[]; scopeText: string; actions: DispatchAction[]; settingsPath: string | null
  open: boolean; locked: boolean; saving: boolean; dragging: boolean; movable: boolean
}>()
const emit = defineEmits<{ 'update:open': [open: boolean]; act: [action: DispatchAction]; startDrag: [event: DragEvent]; endDrag: [] }>()
const trigger = ref<HTMLElement | null>(null)
const panel = ref<HTMLElement | null>(null)

// 弹出框挂在页面末尾：键盘打开后把焦点移进去，关闭时再还给标签。
async function openByKeyboard(): Promise<void> {
  if (props.open) { emit('update:open', false); return }
  emit('update:open', true)
  await nextTick(); await nextTick()
  panel.value?.focus()
}
function closeByKeyboard(): void { emit('update:open', false); trigger.value?.focus() }
function act(action: DispatchAction): void { if (!props.locked) emit('act', action) }
</script>

<template>
  <n-popover trigger="click" placement="bottom-start" :show="open" :show-arrow="false" @update:show="value => emit('update:open', value)">
    <template #trigger>
      <div
        ref="trigger"
        class="dispatch-tag"
        :class="[`is-${tone}`, { 'has-order': order, 'is-open': open, 'is-saving': saving, 'is-dragging': dragging }]"
        role="button"
        tabindex="0"
        aria-haspopup="dialog"
        :aria-expanded="open"
        :aria-busy="saving"
        :aria-label="`${order ? `第 ${order} 个，` : ''}${name}，${status}，查看详情和操作`"
        :data-dispatch-id="id"
        :draggable="movable && !locked"
        @keydown.enter.prevent="openByKeyboard"
        @keydown.space.prevent="openByKeyboard"
        @keydown.esc="emit('update:open', false)"
        @dragstart="emit('startDrag', $event)"
        @dragend="emit('endDrag')"
      >
        <span v-if="order" class="dispatch-tag-order tabular">{{ order }}</span>
        <n-spin v-if="saving" :size="11" />
        <span v-else class="dispatch-mark" :class="`is-${tone}`" :title="status"></span>
        <span class="dispatch-tag-name">{{ name }}</span>
        <span v-if="note" class="dispatch-tag-note tabular">{{ note }}</span>
      </div>
    </template>
    <div ref="panel" class="dispatch-panel" role="dialog" :aria-label="`${name} 的详情和操作`" tabindex="-1" @keydown.esc.stop="closeByKeyboard">
      <div class="dispatch-panel-head">
        <strong>{{ name }}</strong>
        <span><span class="dispatch-mark" :class="`is-${tone}`" aria-hidden="true"></span>{{ status }}</span>
      </div>
      <dl v-if="details.length">
        <template v-for="row in details" :key="row.label">
          <dt>{{ row.label }}</dt>
          <dd>{{ row.value }}<span v-if="row.ratio !== undefined" class="dispatch-meter" aria-hidden="true"><i :style="{ width: `${Math.round(row.ratio * 100)}%` }"></i></span></dd>
        </template>
      </dl>
      <div v-if="actions.length" class="dispatch-panel-actions">
        <n-button v-for="action in actions" :key="action.key" size="small" secondary :type="action.key === 'exclude' ? 'default' : 'primary'" :disabled="locked" :aria-label="`${action.label}，${scopeText}`" @click="act(action)">{{ action.label }}</n-button>
        <small>以上操作{{ scopeText }}</small>
      </div>
      <router-link v-if="settingsPath" class="dispatch-panel-link" :to="settingsPath">打开插件设置</router-link>
    </div>
  </n-popover>
</template>
