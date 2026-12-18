#!/usr/bin/env node
// 按真实双架构插件包生成官方索引；--check 不写文件，并校验源码树里的全部插件清单。
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readManifest, readPackage, requireValue, targets, validateIndex, validateUrl } from './plugin-tools.mjs'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
export function pluginDirectories() {
  return ['sources', 'platforms', 'services'].flatMap(kind => {
    const directory = join(root, 'plugins', kind)
    return existsSync(directory) ? readdirSync(directory, { withFileTypes: true }).filter(entry => entry.isDirectory() && existsSync(join(directory, entry.name, 'plugin.json'))).map(entry => join(directory, entry.name)) : []
  })
}
export function generateIndex(directories, packages, base) {
  const prefix = validateUrl(base)
  requireValue(!prefix.search, 'Release 下载前缀不能带查询串')
  const plugins = directories.map(directory => {
    const source = readManifest(directory)
    const filename = `${source.id}-${source.version}.tar.gz`
    const packaged = readPackage(join(packages, filename))
    const manifest = packaged.manifest
    requireValue(['id', 'kind', 'name', 'description', 'version', 'protocol'].every(key => source[key] === manifest[key]), '包内清单与插件源码目录身份、版本或说明不一致')
    requireValue(targets.every(target => manifest.entry[target] && packaged.entries.has(manifest.entry[target])), '官方索引只发布同时包含 linux-amd64 和 linux-arm64 的包')
    const url = `${base.replace(/\/+$/, '')}/${encodeURIComponent(filename)}`
    return { id: manifest.id, kind: manifest.kind, name: manifest.name, description: manifest.description, versions: [{ version: manifest.version, protocol: manifest.protocol, url, sha256: packaged.sha256, size: packaged.size }] }
  })
  return validateIndex({ index: 1, plugins })
}
export function main(args) {
  const usage = '用法：scripts/generate-plugin-index.mjs --packages <包目录> --base-url <Release下载前缀> [--output plugins/index.json] <插件目录...>\n校验：scripts/generate-plugin-index.mjs --check [plugins/index.json] [插件目录...]'
  const positionals = []
  const options = {}
  for (let index = 0; index < args.length; index++) {
    const argument = args[index]
    if (argument === '--check') { requireValue(!options.check, usage); options.check = true }
    else if (['--packages', '--base-url', '--output'].includes(argument)) {
      requireValue(!options[argument] && index + 1 < args.length && !args[index + 1].startsWith('--'), usage)
      options[argument] = args[++index]
    } else { requireValue(!argument.startsWith('--'), usage); positionals.push(argument) }
  }
  if (options.check) {
    requireValue(!options['--packages'] && !options['--base-url'] && !options['--output'], usage)
    const file = positionals[0]?.endsWith('.json') ? positionals.shift() : join(root, 'plugins/index.json')
    const bytes = readFileSync(file)
    requireValue(bytes.length <= 4 * 1024 * 1024, '索引超过宿主 4 MiB 限制')
    const index = validateIndex(JSON.parse(bytes.toString('utf8')))
    const directories = positionals.length ? positionals : pluginDirectories()
    const manifests = directories.map(readManifest)
    requireValue(new Set(manifests.map(manifest => manifest.id)).size === manifests.length, '清单插件 id 重复')
    for (const manifest of manifests) {
      const entry = index.plugins.find(plugin => plugin.id === manifest.id)
      requireValue(entry && entry.kind === manifest.kind, '官方索引缺少已声明插件或 kind 不一致')
    }
    console.log(`索引结构合法：${index.plugins.length} 个插件；${manifests.length} 份清单通过协议与目录身份校验`)
    return
  }
  requireValue(options['--packages'] && options['--base-url'] && positionals.length > 0, usage)
  const index = generateIndex(positionals, options['--packages'], options['--base-url'])
  const output = options['--output'] ?? join(root, 'plugins/index.json')
  const serialized = `${JSON.stringify(index, null, 2)}\n`
  requireValue(Buffer.byteLength(serialized) <= 4 * 1024 * 1024, '索引超过宿主 4 MiB 限制')
  mkdirSync(dirname(resolve(output)), { recursive: true })
  writeFileSync(output, serialized)
  console.log(`已生成 ${output}：${index.plugins.length} 个真实双架构包，SHA-256 与 size 均从包字节计算`)
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { main(process.argv.slice(2)) } catch (error) { console.error(error.message); process.exitCode = 2 }
}
