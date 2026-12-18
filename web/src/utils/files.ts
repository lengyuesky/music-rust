import type { PayloadSpec } from '../types'
// 空白草稿的 URL 首配已在 PATCH 内验证，只有已有主体才追加来源更新检查。
export function shouldCheckPayloadUpdate(payloadBytes: number | null | undefined, mode: string): boolean {
  return payloadBytes != null && mode === 'url'
}
export function validatePayload(file: File, schema: PayloadSpec): void {
  if (!file.size || file.size > schema.maxBytes) throw new Error(`${schema.label}必须非空且不超过 ${(schema.maxBytes / 1048576).toFixed(1)} MiB`)
  if (schema.accept.length && !schema.accept.some(accept => accept.startsWith('.') ? file.name.toLowerCase().endsWith(accept.toLowerCase()) : accept.endsWith('/*') ? file.type.startsWith(accept.slice(0, -1)) : file.type === accept)) throw new Error(`请选择支持的文件：${schema.accept.join('、')}`)
}
export async function fileBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onerror = () => reject(new Error('无法读取所选文件'))
    reader.onload = () => { if (typeof reader.result === 'string') resolve(reader.result.slice(reader.result.indexOf(',') + 1)); else reject(new Error('文件编码失败')) }
    reader.readAsDataURL(file)
  })
}
export function validateCover(file: File): void {
  if (!['image/jpeg', 'image/png'].includes(file.type.toLowerCase())) throw new Error('歌单封面仅支持 JPEG 或 PNG')
  if (!file.size || file.size > 5 * 1048576) throw new Error('歌单封面必须非空且不超过 5 MiB')
}
