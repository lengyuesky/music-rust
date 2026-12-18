<script setup lang="ts">
import { NButton, NFormItem, NInput, NInputNumber, NSelect, NSwitch, NTag } from 'naive-ui'
import type { FieldRead, FieldSpec, FieldValue } from '../types'
import { isSecretSet } from '../utils/fields'
const props = defineProps<{ schema: FieldSpec[]; modelValue: Record<string, FieldValue>; saved: Record<string, FieldRead>; cleared: Set<string> }>()
const emit = defineEmits<{ 'update:modelValue': [value: Record<string, FieldValue>]; 'update:cleared': [value: Set<string>] }>()
function update(key: string, value: FieldValue): void { emit('update:modelValue', { ...props.modelValue, [key]: value }) }
function clear(key: string): void { const keys = new Set(props.cleared); if (keys.has(key)) keys.delete(key); else { keys.add(key); update(key, '') }; emit('update:cleared', keys) }
function text(key: string): string { return typeof props.modelValue[key] === 'string' ? props.modelValue[key] as string : '' }
function number(key: string): number | null { return typeof props.modelValue[key] === 'number' ? props.modelValue[key] as number : null }
</script>
<template>
  <p v-if="!schema.length" class="muted">此插件未声明额外配置字段。</p>
  <n-form-item v-for="field in schema" :key="field.key" :label="field.label" :required="field.required">
    <div class="field-control">
      <template v-if="field.type === 'secret'">
        <div class="inline-row"><n-input :value="text(field.key)" type="password" show-password-on="click" :input-props="{ autocomplete: 'new-password' }" :disabled="cleared.has(field.key)" placeholder="留空不修改已有密钥" @update:value="value => update(field.key, value)" /><n-button size="small" :type="cleared.has(field.key) ? 'warning' : 'default'" @click="clear(field.key)">{{ cleared.has(field.key) ? '撤销清除' : '清除' }}</n-button></div>
        <n-tag size="small" :type="isSecretSet(saved[field.key]) ? 'success' : 'default'">{{ cleared.has(field.key) ? '将清除覆盖值' : isSecretSet(saved[field.key]) ? '已设置' : '未设置' }}</n-tag>
      </template>
      <n-input v-else-if="field.type === 'string'" :value="text(field.key)" @update:value="value => update(field.key, value)" />
      <n-input-number v-else-if="field.type === 'number'" :value="number(field.key)" :min="field.min" :max="field.max" @update:value="value => update(field.key, value)" />
      <n-switch v-else-if="field.type === 'boolean'" :value="modelValue[field.key] === true" @update:value="value => update(field.key, value)" />
      <n-select v-else :value="text(field.key) || null" :options="field.options || []" clearable @update:value="value => update(field.key, value)" />
      <small v-if="field.help" class="muted">{{ field.help }}</small>
      <small v-if="field.type !== 'secret' && field.default !== undefined && field.default !== null" class="muted">默认值：{{ field.default }}</small>
    </div>
  </n-form-item>
</template>
