// 打包与索引共用的协议 v1 校验；规则对应 lxsc-proto/manifest.rs 和宿主 store/index.rs。
// 仅依赖 Node 标准库，不安装依赖、不执行插件，也不向磁盘解包不可信归档。
import { createHash } from 'node:crypto'
import { existsSync, lstatSync, readFileSync, readdirSync, writeFileSync } from 'node:fs'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { gzipSync, gunzipSync } from 'node:zlib'

export const targets = ['linux-amd64', 'linux-arm64']
export const packageLimit = 256 * 1024 * 1024
export const kinds = { source: 'sources', platform: 'platforms', service: 'services' }
const capabilities = ['search.tracks', 'search.artists', 'search.albums', 'track', 'boards', 'songlists', 'songlist.tags', 'artist', 'artist.albums', 'album', 'lyric', 'pic']
export function requireValue(condition, message) { if (!condition) throw new Error(message) }
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value)
const string = value => typeof value === 'string'
const uint = (value, max = 0xffffffff) => Number.isSafeInteger(value) && value >= 0 && value <= max
const pluginId = value => string(value) && /^[a-z][a-z0-9-]{1,31}$/.test(value) && !['host', 'web'].includes(value)
export const safePath = value => string(value) && value.length > 0 && !value.startsWith('/') && !/^[A-Za-z]:/.test(value) && !/[\\\0]/.test(value) && value.split('/').every(part => part !== '' && part !== '.' && part !== '..')
export const sha256 = bytes => createHash('sha256').update(bytes).digest('hex')
export function validVersion(value) {
  if (!string(value)) return false
  const match = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/.exec(value)
  return !!match && match.slice(1, 4).every(part => BigInt(part) <= 0xffffffffffffffffn) && (!match[4] || match[4].split('.').every(part => !/^[0-9]+$/.test(part) || part === '0' || !part.startsWith('0')))
}
export function validateUrl(value) {
  requireValue(string(value) && Buffer.byteLength(value) <= 4096, '下载 URL 必须是至多 4096 字节的字符串')
  let url
  try { url = new URL(value) } catch { throw new Error('下载 URL 格式无效') }
  requireValue(['http:', 'https:'].includes(url.protocol) && url.hostname && !url.username && !url.password && !value.includes('#'), '下载 URL 仅支持无凭据、无片段的 HTTP/HTTPS 地址')
  return url
}
function fields(values, label) {
  requireValue(Array.isArray(values), `${label} 必须是字段数组`)
  const seen = new Set()
  for (const field of values) {
    requireValue(object(field) && string(field.key) && /^[A-Za-z][A-Za-z0-9_]{0,63}$/.test(field.key) && !seen.has(field.key), `${label} 字段键无效或重复`)
    seen.add(field.key)
    requireValue(string(field.label) && typeof field.required === 'boolean' && ['string', 'secret', 'number', 'boolean', 'select'].includes(field.type), `${label}.${field.key} 字段描述不合法`)
    requireValue(field.help == null || string(field.help), 'help 必须是字符串')
    if (field.options != null) {
      requireValue(field.type === 'select' && Array.isArray(field.options) && field.options.every(option => object(option) && string(option.value) && string(option.label)), '仅 select 可声明合法的 options')
      requireValue(new Set(field.options.map(option => option.value)).size === field.options.length, 'options 选项值不可重复')
    }
    for (const key of ['min', 'max']) if (field[key] != null) requireValue(field.type === 'number' && Number.isFinite(field[key]), '仅 number 可声明数值范围')
    requireValue(field.min == null || field.max == null || field.min <= field.max, 'min 不能大于 max')
    if (field.default != null) {
      const valid = ['string', 'secret'].includes(field.type) ? string(field.default)
        : field.type === 'boolean' ? typeof field.default === 'boolean'
        : field.type === 'number' ? Number.isFinite(field.default) && (field.min == null || field.default >= field.min) && (field.max == null || field.default <= field.max)
        : string(field.default) && field.options?.some(option => option.value === field.default)
      requireValue(valid, 'default 与字段类型、范围或选项不符')
    }
  }
}
export function validateManifest(value, directory) {
  requireValue(object(value) && pluginId(value.id), '清单插件 id 无效或使用了保留字')
  requireValue(string(value.name) && string(value.description) && validVersion(value.version), '清单名称、说明或 SemVer 版本不合法')
  requireValue(Object.hasOwn(kinds, value.kind) && value.protocol === 1, '清单 kind 或 protocol 不受支持')
  requireValue(value.homepage == null || string(value.homepage), 'homepage 必须是字符串')
  requireValue(object(value.entry) && Object.keys(value.entry).length > 0, '清单至少要提供一个目标架构入口')
  for (const [target, entry] of Object.entries(value.entry)) requireValue(targets.includes(target) && safePath(entry), '清单包含不支持的架构或不安全的入口路径')
  fields(Object.hasOwn(value, 'settings') ? value.settings : [], 'settings')
  requireValue(['source', 'platform', 'service'].every(kind => kind === value.kind ? object(value[kind]) : value[kind] == null), '只能填写 kind 对应的一块清单')
  if (value.kind === 'source') {
    const source = value.source
    requireValue(['normal', 'fallback'].includes(source.role) && ['multiple', 'single'].includes(source.instances) && object(source.instance), 'source 声明不合法')
    fields(Object.hasOwn(source.instance, 'fields') ? source.instance.fields : [], 'source.instance.fields')
    const payload = source.instance.payload
    if (payload != null) requireValue(object(payload) && string(payload.label) && Array.isArray(payload.accept) && payload.accept.every(string) && uint(payload.maxBytes, Number.MAX_SAFE_INTEGER) && typeof payload.urlImport === 'boolean', 'source.instance.payload 不合法')
  } else if (value.kind === 'platform') {
    const platforms = value.platform.platforms
    requireValue(Array.isArray(platforms) && platforms.length > 0, '至少要声明一个平台')
    const seen = new Set()
    for (const platform of platforms) {
      requireValue(object(platform) && string(platform.id) && /^[a-z][a-z0-9]{1,7}$/.test(platform.id) && !seen.has(platform.id) && string(platform.name), '平台标识无效或重复')
      seen.add(platform.id)
      requireValue(Array.isArray(platform.capabilities) && platform.capabilities.every(item => capabilities.includes(item)) && ['search.tracks', 'track'].every(item => platform.capabilities.includes(item)), '平台能力不合法或缺少 search.tracks / track')
    }
  } else {
    const service = value.service
    requireValue(string(service.segment) && /^[a-z][a-z0-9-]{0,31}$/.test(service.segment) && string(service.label), '服务路径段或名称不合法')
    const roots = Object.hasOwn(service, 'rootPaths') ? service.rootPaths : []
    requireValue(Array.isArray(roots) && roots.every(root => string(root) && root.startsWith('/') && root.slice(1).split('/').every(part => part !== '.' && part !== '..' && /^[A-Za-z0-9._~!$&'()*+,;=:@-]+$/.test(part))), '服务根挂载路径不合法')
  }
  if (directory) requireValue(basename(resolve(directory)) === value.id && basename(dirname(resolve(directory))) === kinds[value.kind], '插件目录 id / 类型目录与清单不一致')
  return value
}
export function readManifest(directory) { return validateManifest(JSON.parse(readFileSync(join(directory, 'plugin.json'), 'utf8')), directory) }
export function validateIndex(value) {
  requireValue(object(value) && value.index === 1 && Array.isArray(value.plugins), '索引必须是 index: 1 与 plugins 数组')
  const ids = new Set()
  for (const plugin of value.plugins) {
    requireValue(object(plugin) && pluginId(plugin.id) && !ids.has(plugin.id), '索引插件 id 无效或重复')
    ids.add(plugin.id)
    requireValue(Object.hasOwn(kinds, plugin.kind) && string(plugin.name) && string(plugin.description) && Array.isArray(plugin.versions), '索引插件字段不合法')
    const versions = new Set()
    for (const version of plugin.versions) {
      requireValue(object(version) && validVersion(version.version) && uint(version.protocol) && uint(version.size, Number.MAX_SAFE_INTEGER), '索引版本、协议或 size 不合法')
      requireValue(string(version.sha256) && /^[0-9a-fA-F]{64}$/.test(version.sha256), 'SHA-256 必须是 64 位十六进制')
      validateUrl(version.url)
      const key = `${version.version}:${version.protocol}`
      requireValue(!versions.has(key), '索引中的版本与协议组合重复')
      versions.add(key)
    }
  }
  return value
}

// 严格读取普通 ustar 归档：与宿主一样拒绝扩展头、链接、重复路径和尾随隐藏内容。
function text(buffer) { return buffer.subarray(0, buffer.indexOf(0) < 0 ? buffer.length : buffer.indexOf(0)).toString('utf8') }
function octal(buffer) {
  const value = text(buffer).trim()
  requireValue(/^[0-7]+$/.test(value), '归档数值头不合法')
  return Number.parseInt(value, 8)
}
export function readPackage(file) {
  requireValue(lstatSync(file).isFile(), '插件包必须是普通文件')
  const compressed = readFileSync(file)
  requireValue(compressed.length > 0 && compressed.length <= packageLimit, '压缩包大小超限')
  const archive = gunzipSync(compressed, { maxOutputLength: packageLimit })
  requireValue(archive.length % 512 === 0, '归档被截断')
  const entries = new Map()
  let offset = 0
  let ended = false
  while (offset + 512 <= archive.length) {
    const header = archive.subarray(offset, offset + 512)
    if (header.every(byte => byte === 0)) {
      requireValue(offset + 1024 <= archive.length && archive.subarray(offset).every(byte => byte === 0), '归档终止块缺失或其后有隐藏条目')
      ended = true
      break
    }
    const checksum = header.reduce((sum, byte, index) => sum + (index >= 148 && index < 156 ? 32 : byte), 0)
    requireValue(checksum === octal(header.subarray(148, 156)), '归档头校验和不匹配')
    const prefix = text(header.subarray(345, 500))
    const name = `${prefix ? `${prefix}/` : ''}${text(header.subarray(0, 100))}`
    const type = header[156]
    requireValue(type === 0 || type === 48 || type === 53, '归档不能包含链接、扩展头或特殊文件')
    const path = type === 53 && name.endsWith('/') ? name.slice(0, -1) : name
    requireValue(safePath(path) && !entries.has(path) && entries.size < 32768, '归档路径不安全、重复或条目超限')
    const size = octal(header.subarray(124, 136))
    const start = offset + 512
    offset = start + Math.ceil(size / 512) * 512
    requireValue(offset <= archive.length && (type !== 53 || size === 0), '归档内容被截断或目录带有正文')
    entries.set(path, { type, bytes: archive.subarray(start, start + size), mode: octal(header.subarray(100, 108)) })
  }
  requireValue(ended, '归档没有终止块')
  const entry = entries.get('plugin.json')
  requireValue(entry && entry.type !== 53 && entry.bytes.length <= 1024 * 1024, '根目录缺少普通 plugin.json 或清单超过 1 MiB')
  const manifest = validateManifest(JSON.parse(entry.bytes.toString('utf8')))
  for (const path of Object.values(manifest.entry)) requireValue(entries.has(path) && entries.get(path).type !== 53, '清单入口没有对应的普通文件')
  return { manifest, entries, sha256: sha256(compressed), size: compressed.length }
}
function header(path, size, mode, epoch) {
  const result = Buffer.alloc(512)
  let name = path
  let prefix = ''
  if (Buffer.byteLength(name) > 100) {
    const cuts = [...name.matchAll(/\//g)].map(match => match.index).reverse()
    const cut = cuts.find(index => Buffer.byteLength(name.slice(0, index)) <= 155 && Buffer.byteLength(name.slice(index + 1)) <= 100)
    requireValue(cut !== undefined, '包内路径超过 ustar 可表示范围')
    prefix = name.slice(0, cut); name = name.slice(cut + 1)
  }
  result.write(name, 0, 100, 'utf8')
  for (const [offset, length, value] of [[100, 8, mode], [108, 8, 0], [116, 8, 0], [124, 12, size], [136, 12, epoch]]) {
    const encoded = value.toString(8).padStart(length - 1, '0')
    requireValue(encoded.length < length, '归档数值超过 ustar 范围')
    result.write(encoded, offset, length - 1, 'ascii')
  }
  result.fill(32, 148, 156)
  result[156] = 48
  result.write('ustar\0', 257, 6, 'ascii'); result.write('00', 263, 2, 'ascii')
  result.write(prefix, 345, 155, 'utf8')
  result.write(result.reduce((sum, byte) => sum + byte, 0).toString(8).padStart(6, '0'), 148, 6, 'ascii')
  result[154] = 0; result[155] = 32
  return result
}
export function packagePlugin(args) {
  const usage = '用法：scripts/package-plugin <插件目录> <编译产物> <输出.tar.gz> [linux-amd64|linux-arm64]\n或：scripts/package-plugin <插件目录> <输出.tar.gz> --bin linux-amd64=<路径> --bin linux-arm64=<路径>'
  requireValue(args.length >= 3, usage)
  const directory = args[0]
  let output
  const binaries = new Map()
  if (args[2] === '--bin') {
    output = args[1]
    requireValue(args.length >= 4 && args.length % 2 === 0, usage)
    for (let index = 2; index < args.length; index += 2) {
      requireValue(args[index] === '--bin', usage)
      const equal = args[index + 1].indexOf('=')
      requireValue(equal > 0, '--bin 必须是 linux-架构=路径')
      const target = args[index + 1].slice(0, equal)
      requireValue(targets.includes(target) && !binaries.has(target), '目标架构不支持或重复')
      binaries.set(target, args[index + 1].slice(equal + 1))
    }
  } else {
    requireValue(args.length === 3 || args.length === 4, usage)
    output = args[2]
    const target = args[3] ?? (process.platform === 'linux' ? ({ x64: 'linux-amd64', arm64: 'linux-arm64' })[process.arch] : undefined)
    requireValue(targets.includes(target), '请在 Linux 容器内执行，或显式指定 linux-amd64 / linux-arm64')
    binaries.set(target, args[1])
  }
  requireValue(output.endsWith('.tar.gz'), '输出文件须以 .tar.gz 结尾')
  const manifest = validateManifest(JSON.parse(readFileSync(join(directory, 'plugin.json'), 'utf8')))
  const files = new Map()
  const entry = {}
  for (const target of targets) {
    if (!binaries.has(target)) continue
    const path = manifest.entry[target]
    requireValue(string(path) && new RegExp(`^bin/${target}/[A-Za-z0-9_-][A-Za-z0-9._-]*$`).test(path), 'entry 必须指向目标 bin 目录中的单个可执行文件')
    const binary = binaries.get(target)
    requireValue(binary && lstatSync(binary).isFile() && lstatSync(binary).size > 0 && lstatSync(binary).size <= packageLimit, '编译产物必须是非空普通文件且不超过 256 MiB')
    entry[target] = path
    files.set(path, { bytes: readFileSync(binary), mode: 0o755 })
  }
  // 单架构模式仍删除未随包提供的 entry，多架构模式保留实际给出的全部入口。
  manifest.entry = entry
  files.set('plugin.json', { bytes: Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`), mode: 0o644 })
  function resource(source, destination) {
    const stat = lstatSync(source)
    requireValue(safePath(destination), '资源路径不安全')
    if (stat.isDirectory()) {
      for (const name of readdirSync(source).sort()) resource(join(source, name), `${destination}/${name}`)
    } else {
      requireValue(stat.isFile() && stat.size <= packageLimit, '资源不能是链接、特殊文件或超限文件')
      files.set(destination, { bytes: readFileSync(source), mode: 0o644 })
    }
  }
  const available = new Set(readdirSync(directory))
  for (const name of ['NOTICE', 'LICENSE', 'licenses', 'resources']) if (available.has(name)) resource(join(directory, name), name)
  const patches = 'js-bridge/vendor/PATCHES.md'
  if (existsSync(join(directory, patches))) resource(join(directory, patches), patches)
  if (!files.has('LICENSE')) resource(join(dirname(fileURLToPath(import.meta.url)), '../LICENSE'), 'LICENSE')
  const epoch = Number(process.env.SOURCE_DATE_EPOCH ?? 0)
  requireValue(uint(epoch, 0o77777777777), 'SOURCE_DATE_EPOCH 必须是非负且符合 ustar 范围的整数')
  const blocks = []
  let total = 1024
  for (const [path, file] of [...files.entries()].sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0)) {
    const padded = Math.ceil(file.bytes.length / 512) * 512
    total += 512 + padded
    requireValue(total <= packageLimit && files.size <= 32768, '插件解包总大小或条目数超过宿主上限')
    blocks.push(header(path, file.bytes.length, file.mode, epoch), file.bytes, Buffer.alloc(padded - file.bytes.length))
  }
  blocks.push(Buffer.alloc(1024))
  const compressed = gzipSync(Buffer.concat(blocks, total), { level: 9 })
  requireValue(compressed.length <= packageLimit, '压缩包超过宿主上限')
  writeFileSync(output, compressed)
  return output
}
