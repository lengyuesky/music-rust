import { afterEach, describe, expect, it, vi } from 'vitest'
import type { Session } from '../src/types'

const session: Session = { user: { id: 1, name: '测试账户', isAdmin: true, quality: '320k', createdAt: 1, credentialVersion: '1' }, defaultPublic: true }
const response = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status, headers: { 'Content-Type': 'application/json' } })
afterEach(() => { vi.resetModules(); vi.unstubAllGlobals(); vi.restoreAllMocks() })

describe('同源会话与迟到响应隔离', () => {
  it('恢复重启隔离旧会话刷新，完成后清空会话与重启标记', async () => {
    let resolve: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(done => { resolve = done })))
    const state = await import('../src/state/auth')
    state.acceptSession(session, true)
    const pending = state.refreshSession()
    state.beginBackupRestore()
    expect(state.auth.backupRestoring).toBe(true)
    resolve(response({ ...session, user: { ...session.user, name: '迟到的旧账户' } }))
    await pending
    expect(state.auth.user?.name).toBe('测试账户')
    state.clearSession()
    expect(state.auth.user).toBeNull(); expect(state.auth.backupRestoring).toBe(false)
  })
  it('恢复开始前发出的未授权响应不会提前触发登录跳转', async () => {
    let resolve: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(done => { resolve = done })))
    const state = await import('../src/state/auth'); const client = await import('../src/api')
    const unauthorized = vi.fn(); client.setUnauthorizedHandler(unauthorized)
    state.acceptSession(session, true)
    const pending = state.refreshSession(); state.beginBackupRestore()
    resolve(response({ error: { code: 'unauthorized', message: '旧会话已失效' } }, 401))
    await expect(pending).rejects.toMatchObject({ code: 'unauthorized' })
    expect(unauthorized).not.toHaveBeenCalled(); expect(state.auth.user?.id).toBe(1)
  })
  it('并发 guard 合并会话读取，401 显示未登录而不是无效成功', async () => {
    const fetch = vi.fn().mockResolvedValue(response(session))
    vi.stubGlobal('fetch', fetch)
    const state = await import('../src/state/auth')
    expect(await Promise.all([state.ensureSession(), state.ensureSession()])).toEqual([true, true])
    expect(fetch).toHaveBeenCalledTimes(1)
    expect(state.auth.user?.name).toBe('测试账户')
    state.clearSession()
    state.auth.loaded = false
    fetch.mockResolvedValue(response({ error: { code: 'unauthorized', message: '未登录' } }, 401))
    expect(await state.ensureSession()).toBe(false)
    expect(state.auth.user).toBeNull()
  })
  it('旧 guard 的 401 不能清除刚接受的新登录', async () => {
    let resolve: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(done => { resolve = done })))
    const state = await import('../src/state/auth')
    const pending = state.ensureSession()
    state.acceptSession(session, true)
    resolve(response({ error: { code: 'unauthorized', message: '旧会话过期' } }, 401))
    expect(await pending).toBe(true)
    expect(state.auth.user?.id).toBe(1)
  })
  it('登出后的旧会话刷新不能恢复旧用户、角色或默认公开状态', async () => {
    let resolve: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(done => { resolve = done })))
    const state = await import('../src/state/auth')
    state.acceptSession(session, true)
    const pending = state.refreshSession()
    state.clearSession()
    resolve(response(session))
    expect(await pending).toBe(false)
    expect(state.auth.user).toBeNull()
    expect(state.auth.defaultPublic).toBe(false)
  })
  it('重新登录后旧刷新不能覆盖新账户，新用户会触发共享状态清理', async () => {
    let resolve: (value: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(done => { resolve = done })))
    const state = await import('../src/state/auth')
    const reset = vi.fn()
    state.onSessionReset(reset)
    state.acceptSession(session, true)
    const pending = state.refreshSession()
    state.acceptSession({ ...session, user: { ...session.user, id: 2, name: '新账户', isAdmin: false } }, true)
    resolve(response(session))
    await pending
    expect(state.auth.user?.id).toBe(2)
    expect(state.auth.user?.isAdmin).toBe(false)
    expect(reset).toHaveBeenCalledTimes(2)
  })
})
