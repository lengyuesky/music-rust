<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { NAlert, NButton, NCard, NFormItem, NInput, NInputNumber, NSelect, NSpace, NSwitch, NTag } from 'naive-ui'
import { api, asApiError } from '../api'
import type { Board, RuntimeSettings, SettingsView } from '../types'
import { pluginMirrorUrlError, settingDefaults, settingGroups, type SettingField } from '../settings'
import { auth } from '../state/auth'
import { useTask } from '../state/tasks'
import PageHeading from '../components/PageHeading.vue'
import ErrorNotice from '../components/ErrorNotice.vue'
const { run, busy, error } = useTask()
const view = ref<SettingsView | null>(null); const form = ref<RuntimeSettings | null>(null); const baseline = ref<RuntimeSettings | null>(null)
const boards = ref<Board[]>([]); const boardInput = ref<Record<string, string>>({}); const boardError = ref('')
const keys = Object.keys(settingDefaults) as (keyof RuntimeSettings)[]
const clone = (value: RuntimeSettings): RuntimeSettings => JSON.parse(JSON.stringify(value)) as RuntimeSettings
const dirty = computed(() => keys.filter(key => JSON.stringify(form.value?.[key]) !== JSON.stringify(baseline.value?.[key])))
const mirrorError = computed(() => form.value && dirty.value.includes('pluginMirrorUrl') ? pluginMirrorUrlError(form.value.pluginMirrorUrl) : '')
function canSaveGroup(fields: SettingField[]): boolean {
  if (busy.value || !fields.some(field => dirty.value.includes(field.key))) return false
  return !mirrorError.value || !fields.some(field => field.key === 'pluginMirrorUrl')
}
async function refreshBoards(): Promise<void> { try { boards.value = (await api<{ items: Board[] }>('/catalog/boards', { method: 'POST' })).items; boardError.value = '' } catch (cause) { boardError.value = asApiError(cause).message } }
async function load(): Promise<void> { const response = await api<SettingsView>('/settings'); view.value = response; baseline.value = clone(response.settings); form.value = clone(response.settings); await refreshBoards() }
async function save(selected: (keyof RuntimeSettings)[]): Promise<void> {
  if (!form.value || !baseline.value) return
  const changed = selected.filter(key => dirty.value.includes(key)); if (!changed.length) return
  const patch: Partial<RuntimeSettings> = {}
  const untouched = dirty.value.filter(key => !changed.includes(key)).map(key => [key, form.value![key]] as const)
  for (const key of changed) Object.assign(patch, { [key]: form.value[key] })
  function apply(response: SettingsView): void {
    view.value = response; baseline.value = clone(response.settings); const next = clone(response.settings)
    for (const [key, value] of untouched) Object.assign(next, { [key]: value })
    form.value = next
  }
  try {
    apply(await api<SettingsView>('/settings', { method: 'PUT', body: patch }))
    if (changed.some(key => key !== 'pluginMirrorUrl' && key !== 'pluginMirrorEnabled')) await refreshBoards()
  }
  catch (cause) {
    // network* 下发失败为“已保存”：重新读取真实值，不假装回滚表单。
    if (asApiError(cause).code === 'unavailable') apply(await api<SettingsView>('/settings'))
    throw cause
  }
}
function update(key: keyof RuntimeSettings, value: RuntimeSettings[keyof RuntimeSettings]): void { if (form.value) Object.assign(form.value, { [key]: value }) }
function text(key: keyof RuntimeSettings): string { return typeof form.value?.[key] === 'string' ? form.value[key] as string : '' }
function number(key: keyof RuntimeSettings): number | null { return typeof form.value?.[key] === 'number' ? form.value[key] as number : null }
function selected(key: keyof RuntimeSettings): string | number | null { const value = form.value?.[key]; return typeof value === 'string' || typeof value === 'number' ? value : null }
function platforms(key: keyof RuntimeSettings): string[] { const value = form.value?.[key]; return Array.isArray(value) ? value : [] }
function movePlatform(key: keyof RuntimeSettings, index: number, offset: number): void { const values = [...platforms(key)]; const next = index + offset; if (next < 0 || next >= values.length) return; const value = values.splice(index, 1)[0]; if (value) { values.splice(next, 0, value); update(key, values) } }
function allBoards(platform: string): boolean { return !Object.prototype.hasOwnProperty.call(form.value?.boardSelections || {}, platform) }
function toggleAll(platform: string, all: boolean): void { if (!form.value) return; const values = { ...form.value.boardSelections }; if (all) delete values[platform]; else values[platform] = []; form.value.boardSelections = values }
function selectBoards(platform: string, values: string[]): void { if (form.value) form.value.boardSelections = { ...form.value.boardSelections, [platform]: values } }
function addBoard(platform: string): void { const id = boardInput.value[platform]?.trim(); if (!id || id === '0') return; selectBoards(platform, [...new Set([...(form.value?.boardSelections[platform] || []), id])]); boardInput.value[platform] = '' }
function boardOptions(platform: string): { label: string; value: string }[] { const current = boards.value.filter(board => board.platform === platform); const configured = form.value?.boardSelections[platform] || []; return [...current.map(board => ({ label: board.name, value: board.id })), ...configured.filter(id => !current.some(board => board.id === id)).map(id => ({ label: `${id}（已配置 / 暂不可见）`, value: id }))] }
function defaultHint(key: keyof RuntimeSettings): string {
  const value = settingDefaults[key]
  if (typeof value === 'boolean') return value ? '开启' : '关闭'
  return typeof value === 'string' ? value || '空' : JSON.stringify(value)
}
onMounted(() => { void run(load) })
</script>
<template>
  <page-heading title="系统设置" description="按组保存或一次保存所有更改。" eyebrow="管理员控制台">
    <n-space align="center">
      <router-link v-if="auth.installedCount === 0" :to="{ path: '/onboarding', query: { redirect: $route.query.redirect } }">返回首次引导</router-link>
      <n-button :loading="busy" @click="run(load)">重新读取</n-button>
      <n-button type="primary" :loading="busy" :disabled="!dirty.length || !!mirrorError" @click="run(() => save(keys), '所有更改已保存')">保存所有更改（{{ dirty.length }}）</n-button>
    </n-space>
  </page-heading>
  <error-notice :error="error" />
  <template v-if="form && view">
    <n-card v-for="group in settingGroups" :key="group.title" :title="group.title" :bordered="false" class="section-card">
      <template #header-extra>
        <n-button size="small" type="primary" :disabled="!canSaveGroup(group.fields)" @click="run(() => save(group.fields.map(field => field.key)), group.title + '已保存')">保存本组</n-button>
      </template>
      <n-alert v-if="group.title === '出站网络限制'" type="warning" class="section-toolbar">网络设置会实时下发全部插件。若返回“已保存但部分下发失败”，重启相应插件即可应用新值；页面会重新读取已保存的设置。</n-alert>
      <div class="settings-grid">
        <n-form-item v-for="field in group.fields" :key="field.key" :label="field.label" :class="{ 'full-field': field.type === 'boards' || field.type === 'platforms' || field.key === 'customLyricsURL' || field.key === 'customCoverURL' }">
          <div class="field-control">
            <n-input v-if="field.type === 'text'" :value="text(field.key)" :input-props="{ 'aria-label': field.label }"
              :status="field.key === 'pluginMirrorUrl' && mirrorError ? 'error' : undefined" @update:value="value => update(field.key, value)" />
            <n-input-number v-else-if="field.type === 'number'" :value="number(field.key)" :min="field.min" :max="field.max" :precision="0" @update:value="value => { if (value !== null) update(field.key, value) }" />
            <n-switch v-else-if="field.type === 'boolean'" :aria-label="field.label" :value="form[field.key] === true" @update:value="value => update(field.key, value)" />
            <n-select v-else-if="field.type === 'select'" :value="selected(field.key)" :options="field.options || []" @update:value="value => update(field.key, value)" />
            <template v-else-if="field.type === 'platforms'"><n-select :value="platforms(field.key)" multiple :options="view.platforms.map(platform => ({ label: platform.name, value: platform.id }))" @update:value="value => update(field.key, value)" /><ol class="platform-order"><li v-for="(id, index) in platforms(field.key)" :key="id"><span>{{ index + 1 }}. {{ view.platforms.find(platform => platform.id === id)?.name || id }}</span><n-tag v-if="!view.platforms.some(platform => platform.id === id)" size="tiny" type="warning">未就绪，保存前请移除</n-tag><n-button size="tiny" :disabled="index === 0" @click="movePlatform(field.key, index, -1)">上移</n-button><n-button size="tiny" :disabled="index === platforms(field.key).length - 1" @click="movePlatform(field.key, index, 1)">下移</n-button></li></ol></template>
            <div v-else class="board-settings"><n-alert v-if="boardError" type="info">{{ boardError }}</n-alert><div v-for="platform in view.platforms" :key="platform.id" class="board-setting"><n-space align="center"><strong>{{ platform.name }}</strong><n-switch :value="allBoards(platform.id)" @update:value="value => toggleAll(platform.id, value)" /><span>全部榜单可见</span></n-space><template v-if="!allBoards(platform.id)"><n-select :value="form.boardSelections[platform.id] || []" multiple :options="boardOptions(platform.id)" placeholder="空列表表示全部隐藏" class="section-toolbar" @update:value="value => selectBoards(platform.id, value)" /><div class="inline-row"><n-input :value="boardInput[platform.id] || ''" placeholder="手动加入已知榜单 ID（隐藏榜单可先改为全部可见并保存）" @update:value="value => { boardInput[platform.id] = value }" /><n-button @click="addBoard(platform.id)">加入 ID</n-button></div></template></div><p v-if="!view.platforms.length" class="muted">暂无就绪平台，安装平台插件后再选择榜单。</p></div>
            <small v-if="field.key === 'pluginMirrorUrl' && mirrorError" class="danger-text" role="alert">{{ mirrorError }}</small>
            <small v-else-if="field.help" class="muted">{{ field.help }}</small>
            <div class="default-hint">
              <small class="muted">默认：{{ defaultHint(field.key) }}</small>
              <n-tag size="tiny" :bordered="false" :type="dirty.includes(field.key) ? 'warning' : 'default'">{{ dirty.includes(field.key) ? '未保存' : view.configured.includes(field.key) ? '已自定义' : '使用默认' }}</n-tag>
              <n-button v-if="field.key === 'pluginMirrorUrl' && form.pluginMirrorUrl !== settingDefaults.pluginMirrorUrl" text type="primary" size="small" @click="update(field.key, settingDefaults.pluginMirrorUrl)">恢复默认地址</n-button>
            </div>
          </div>
        </n-form-item>
      </div>
    </n-card>
  </template>
</template>
