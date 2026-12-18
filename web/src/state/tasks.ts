import { computed, onUnmounted, reactive, ref, shallowRef } from 'vue'
import { asApiError, type ApiError } from '../api'
export const flash = reactive({ text: '', type: 'success' as 'success' | 'error' | 'info' })
let flashTimer: ReturnType<typeof setTimeout> | null = null
export function notify(text: string, type: 'success' | 'error' | 'info' = 'success'): void {
  flash.text = text; flash.type = type
  if (flashTimer) clearTimeout(flashTimer)
  flashTimer = setTimeout(() => { flash.text = '' }, 5000)
}
export function useDrawerWidth(maximum: number) {
  const viewport = ref(window.innerWidth)
  const resize = () => { viewport.value = window.innerWidth }
  window.addEventListener('resize', resize, { passive: true })
  onUnmounted(() => window.removeEventListener('resize', resize))
  return computed(() => Math.min(maximum, viewport.value))
}
export function useTask() {
  const busy = ref(false)
  const error = shallowRef<ApiError | null>(null)
  const now = ref(Date.now())
  const timer = setInterval(() => { now.value = Date.now() }, 250)
  onUnmounted(() => clearInterval(timer))
  const retrySeconds = computed(() => Math.max(0, Math.ceil(((error.value?.retryAt ?? 0) - now.value) / 1000)))
  async function run<T>(task: () => Promise<T>, success?: string): Promise<T | undefined> {
    if (busy.value || retrySeconds.value) return undefined
    busy.value = true; error.value = null
    try { const result = await task(); if (success) notify(success); return result }
    catch (cause) { const problem = asApiError(cause); if (problem.code !== 'cancelled') error.value = problem; return undefined }
    finally { busy.value = false }
  }
  return { busy, error, retrySeconds, run }
}
