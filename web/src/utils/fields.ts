import type { FieldRead, FieldSpec, FieldValue } from '../types'
export function isSecretSet(value: FieldRead | undefined): boolean { return typeof value === 'object' && value !== null && value.isSet === true }
export function fieldDraft(schema: FieldSpec[], saved: Record<string, FieldRead>): Record<string, FieldValue> {
  return Object.fromEntries(schema.map(field => {
    const savedValue = saved[field.key]
    const value = savedValue !== undefined && (savedValue === null || typeof savedValue !== 'object') ? savedValue : field.default ?? null
    return [field.key, field.type === 'secret' ? '' : field.type === 'boolean' ? (typeof value === 'boolean' ? value : false) : value]
  }))
}
export function serializeFields(schema: FieldSpec[], draft: Record<string, FieldValue>, saved: Record<string, FieldRead>, cleared: ReadonlySet<string> = new Set(), create = false): Record<string, FieldValue> {
  const initial = fieldDraft(schema, saved)
  const result: Record<string, FieldValue> = {}
  for (const field of schema) {
    if (cleared.has(field.key)) { result[field.key] = null; continue }
    const value = draft[field.key]
    if (value === undefined) continue
    if (field.type === 'secret') {
      // secret 留空始终表示不修改，明文从不从脱敏读值构造。
      if (typeof value === 'string' && value !== '') result[field.key] = value
    } else if (create || value !== initial[field.key]) { result[field.key] = value }
  }
  return result
}
export function validateFields(schema: FieldSpec[], draft: Record<string, FieldValue>, saved: Record<string, FieldRead>, cleared: ReadonlySet<string>): string | null {
  for (const field of schema) {
    // 显式清除需要真正提交 null；是否可清除必填覆盖值由宿主按默认值与装载规则决定。
    if (cleared.has(field.key)) continue
    const value = draft[field.key]
    const secretPreserved = field.type === 'secret' && !cleared.has(field.key) && (value === '' || value === undefined) && isSecretSet(saved[field.key])
    if (field.required && !secretPreserved && (value === null || value === undefined || value === '')) return `请填写${field.label}`
    if (value === null || value === undefined || secretPreserved) continue
    if (field.type === 'number' && (typeof value !== 'number' || !Number.isFinite(value) || (field.min !== undefined && value < field.min) || (field.max !== undefined && value > field.max))) return `${field.label}不在允许的数值范围内`
    if (field.type === 'select' && value !== '' && !field.options?.some(option => option.value === value)) return `请选择有效的${field.label}`
  }
  return null
}
