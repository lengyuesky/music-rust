import { afterEach, describe, expect, it, vi } from 'vitest'
import { createRenderer, nextTick, ssrContextKey } from 'vue'
import type { BackupsView, RestorePlan } from '../src/types'

const mocks = vi.hoisted(() => ({
  list: vi.fn(), create: vi.fn(), settings: vi.fn(), remove: vi.fn(), export: vi.fn(), exportLive: vi.fn(), upload: vi.fn(), prepare: vi.fn(), cancel: vi.fn(), confirm: vi.fn(),
  poll: vi.fn(), beginRestore: vi.fn(), clearSession: vi.fn(), notify: vi.fn(), replace: vi.fn(), leaveGuard: null as null | (() => boolean | Promise<boolean>),
  assign: vi.fn(), reload: vi.fn(),
}))

vi.mock('../src/backups', () => ({ backupsApi: { list: mocks.list, create: mocks.create, settings: mocks.settings, remove: mocks.remove, export: mocks.export, exportLive: mocks.exportLive, upload: mocks.upload, prepare: mocks.prepare, cancel: mocks.cancel, confirm: mocks.confirm } }))
vi.mock('../src/utils/backups', async importOriginal => ({ ...(await importOriginal<typeof import('../src/utils/backups')>()), pollBackupHealth: mocks.poll }))
vi.mock('../src/state/auth', () => ({ beginBackupRestore: mocks.beginRestore, clearSession: mocks.clearSession }))
vi.mock('../src/state/tasks', async () => {
  const { ref, shallowRef } = await import('vue')
  return {
    notify: mocks.notify,
    useTask: () => {
      const busy = ref(false); const error = shallowRef<unknown>(null)
      return {
        busy, error,
        run: async <T>(task: () => Promise<T>): Promise<T | undefined> => {
          busy.value = true; error.value = null
          try { return await task() } catch (cause) { error.value = cause; return undefined } finally { busy.value = false }
        },
      }
    },
  }
})
vi.mock('vue-router', async importOriginal => {
  const actual = await importOriginal<typeof import('vue-router')>()
  return {
    ...actual,
    useRouter: () => ({ replace: mocks.replace }),
    onBeforeRouteLeave: (guard: () => boolean | Promise<boolean>) => { mocks.leaveGuard = guard },
    isNavigationFailure: (failure: unknown) => typeof failure === 'object' && failure !== null && 'type' in failure,
  }
})
vi.mock('../src/components/PageHeading.vue', async () => {
  const { defineComponent, h } = await import('vue')
  return { default: defineComponent({ setup: (_, { slots }) => () => h('header', slots.default?.()) }) }
})
vi.mock('../src/components/ErrorNotice.vue', async () => {
  const { defineComponent, h } = await import('vue')
  return { default: defineComponent({ setup: () => () => h('div') }) }
})
vi.mock('naive-ui', async () => {
  const { defineComponent, h } = await import('vue')
  const wrapper = (tag = 'div') => defineComponent({ inheritAttrs: false, setup: (_, { attrs, slots }) => () => h(tag, attrs, slots.default?.()) })
  const modal = defineComponent({ props: { show: Boolean }, inheritAttrs: false, setup: (props, { attrs, slots }) => () => props.show ? h('section', attrs, slots.default?.()) : null })
  const input = defineComponent({
    props: { value: [String, Number], modelValue: [String, Number] }, inheritAttrs: false,
    setup: (props, { attrs }) => () => h('input', { ...attrs, value: props.value ?? props.modelValue, onInput: (event: Event) => {
      const update = attrs['onUpdate:value']
      if (typeof update === 'function') update((event.target as HTMLInputElement).value)
    } }),
  })
  return {
    NAlert: wrapper(), NButton: wrapper('button'), NCard: wrapper('article'), NForm: wrapper('form'), NFormItem: wrapper(), NGrid: wrapper(), NGridItem: wrapper(),
    NInput: input, NInputNumber: input, NModal: modal, NPopconfirm: wrapper(), NSpace: wrapper(), NSpin: wrapper(), NSwitch: wrapper(), NTable: wrapper('table'), NTag: wrapper('span'),
  }
})

import Backups from '../src/pages/Backups.vue'

type TestNode = { type: string; text?: string; props: Record<string, unknown>; children: TestNode[]; parent: TestNode | null }
const renderer = createRenderer<TestNode, TestNode>({
  patchProp(node, key, _previous, next) { node.props[key] = next },
  insert(node, parent, anchor) {
    if (node.parent) { const previous = node.parent.children.indexOf(node); if (previous >= 0) node.parent.children.splice(previous, 1) }
    node.parent = parent
    const index = anchor ? parent.children.indexOf(anchor) : -1
    if (index < 0) parent.children.push(node); else parent.children.splice(index, 0, node)
  },
  remove(node) { if (node.parent) { const index = node.parent.children.indexOf(node); if (index >= 0) node.parent.children.splice(index, 1); node.parent = null } },
  createElement(type) { return { type, props: {}, children: [], parent: null } },
  createText(text) { return { type: '#text', text, props: {}, children: [], parent: null } },
  createComment(text) { return { type: '#comment', text, props: {}, children: [], parent: null } },
  setText(node, text) { node.text = text },
  setElementText(node, text) { node.text = text; node.children = [] },
  parentNode(node) { return node.parent },
  nextSibling(node) { if (!node.parent) return null; return node.parent.children[node.parent.children.indexOf(node) + 1] ?? null },
  insertStaticContent(content, parent, anchor) {
    const node: TestNode = { type: '#static', text: content, props: {}, children: [], parent: null }
    if (node.parent) { const previous = node.parent.children.indexOf(node); if (previous >= 0) node.parent.children.splice(previous, 1) }
    node.parent = parent
    const index = anchor ? parent.children.indexOf(anchor) : -1
    if (index < 0) parent.children.push(node); else parent.children.splice(index, 0, node)
    return [node, node]
  },
})
type BackupPageState = {
  prepareBackup: (entry: BackupsView['items'][number]) => Promise<void>
  restoreConfirm: string
  confirmRestore: () => Promise<void>
  openExport: (entry: BackupsView['items'][number] | null) => void
  exportPassphrase: string
  exportRepeat: string
  exportBackup: () => Promise<void>
}
async function confirmPreparedRestore(): Promise<void> {
  const instance = app?._instance as unknown as { setupState?: BackupPageState } | undefined
  const state = instance?.setupState
  if (!state) throw new Error('备份页面未完成挂载')
  const entry = backupsView.items[0]
  if (!entry) throw new Error('测试备份缺少列表项')
  await state.prepareBackup(entry)
  await flush()
  state.restoreConfirm = '恢复'
  await state.confirmRestore()
  await flush()
}
async function flush(): Promise<void> { await Promise.resolve(); await nextTick(); await Promise.resolve(); await nextTick() }
const backupsView: BackupsView = {
  items: [{ name: 'lxsc-20261216-040000-auto.lxscbak', kind: 'auto', createdAt: 1000, size: 1024, hostVersion: '1.0.0', schemaVersion: 1, keyIncluded: true, target: 'webdav' }],
  targets: [{ target: 'webdav', enabled: true, ok: true, count: 1, usageBytes: 1024 }, { target: 's3', enabled: false, ok: true, count: 0, usageBytes: 0 }],
  settings: { auto: true, time: '04:00', keep: 7, hasPassphrase: false, webdav: { enabled: true, url: 'https://example.test', username: '', hasPassword: false, path: '' }, s3: { enabled: false, endpoint: '', region: '', bucket: '', accessKeyId: '', hasSecretAccessKey: false, prefix: '', forcePathStyle: false } }, nextAutoAt: 2000, lastAuto: null, running: false, keyMode: 'file', usageBytes: 1024, lastRestore: null,
}
const restorePlan: RestorePlan = {
  token: 'restore-plan', expiresAt: Date.now() + 60000,
  summary: { name: '备份', kind: 'auto', createdAt: 1000, hostVersion: '1.0.0', schemaVersion: 1, currentSchemaVersion: 1, keyMode: 'file', users: 1, playlists: 1, sourceInstances: 1, plugins: [] }, warnings: [],
}
let app: ReturnType<typeof renderer.createApp> | null = null

afterEach(() => {
  app?.unmount(); app = null
  vi.clearAllMocks(); vi.restoreAllMocks(); vi.unstubAllGlobals()
})

describe('备份恢复页面组件', () => {
  async function mountPage(): Promise<TestNode> {
    vi.stubGlobal('window', { addEventListener: vi.fn(), removeEventListener: vi.fn(), location: { assign: mocks.assign, reload: mocks.reload } })
    mocks.list.mockResolvedValue(backupsView); mocks.prepare.mockResolvedValue(restorePlan); mocks.confirm.mockResolvedValue({ restarting: true }); mocks.poll.mockResolvedValue('ready')
    mocks.replace.mockImplementation(async () => {
      if (mocks.leaveGuard && !await mocks.leaveGuard()) return { type: 4 }
      return undefined
    })
    const root: TestNode = { type: 'root', props: {}, children: [], parent: null }
    ;(Backups as unknown as { render: () => null }).render = () => null
    app = renderer.createApp(Backups); app.provide(ssrContextKey, { modules: new Set<string>() }); app.mount(root)
    await flush()
    return root
  }
  it('健康检查确认会话已失效后，先解除离开守卫再导航到恢复提示登录页', async () => {
    await mountPage()
    await confirmPreparedRestore()
    expect(mocks.confirm).toHaveBeenCalledWith('restore-plan')
    expect(mocks.poll).toHaveBeenCalledTimes(1)
    expect(mocks.clearSession).toHaveBeenCalledTimes(1)
    expect(mocks.replace).toHaveBeenCalledWith({ path: '/login', query: { restored: '1' } })
    expect(mocks.assign).not.toHaveBeenCalled()
  })
  it('路由导航返回失败时退化为完整页面跳转', async () => {
    await mountPage()
    mocks.replace.mockImplementation(async () => ({ type: 4 }))
    await confirmPreparedRestore()
    expect(mocks.replace).toHaveBeenCalledWith({ path: '/login', query: { restored: '1' } })
    expect(mocks.assign).toHaveBeenCalledWith('/web/login?restored=1')
  })
  it('直接导出当前备份调用 exportLive 并触发本地下载', async () => {
    await mountPage()
    const click = vi.fn(); const remove = vi.fn(); const link = { href: '', download: '', rel: '', click, remove }
    vi.stubGlobal('document', { createElement: vi.fn(() => link), body: { append: vi.fn() } })
    mocks.exportLive.mockResolvedValue({ url: '/web/api/backups/downloads/live-tok', expiresAt: Date.now() + 60000, encrypted: true, filename: 'lxsc-backup-20261218-170000-encrypted.lxscbak' })
    const state = (app?._instance as unknown as { setupState?: BackupPageState } | undefined)?.setupState
    if (!state) throw new Error('备份页面未完成挂载')
    state.openExport(null)
    state.exportPassphrase = '12345678'
    state.exportRepeat = '12345678'
    await state.exportBackup()
    expect(mocks.exportLive).toHaveBeenCalledWith('12345678')
    expect(mocks.export).not.toHaveBeenCalled()
    expect(link.href).toBe('/web/api/backups/downloads/live-tok')
    expect(link.download).toBe('lxsc-backup-20261218-170000-encrypted.lxscbak')
    expect(click).toHaveBeenCalledTimes(1)
    expect(mocks.notify).toHaveBeenCalledWith('加密备份下载已开始')
  })
})
