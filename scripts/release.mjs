// 发布计划固定到一个 Tag。插件 ID 只来自通过清单和 Cargo 校验的工作区。
import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { generateIndex, pluginDirectories } from './generate-plugin-index.mjs'
import { packagePlugin, readManifest, requireValue, validVersion, validateIndex } from './plugin-tools.mjs'
import { pluginChanges } from './release-changes.mjs'

const readJson = path => JSON.parse(readFileSync(path, 'utf8'))
const marketPath = 'plugins/index.json'

export function workspace() {
  const metadata = JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--offline', '--no-deps', '--format-version=1']))
  const packages = new Map(metadata.packages.map(pkg => [pkg.name, pkg]))
  const plugins = pluginDirectories().map(directory => {
    const manifest = readManifest(directory)
    const pkg = packages.get(`lxsc-plugin-${manifest.id}`)
    requireValue(pkg?.manifest_path === join(directory, 'Cargo.toml') && pkg.version === manifest.version,
      `${manifest.id} 的 Cargo 包路径或版本与插件清单不一致`)
    requireValue(pkg.targets.some(target => target.kind.includes('bin') && target.name === pkg.name),
      `${manifest.id} 缺少正式二进制入口`)
    return { ...manifest, directory }
  })
  const ids = new Set(plugins.map(plugin => plugin.id))
  requireValue(ids.size === plugins.length, '工作区插件 ID 重复')
  const market = validateIndex(readJson(marketPath))
  for (const entry of market.plugins) {
    requireValue(ids.has(entry.id), `缺少官方插件目录 ${entry.id}`)
  }
  return { hostVersion: packages.get('lxsc-host').version, plugins }
}

// 稳定市场不含预发布。以数值比较版本核心，避免把 0.1.10 排在 0.1.9 之前。
function compareCore(left, right) {
  const parts = value => value.split(/[-+]/, 1)[0].split('.').map(BigInt)
  const a = parts(left)
  const b = parts(right)
  for (let i = 0; i < 3; i++) {
    if (a[i] !== b[i]) return a[i] > b[i] ? 1 : -1
  }
  return 0
}

function latestStable(entry, protocol) {
  return entry?.versions
    .filter(item => item.protocol === protocol && !item.version.split('+')[0].includes('-'))
    .sort((a, b) => compareCore(b.version, a.version))[0]
}

function publishedTag(plugin, previous) {
  const path = new URL(previous.url).pathname
  const tag = path.match(/\/releases\/download\/([A-Za-z0-9_.-]+)\/[^/]+$/)?.[1]
  requireValue(tag && tag !== '.' && tag !== '..', `无法确定 ${plugin.id} 的上次发布标签`)
  return tag
}

export function releasePlan({ hostVersion, plugins }, market, tag, selection = 'auto', changes = pluginChanges) {
  requireValue(/^[A-Za-z0-9_.-]{1,128}$/.test(tag), '请使用不带构建元信息的发布标签')
  const host = tag.startsWith('v')
  const single = plugins.find(plugin => tag === `plugin-${plugin.id}-v${plugin.version}`)
  if (host) {
    requireValue(validVersion(tag.slice(1)) && tag.slice(1) === hostVersion, '宿主标签必须与宿主 Cargo 版本一致')
  } else if (single) {
    requireValue(selection === 'auto' || selection === single.id, '单插件标签只能发布对应的插件')
    selection = single.id
  } else {
    requireValue(/^plugins-[a-zA-Z0-9][a-zA-Z0-9_.-]*$/.test(tag), '请核对插件 ID、插件版本和发布标签')
  }
  const prerelease = host ? hostVersion.includes('-') : Boolean(single?.version.includes('-'))
  const requested = selection.split(',').map(id => id.trim())
  if (!['auto', 'all', 'none'].includes(selection)) {
    requireValue(new Set(requested).size === requested.length && requested.every(id => plugins.some(plugin => plugin.id === id)),
      '插件列表含未知、空或重复 ID')
  }

  const ids = []
  const report = []
  for (const plugin of plugins) {
    const { id, kind, version, protocol, directory } = plugin
    const entry = market.plugins.find(item => item.id === id)
    requireValue(!entry || entry.kind === kind, `${id} 的插件类型与市场不一致`)
    const previous = latestStable(entry, protocol)
    const candidate = selection === 'auto' || selection === 'all' || requested.includes(id)
    if (!candidate) {
      report.push({ id, previous: previous?.version, version, selected: false })
      continue
    }
    const inputs = previous ? changes(directory, publishedTag(plugin, previous)) : []
    const newer = !previous || compareCore(version, previous.version) > 0
    const eligible = newer && (!previous || inputs.length > 0) && version.includes('-') === prerelease && !version.includes('+')
    if (selection !== 'auto') {
      requireValue(eligible, `${id} 需要有实际改动、比稳定版更高的版本号，并与发布通道匹配`)
    }
    if (eligible) ids.push(id)
    report.push({ id, previous: previous?.version, version, inputs, selected: eligible })
  }
  requireValue(host || ids.length > 0, '没有可发布的插件，请核对改动和独立版本号')
  return { host, prerelease, ids, report }
}

// 同一版本可重放，不能换包。只合并本次提交的版本，保留历史、首页地址和其他插件。
export function mergeIndex(current, delta) {
  const result = structuredClone(validateIndex(current))
  for (const next of validateIndex(delta).plugins) {
    const previous = result.plugins.find(entry => entry.id === next.id)
    if (!previous) {
      result.plugins.push(next)
      continue
    }
    requireValue(previous.kind === next.kind, '已发布的插件类型不能改变')
    for (const version of next.versions) {
      const existing = previous.versions.find(item => item.version === version.version && item.protocol === version.protocol)
      if (existing) {
        requireValue(['sha256', 'size', 'url'].every(key => existing[key] === version[key]), '已发布的同版本资产不能替换')
        continue
      }
      const latest = latestStable(previous, version.protocol)
      requireValue(!latest || compareCore(version.version, latest.version) > 0, '发布版本已落后于当前市场')
      previous.versions.push(version)
      previous.name = next.name
      previous.description = next.description
    }
  }
  return validateIndex(result)
}

function serialize(index) {
  const text = `${JSON.stringify(index, null, 2)}\n`
  requireValue(Buffer.byteLength(text) <= 4 * 1024 * 1024, '索引超过宿主 4 MiB 限制')
  return text
}

export function packageRelease(ids, base, host, market, output = '.ci/release', bins = '.ci/bin') {
  const directories = pluginDirectories().filter(dir => ids.includes(readManifest(dir).id))
  requireValue(directories.length === ids.length, '打包清单与发布计划不匹配')
  for (const directory of directories) {
    const { id, version } = readManifest(directory)
    packagePlugin([directory, join(output, `${id}-${version}.tar.gz`),
      '--bin', `linux-amd64=${bins}/amd64/lxsc-plugin-${id}`,
      '--bin', `linux-arm64=${bins}/arm64/lxsc-plugin-${id}`])
  }
  const delta = generateIndex(directories, output, base)
  // 宿主 Release 提供完整的固定索引。未重发的插件继续指向原始包。
  const snapshot = mergeIndex(market, delta)
  writeFileSync(join(output, 'index.json'), serialize(host ? snapshot : delta))
}

export function publishedDelta(index, ids, base) {
  const plugins = ids.map(id => {
    const plugin = index.plugins.find(entry => entry.id === id)
    requireValue(plugin, `发布索引缺少 ${id}`)
    const versions = plugin.versions.filter(item => item.url === `${base}/${id}-${item.version}.tar.gz`)
    requireValue(versions.length === 1 && !/[-+]/.test(versions[0].version), `${id} 缺少唯一的稳定版本资产`)
    return { ...plugin, versions }
  })
  return validateIndex({ index: 1, plugins })
}

function main([command, ...args]) {
  if (command === 'check') {
    workspace()
  } else if (command === 'plan') {
    const [tag, selection, file = marketPath] = args
    const plan = releasePlan(workspace(), validateIndex(readJson(file)), tag, selection)
    console.log(JSON.stringify(plan, null, 2))
  } else if (command === 'package') {
    const [ids, base, host, file] = args
    packageRelease(JSON.parse(ids), base, host === 'true', validateIndex(readJson(file)))
  } else if (command === 'merge') {
    const [ids, base, tag] = args
    const file = readJson('.ci/index-file.json')
    const original = Buffer.from(file.content, 'base64').toString('utf8')
    const published = validateIndex(readJson('.ci/published/index.json'))
    const index = mergeIndex(JSON.parse(original), publishedDelta(published, JSON.parse(ids), base))
    const updated = serialize(index)
    if (updated !== original) {
      console.log(JSON.stringify({ message: `ci: 更新 ${tag} 官方插件索引`, branch: 'main', sha: file.sha,
        content: Buffer.from(updated).toString('base64') }))
    }
  } else {
    throw new Error('请选择 check、plan、package 或 merge')
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main(process.argv.slice(2))
  } catch (error) {
    console.error(error.message)
    process.exitCode = 2
  }
}
