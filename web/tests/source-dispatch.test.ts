import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createRenderer, createSSRApp, h, nextTick, shallowReactive, ssrContextKey, type Component } from 'vue'
import { renderToString } from 'vue/server-renderer'
import type { DispatchPlan, DispatchPlanItem, SourceInstance, SourcePlugin } from '../src/types'

const mocks = vi.hoisted(() => ({ api: vi.fn(), notify: vi.fn() }))
vi.mock('../src/api', async importOriginal => ({ ...(await importOriginal<typeof import('../src/api')>()), api: mocks.api }))
vi.mock('vue-router', async () => {
  const { defineComponent, h } = await import('vue')
  return { RouterLink: defineComponent({ props: { to: { type: String, default: '' } }, setup: (props, { slots }) => () => h('a', { href: props.to }, slots.default?.()) }) }
})
vi.mock('naive-ui', async () => {
  const { defineComponent, h } = await import('vue')
  const wrapper = (tag = 'div') => defineComponent({ setup: (_, { slots }) => () => h(tag, slots.default?.()) })
  return { NAlert: wrapper(), NButton: wrapper('button'), NCard: wrapper('article'), NSpin: wrapper('i'), NPopover: defineComponent({ inheritAttrs: false, props: { show: Boolean }, setup: (props, { slots }) => () => [slots.trigger?.(), props.show ? h('aside', slots.default?.()) : null] }) }
})

import { ApiError } from '../src/api'
import { flash } from '../src/state/tasks'
import SourceDispatch from '../src/components/SourceDispatch.vue'

function instance(id: string, patch: Partial<SourceInstance> = {}): SourceInstance {
  return { id, pluginId: 'lx', name: `音源${id}`, enabled: true, payloadBytes: null, fields: {}, fingerprint: 'f', meta: {}, capabilities: ['wy', 'tx', 'kw'].map(platform => ({ platform, actions: ['musicUrl'], qualities: ['flac'] })), state: 'ready', error: null, url: null, autoUpdate: false, lastCheckedAt: null, updateResult: null, updateError: null, retryAt: null, nextCheckAt: null, createdAt: 0, updatedAt: 0, ...patch }
}
function plugins(...instances: SourceInstance[]): SourcePlugin[] {
  return [{ id: 'lx', name: '洛雪插件', version: '1', description: '', enabled: true, state: 'ready', source: { role: 'fallback', instances: 'multiple', instance: { payload: null, fields: [] } }, instances }]
}
function item(id: string, patch: Partial<DispatchPlanItem> = {}): DispatchPlanItem { return { instanceId: id, name: `音源${id}`, startMs: 0, state: 'healthy', until: null, successRate: 0.96, typicalMs: 800, samples: 12, ...patch } }
function plan(platform: string, patch: Partial<DispatchPlan> = {}): DispatchPlan { return { platform, quality: '320k', selection: 'quality', concurrency: 3, hedgeMs: 400, normal: [], paused: [], fallback: [], ...patch } }

type State = {
  platform: string | null; plan: DispatchPlan | null; openId: string | null; draggingId: string | null; savingId: string | null
  choose: (id: string) => void; toggle: (key: string) => void; loadPlan: () => Promise<void>; refreshQuietly: () => void
  act: (id: string, action: { slot: { enabled: boolean; role: 'normal' | 'fallback' }; success: string }) => Promise<void>
  startDrag: (event: DragEvent, id: string) => void; canDrop: (role: 'normal' | 'fallback') => boolean; drop: (event: DragEvent, role: 'normal' | 'fallback') => void
}
const component = SourceDispatch as unknown as Component & { ssrRender: unknown }
// 只运行真实的 setup 与生命周期；界面另用同一份状态做服务端渲染来核对。
const renderer = createRenderer<object, object>({ patchProp() {}, insert() {}, remove() {}, createElement: () => ({}), createText: () => ({}), createComment: () => ({}), setText() {}, setElementText() {}, parentNode: () => null, nextSibling: () => null })
const page = { visibilityState: 'visible', activeElement: null, body: null, addEventListener: vi.fn(), removeEventListener: vi.fn() }
let app: ReturnType<typeof renderer.createApp> | null = null
let updated: SourceInstance[] = []

async function flush(): Promise<void> { for (let index = 0; index < 8; index++) { await Promise.resolve(); await nextTick() } }
async function mount(list: SourcePlugin[]): Promise<{ state: State; props: { plugins: SourcePlugin[] }; html: () => Promise<string> }> {
  const props = shallowReactive({ plugins: list })
  const Host = { ...component, render: () => null } as unknown as Component
  let vnode: ReturnType<typeof h> | null = null
  const Root: Component = { setup: () => () => { vnode = h(Host, { ...props, onUpdated: (value: SourceInstance) => updated.push(value) }); return vnode } }
  app = renderer.createApp(Root); app.provide(ssrContextKey, { modules: new Set<string>() }); app.mount({})
  await flush()
  const state = (vnode as unknown as { component: { setupState: State } }).component.setupState
  const html = async () => (await renderToString(createSSRApp({ ...component, setup: () => state } as unknown as Component, { ...props }))).replace(/<!--.*?-->/g, '')
  return { state, props, html }
}
function text(html: string): string { return html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ') }
function dragEvent(): DragEvent { return { preventDefault: vi.fn(), dataTransfer: { setData: vi.fn(), effectAllowed: '', dropEffect: '' } } as unknown as DragEvent }

beforeEach(() => { vi.useFakeTimers(); vi.stubGlobal('document', page); page.visibilityState = 'visible'; updated = []; flash.text = '' })
afterEach(() => { app?.unmount(); app = null; vi.useRealTimers(); vi.unstubAllGlobals(); mocks.api.mockReset() })

describe('播放调度页面', () => {
  it('主力按宿主顺序分批，细节只在弹出框里，暂停项写剩余时间', async () => {
    mocks.api.mockImplementation(async () => plan('wy', {
      normal: [item('b'), item('a'), item('c', { startMs: 400 }), item('d', { startMs: null })],
      paused: [item('p', { startMs: null, state: 'quarantined', until: Date.now() + 720_000 })], fallback: [item('f', { startMs: null, successRate: null, typicalMs: null, samples: 0 })],
    }))
    const { state, html } = await mount(plugins(...['a', 'b', 'c', 'd', 'p', 'f'].map(id => instance(id))))
    expect(mocks.api).toHaveBeenCalledWith('/sources/dispatch?platform=wy', expect.anything())
    const closed = text(await html())
    expect(closed).toMatch(/立即 1 音源b 2 音源a 0\.4 秒后 3 音源c 等空位 4 音源d 暂停中，先跳过 音源p 隔离 12 分 .*兜底 1 音源f/)
    expect(closed).toContain('音质优先 · 最多同时请求 3 个 · 首批 2 个 · 400 毫秒后追加')
    for (const detail of ['96%', '洛雪插件', '0.8 秒', 'FLAC']) expect(closed).not.toContain(detail)
    state.openId = 'b'
    const open = await html()
    for (const detail of ['96%（最近 12 次）', '洛雪插件', '0.8 秒', 'FLAC', '影响 QQ 音乐以外的所有平台', '设为兜底', '不参与', '/admin/sources/lx', 'width:96%']) expect(open).toContain(detail)
  })
  it('没有兜底时说明怎么指定，不参与的默认折叠并能看到原因', async () => {
    mocks.api.mockResolvedValue(plan('wy', { normal: [item('a')] }))
    const { state, html } = await mount(plugins(instance('a'), instance('x', { dispatch: { default: { enabled: false, role: 'normal' }, tx: { enabled: true, role: 'normal' } } })))
    let body = text(await html())
    expect(body).toContain('还没有指定兜底音源'); expect(body).toContain('1 个不参与'); expect(body).not.toContain('音源x')
    state.toggle('others'); body = text(await html())
    expect(body).toContain('音源x 已设为不参与')
  })
  it('主力太多时只显示加几个，展开后全部可见', async () => {
    const ids = Array.from({ length: 12 }, (_, index) => `n${index}`)
    mocks.api.mockResolvedValue(plan('wy', { normal: ids.map(id => item(id, { startMs: null })) }))
    const { state, html } = await mount(plugins(...ids.map(id => instance(id))))
    expect(text(await html())).toContain('+4'); expect(text(await html())).not.toContain('音源n8')
    state.toggle('normal'); expect(text(await html())).toContain('音源n11'); expect(text(await html())).toContain('收起')
  })
  it('切换平台后，迟到的旧平台结果不会覆盖新结果', async () => {
    const pending = new Map<string, (value: DispatchPlan) => void>()
    mocks.api.mockImplementation((path: string) => new Promise(resolve => pending.set(path.split('=')[1]!, resolve)))
    const { state } = await mount(plugins(instance('a')))
    state.choose('tx'); await flush()
    pending.get('tx')!(plan('tx', { normal: [item('new')] })); await flush()
    pending.get('wy')!(plan('wy', { normal: [item('old')] })); await flush()
    expect(state.platform).toBe('tx'); expect(state.plan?.normal[0]?.instanceId).toBe('new')
    state.choose('wy'); await flush(); expect(state.plan).toBeNull()
  })
  it('刷新失败保留上次顺序并提示，下次成功后恢复', async () => {
    mocks.api.mockResolvedValueOnce(plan('wy', { normal: [item('a')] })).mockRejectedValueOnce(new ApiError({ code: 'busy', message: '服务繁忙' }))
    const { state, html } = await mount(plugins(instance('a')))
    await state.loadPlan(); let body = text(await html())
    expect(body).toContain('没能刷新顺序，下面是上次的结果：服务繁忙'); expect(body).toContain('音源a')
    mocks.api.mockResolvedValue(plan('wy', { normal: [item('b')] })); await state.loadPlan(); body = text(await html())
    expect(body).not.toContain('没能刷新'); expect(body).toContain('音源b')
  })
  it('页面可见时每 15 秒刷新；隐藏、看详情或拖动时不刷新', async () => {
    mocks.api.mockResolvedValue(plan('wy', { normal: [item('a')] }))
    const { state } = await mount(plugins(instance('a')))
    const count = () => mocks.api.mock.calls.length
    expect(count()).toBe(1); await vi.advanceTimersByTimeAsync(15_000); expect(count()).toBe(2)
    page.visibilityState = 'hidden'; await vi.advanceTimersByTimeAsync(15_000); expect(count()).toBe(2)
    page.visibilityState = 'visible'; state.openId = 'a'; await vi.advanceTimersByTimeAsync(15_000); expect(count()).toBe(2)
    state.openId = null; state.draggingId = 'a'; await vi.advanceTimersByTimeAsync(15_000); expect(count()).toBe(2)
    state.draggingId = null; await vi.advanceTimersByTimeAsync(15_000); expect(count()).toBe(3)
    app!.unmount(); app = null; await vi.advanceTimersByTimeAsync(30_000); expect(count()).toBe(3)
  })
  it('拖到兜底只改当前这套设置，保存后重新读取顺序', async () => {
    const saved = instance('a', { dispatch: { default: { enabled: true, role: 'normal' }, tx: { enabled: true, role: 'fallback' } } })
    mocks.api.mockImplementation(async (path: string) => path.startsWith('/sources/dispatch') ? plan(path.split('=')[1]!, { normal: [item('a')] }) : saved)
    const { state } = await mount(plugins(instance('a')))
    state.choose('tx'); await flush(); mocks.api.mockClear()
    state.startDrag(dragEvent(), 'a')
    expect(state.canDrop('normal')).toBe(false); expect(state.canDrop('fallback')).toBe(true)
    state.drop(dragEvent(), 'fallback'); await flush()
    expect(mocks.api.mock.calls.map(call => [call[0], call[1].method, call[1].body])).toEqual([
      ['/sources/instances/a', 'PATCH', { dispatch: { tx: { enabled: true, role: 'fallback' } } }], ['/sources/dispatch?platform=tx', undefined, undefined],
    ])
    expect(updated).toEqual([saved]); expect(flash.text).toBe('已设为兜底（QQ 音乐）'); expect(state.savingId).toBeNull()
  })
  it('保存失败时不改动显示，并留下错误说明', async () => {
    mocks.api.mockImplementation(async (path: string) => { if (path.startsWith('/sources/dispatch')) return plan('wy', { normal: [item('a')] }); throw new ApiError({ code: 'conflict', message: '内容已被修改' }) })
    const { state, html } = await mount(plugins(instance('a')))
    await state.act('a', { slot: { enabled: false, role: 'normal' }, success: '已设为不参与' }); await flush()
    expect(updated).toEqual([]); expect(flash.text).toBe(''); expect(state.plan?.normal).toHaveLength(1); expect(await html()).toContain('内容已被修改')
  })
})
