#!/usr/bin/env node
// 官方插件包随源码放在 plugins/<类型>/<id>/dist/，每个插件只保留最新的一个双架构包。
// 索引按包字节计算 SHA-256 与 size，下载地址指向仓库原始文件；--check / --stale 不写文件。
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { kinds, readManifest, readPackage, requireValue, targets, validateIndex, validateUrl } from './plugin-tools.mjs'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
export const distName = 'dist'

export function pluginDirectories() {
  return ['sources', 'platforms', 'services'].flatMap(kind => {
    const directory = join(root, 'plugins', kind)
    // 显式排序，保证不同文件系统生成的索引顺序一致。
    return existsSync(directory) ? readdirSync(directory, { withFileTypes: true }).filter(entry => entry.isDirectory() && existsSync(join(directory, entry.name, 'plugin.json'))).map(entry => entry.name).sort().map(name => join(directory, name)) : []
  })
}

// 包内清单就是打包时的源码清单（entry 只保留实际打入的架构），按键排序后整体比较。
function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical)
  if (value !== null && typeof value === 'object') return Object.fromEntries(Object.keys(value).sort().map(key => [key, canonical(value[key])]))
  return value
}
const sameManifest = (left, right) => JSON.stringify(canonical(left)) === JSON.stringify(canonical(right))
const packagePath = (manifest, file) => `plugins/${kinds[manifest.kind]}/${manifest.id}/${distName}/${encodeURIComponent(file)}`
export function packageUrl(base, manifest, file) { return `${base.replace(/\/+$/, '')}/${packagePath(manifest, file)}` }

/** 读取插件目录 dist/ 里唯一的插件包；没有包时 packaged 为 null，fresh 表示包内清单与源码一致。 */
export function readDist(directory) {
  const source = readManifest(directory)
  const dist = join(directory, distName)
  // 忽略 .DS_Store 等隐藏文件，其余只能是一个插件包。
  const files = existsSync(dist) ? readdirSync(dist).filter(name => !name.startsWith('.')).sort() : []
  requireValue(files.every(name => name.endsWith('.tar.gz')), `${source.id} 的 dist 目录只能存放插件包`)
  requireValue(files.length <= 1, `${source.id} 的 dist 目录只能保留最新的一个插件包`)
  if (!files.length) return { directory, source, file: null, packaged: null, fresh: false }
  const packaged = readPackage(join(dist, files[0]))
  const manifest = packaged.manifest
  requireValue(manifest.id === source.id && manifest.kind === source.kind, `${source.id} 的包内插件身份与目录不一致`)
  requireValue(files[0] === `${manifest.id}-${manifest.version}.tar.gz`, `${source.id} 的包文件名必须是 <id>-<版本>.tar.gz`)
  requireValue(targets.every(target => manifest.entry[target] && packaged.entries.has(manifest.entry[target])), `${source.id} 的包必须同时包含 linux-amd64 和 linux-arm64`)
  return { directory, source, file: files[0], packaged, fresh: sameManifest(source, manifest) }
}
function readAll(directories) {
  const items = directories.map(readDist)
  requireValue(new Set(items.map(item => item.source.id)).size === items.length, '清单插件 id 重复')
  return items
}
function describe({ source, file, packaged }, base) {
  if (!packaged) return { id: source.id, kind: source.kind, name: source.name, description: source.description, versions: [] }
  const manifest = packaged.manifest
  return { id: manifest.id, kind: manifest.kind, name: manifest.name, description: manifest.description, versions: [{ version: manifest.version, protocol: manifest.protocol, url: packageUrl(base, manifest, file), sha256: packaged.sha256, size: packaged.size }] }
}

export function generateIndex(directories, base) {
  const prefix = validateUrl(base)
  requireValue(!prefix.search, '下载前缀不能带查询串')
  const items = readAll(directories)
  for (const item of items) requireValue(!item.packaged || item.fresh, `${item.source.id} 的插件包与源码清单不一致，请先重新打包`)
  return validateIndex({ index: 1, plugins: items.map(item => describe(item, base)) })
}

/** 只解析本仓库 Cargo.toml 的简单写法：[section] 下的 key = value。 */
function tomlSection(text, name) {
  const values = {}
  let inside = false
  for (const line of text.split(/\r?\n/)) {
    const header = /^\s*\[\[?([^\]]+)\]\]?\s*(?:#.*)?$/.exec(line)
    if (header) { inside = header[1].trim() === name; continue }
    const pair = inside && /^\s*([A-Za-z0-9_.-]+)\s*=\s*(.+?)\s*(?:#.*)?$/.exec(line)
    if (pair) values[pair[1]] = pair[2]
  }
  return values
}
export function cargoPackage(directory, workspace = root) {
  const unquote = value => /^"([^"]*)"$/.exec(value ?? '')?.[1]
  const own = tomlSection(readFileSync(join(directory, 'Cargo.toml'), 'utf8'), 'package')
  const version = own['version.workspace'] === 'true' ? unquote(tomlSection(readFileSync(join(workspace, 'Cargo.toml'), 'utf8'), 'workspace.package').version) : unquote(own.version)
  const name = unquote(own.name)
  requireValue(name && version, `不能从 ${directory}/Cargo.toml 读取包名与版本`)
  return { name, version }
}

/** 需要（重新）打包的插件：没有包，或包内清单的版本、说明、字段等与源码清单不一致。 */
export function stalePlugins(directories, { force = false, workspace = root } = {}) {
  const stale = readAll(directories).filter(item => force || !item.fresh)
  for (const { directory, source } of stale) {
    const cargo = cargoPackage(directory, workspace)
    requireValue(cargo.name === `lxsc-plugin-${source.id}`, `${source.id} 的 Cargo 包名必须是 lxsc-plugin-${source.id}`)
    requireValue(cargo.version === source.version, `${source.id} 的 plugin.json 版本 ${source.version} 与 Cargo 包版本 ${cargo.version} 不一致（握手会拒绝）`)
  }
  return stale.map(item => item.directory)
}

/** 校验索引与 dist 里的包逐项一致；源码已改版本但尚未打包的插件只返回提示，不算错误。 */
export function checkIndex(index, directories) {
  validateIndex(index)
  const items = readAll(directories)
  requireValue(index.plugins.length === items.length, '官方索引必须恰好列出全部插件目录')
  const pending = []
  for (const item of items) {
    const id = item.source.id
    const entry = index.plugins.find(plugin => plugin.id === id)
    requireValue(entry, `官方索引缺少插件 ${id}`)
    const expected = describe(item, 'https://placeholder.invalid')
    requireValue(entry.kind === expected.kind && entry.name === expected.name && entry.description === expected.description, `${id} 的索引类型、名称或说明与插件包（或未打包时的源码清单）不一致`)
    requireValue(entry.versions.length === expected.versions.length, `${id} 的索引版本必须恰好对应 dist 里的插件包`)
    if (expected.versions.length) {
      const [actual] = entry.versions
      const [wanted] = expected.versions
      requireValue(actual.version === wanted.version && actual.protocol === wanted.protocol && actual.sha256.toLowerCase() === wanted.sha256 && actual.size === wanted.size, `${id} 的索引版本、SHA-256 或 size 与 dist 插件包不一致`)
      const url = new URL(actual.url)
      const path = packagePath(item.packaged.manifest, item.file)
      requireValue(!url.search && url.pathname.endsWith(`/${path}`), `${id} 的下载地址必须指向仓库内的 ${path}`)
    }
    if (!item.fresh) pending.push(`${id}：源码清单 ${item.source.version}，${item.packaged ? `已打包 ${item.packaged.manifest.version}` : '尚未打包'}`)
  }
  return pending
}

export function main(args) {
  const usage = [
    '生成：scripts/generate-plugin-index.mjs --base-url <仓库原始文件前缀> [--output plugins/index.json] [插件目录...]',
    '校验：scripts/generate-plugin-index.mjs --check [plugins/index.json] [插件目录...]',
    '待打包：scripts/generate-plugin-index.mjs --stale [--force] [插件目录...]',
  ].join('\n')
  const positionals = []
  const options = {}
  for (let index = 0; index < args.length; index++) {
    const argument = args[index]
    if (['--check', '--stale', '--force'].includes(argument)) { requireValue(!options[argument], usage); options[argument] = true }
    else if (['--base-url', '--output'].includes(argument)) {
      requireValue(!options[argument] && index + 1 < args.length && !args[index + 1].startsWith('--'), usage)
      options[argument] = args[++index]
    } else { requireValue(!argument.startsWith('--'), usage); positionals.push(argument) }
  }
  const modes = ['--check', '--stale', '--base-url'].filter(mode => options[mode])
  requireValue(modes.length === 1 && (!options['--force'] || options['--stale']) && (!options['--output'] || options['--base-url']), usage)
  if (options['--check']) {
    const file = positionals[0]?.endsWith('.json') ? positionals.shift() : join(root, 'plugins/index.json')
    const bytes = readFileSync(file)
    requireValue(bytes.length <= 4 * 1024 * 1024, '索引超过宿主 4 MiB 限制')
    const directories = positionals.length ? positionals : pluginDirectories()
    const pending = checkIndex(JSON.parse(bytes.toString('utf8')), directories)
    console.log(`索引与 dist 插件包一致：${directories.length} 个插件通过协议、目录身份、SHA-256 与 size 校验`)
    for (const line of pending) console.log(`待打包 ${line}`)
    return
  }
  const directories = positionals.length ? positionals.map(directory => resolve(directory)) : pluginDirectories()
  if (options['--stale']) {
    for (const directory of stalePlugins(directories, { force: options['--force'] })) console.log(relative(root, directory) || '.')
    return
  }
  const index = generateIndex(directories, options['--base-url'])
  const output = options['--output'] ?? join(root, 'plugins/index.json')
  const serialized = `${JSON.stringify(index, null, 2)}\n`
  requireValue(Buffer.byteLength(serialized) <= 4 * 1024 * 1024, '索引超过宿主 4 MiB 限制')
  mkdirSync(dirname(resolve(output)), { recursive: true })
  writeFileSync(output, serialized)
  console.log(`已生成 ${output}：${index.plugins.filter(plugin => plugin.versions.length).length}/${index.plugins.length} 个插件带有 dist 双架构包，SHA-256 与 size 均从包字节计算`)
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { main(process.argv.slice(2)) } catch (error) { console.error(error.message); process.exitCode = 2 }
}
