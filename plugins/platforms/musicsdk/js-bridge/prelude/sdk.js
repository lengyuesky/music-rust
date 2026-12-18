// musicSdk 的最小启动层；底层定时器、URL、日志与受限 HTTP 由 lxsc-jsrt 提供。
import { Buffer as NodeBuffer } from 'buffer'
import crypto from '../shims/crypto.js'
import zlib from '../shims/zlib.js'
import needle from '../shims/needle.js'
import iconv from '../shims/iconv-lite.js'
import dns from '../shims/dns.js'

const g = globalThis
// 与 Go 的 feross/buffer 语义一致，Rust 返回的二进制也通过此 Buffer 包装。
g.Buffer = NodeBuffer
g.global = g
g.window = g
g.self = g
if (typeof g.navigator !== 'object') g.navigator = { userAgent: 'Mozilla/5.0', language: 'zh-CN', platform: 'Win32' }
if (typeof g.location !== 'object') g.location = { href: 'https://localhost/', protocol: 'https:', host: 'localhost', hostname: 'localhost', pathname: '/', search: '', hash: '' }
if (typeof g.document !== 'object') g.document = { cookie: '', createElement() { return {} }, getElementsByTagName() { return [] }, addEventListener() {}, removeEventListener() {} }
if (typeof g.addEventListener !== 'function') { g.addEventListener = () => {}; g.removeEventListener = () => {} }
if (typeof g.atob !== 'function') g.atob = value => Buffer.from(String(value), 'base64').toString('binary')
if (typeof g.btoa !== 'function') g.btoa = value => Buffer.from(String(value), 'binary').toString('base64')
g.crypto = crypto
if (typeof g.process !== 'object') g.process = { env: {}, versions: { node: '20.0.0' }, platform: 'linux' }
if (typeof g.process.nextTick !== 'function') g.process.nextTick = (callback, ...args) => Promise.resolve().then(() => callback(...args))
if (typeof g.queueMicrotask !== 'function') g.queueMicrotask = callback => Promise.resolve().then(callback)
// 不提供动态加载器或文件系统，也不暴露宿主环境变量。
const modules = Object.assign(Object.create(null), { crypto, zlib, needle, dns, 'iconv-lite': iconv, buffer: { Buffer: NodeBuffer }, url: { URL: g.URL, URLSearchParams: g.URLSearchParams } })
g.require = name => {
  const key = String(name).replace(/^node:/, '')
  if (Object.prototype.hasOwnProperty.call(modules, key)) return modules[key]
  throw new Error(`未提供模块 ${name}`)
}
