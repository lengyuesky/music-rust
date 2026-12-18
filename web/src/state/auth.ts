import { reactive, shallowRef } from 'vue'
import { api, asApiError, invalidateApiRequests } from '../api'
import type { Service, Session, User } from '../types'

export const auth = reactive({ user: null as User | null, defaultPublic: false, loaded: false, onboardingSkipped: false, installedCount: null as number | null, backupRestoring: false })
export function beginBackupRestore(): void {
  // 重启期间保留进度层，并隔离此前发出的会话刷新与未授权响应。
  auth.backupRestoring = true; generation++; invalidateApiRequests()
}
const resetHandlers = new Set<() => void>()
let pending: Promise<boolean> | null = null
let generation = 0
export function onSessionReset(handler: () => void): void { resetHandlers.add(handler) }
export function clearSession(): void {
  generation++
  invalidateApiRequests()
  auth.user = null; auth.loaded = true; auth.defaultPublic = false; auth.onboardingSkipped = false; auth.installedCount = null; auth.backupRestoring = false
  for (const handler of resetHandlers) handler()
}
export function acceptSession(session: Session, fresh = false): void {
  if (fresh) { generation++; invalidateApiRequests() }
  if (auth.user?.id !== session.user.id) for (const handler of resetHandlers) handler()
  auth.user = session.user; auth.defaultPublic = session.defaultPublic; auth.loaded = true
}
export async function refreshSession(): Promise<boolean> {
  const token = generation
  const response = await api<Session>('/auth/me')
  // 登出或重新登录后，旧的会话刷新响应不能重新写回旧用户。
  if (token === generation && !auth.backupRestoring) acceptSession(response)
  return auth.user !== null
}
export async function ensureSession(): Promise<boolean> {
  if (auth.loaded) return auth.user !== null
  const token = generation
  if (!pending) pending = refreshSession().catch(error => {
    if (token !== generation) return auth.user !== null
    if (asApiError(error).status === 401) { clearSession(); return false }
    throw error
  }).finally(() => { pending = null })
  return pending
}
export async function services(): Promise<{ installedCount: number; items: Service[] }> {
  const token = generation
  const response = await api<{ installedCount: number; items: Service[] }>('/plugins/services')
  if (token === generation) auth.installedCount = response.installedCount
  return response
}
export const sessionError = shallowRef<Error | null>(null)
