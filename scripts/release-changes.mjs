import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync, realpathSync } from 'node:fs'
import { dirname, join, relative } from 'node:path'
import { isDeepStrictEqual } from 'node:util'
import { requireValue } from './plugin-tools.mjs'

// metadata --no-deps 无需下载 registry。沿普通依赖和构建依赖走，避免通过测试把宿主纳入插件。
function productionGraph(directory) {
  const args = ['metadata', '--format-version=1', '--locked', '--offline', '--no-deps']
  const { workspace_root: root, packages } = JSON.parse(execFileSync('cargo', args, { cwd: directory }))
  const crates = new Map(packages.map(pkg => [dirname(pkg.manifest_path), pkg]))
  const paths = []
  const dependencies = new Map()
  const keys = new Set()
  function visit(path) {
    const pkg = crates.get(path)
    requireValue(pkg, `本地依赖未列入 workspace：${path}`)
    if (dependencies.has(pkg.name)) return
    paths.push(relative(root, path))
    const names = new Set()
    dependencies.set(pkg.name, names)
    for (const dep of pkg.dependencies) {
      if (dep.kind === 'dev') continue
      keys.add(dep.rename ?? dep.name)
      names.add(dep.name)
      if (dep.path) visit(dep.path)
    }
  }
  visit(realpathSync(directory))
  return { root, paths, dependencies, keys }
}

// Cargo 生成的 lock v4 会在同名包间用版本及来源消歧。比较可达依赖边和外部包身份，
// 忽略本地版本号。外部包可能合并多个目标和 feature 的依赖，保守计入。
function lockedInputs(text, dependencies) {
  const packages = new Map()
  for (const block of text.split(/^\[\[package\]\]/m).slice(1)) {
    const name = block.match(/^name = "(.+)"/m)?.[1]
    const version = block.match(/^version = "(.+)"/m)?.[1]
    const source = block.match(/^source = "(.+)"/m)?.[1]
    const checksum = block.match(/^checksum = "(.+)"/m)?.[1]
    requireValue(name && version, 'Cargo.lock 包记录格式不受支持')
    const id = source ? [name, version, source, checksum].join(' ') : name
    const deps = Array.from(block.matchAll(/^ "(.+)",/gm), match => match[1])
    const pkg = { id, deps }
    packages.set(name, pkg)
    packages.set(`${name} ${version}`, pkg)
    if (source) packages.set(`${name} ${version} (${source.split('#')[0]})`, pkg)
  }
  const graph = new Map()
  function visit(key) {
    const pkg = packages.get(key)
    requireValue(pkg, `Cargo.lock 缺少依赖记录：${key}`)
    if (graph.has(pkg.id)) return pkg.id
    const edges = new Set()
    graph.set(pkg.id, edges)
    const production = dependencies.get(pkg.id)
    for (const dep of pkg.deps) {
      if (!production || production.has(dep.split(' ')[0])) edges.add(visit(dep))
    }
    return pkg.id
  }
  const [plugin] = dependencies.keys()
  if (packages.has(plugin)) visit(plugin)
  return graph
}

// 按本仓库的清单格式保留生产配置，版本从 workspace 继承改成显式声明也视为只改版本。
function manifestInputs(text, keys) {
  return text.split(/(?=^\[)/m).flatMap(block => {
    const lines = block.split(/\r?\n/).map(line => line.trim()).filter(line => line && !line.startsWith('#'))
    const [header, ...body] = lines
    if (/^\[(?:target\..*\.)?dev-dependencies[.\]]/.test(header)) return []
    if (/^\[profile\.(dev|test|bench)[.\]]|^\[\[(test|bench|example)\]\]/.test(header)) return []
    if (header === '[[bin]]' && /^path\s*=\s*"tests\//m.test(block)) return []
    if (header === '[package]' || header === '[workspace.package]') {
      return lines.filter(line => !/^version(?:\.workspace)?\s*=/.test(line))
    }
    if (header === '[workspace.dependencies]') {
      return body.filter(line => {
        const key = line.match(/^([\w-]+)\s*=/)?.[1]
        return !key || keys.has(key)
      })
    }
    return lines
  })
}

export function pluginChanges(directory, tag) {
  const { root, paths, dependencies, keys } = productionGraph(directory)
  const ref = `refs/tags/${tag}`
  const git = (...args) => execFileSync('git', ['-c', `safe.directory=${root}`, ...args], { cwd: root, encoding: 'utf8' })
  const scope = [...paths, 'Cargo.toml', 'Cargo.lock', '.cargo/config', '.cargo/config.toml', 'rust-toolchain',
    'rust-toolchain.toml', 'docker/build.Dockerfile', 'scripts/dx', 'scripts/package-plugin', 'scripts/plugin-tools.mjs']
  if (!existsSync(join(directory, 'LICENSE'))) scope.push('LICENSE')
  const diff = git('diff', '--no-renames', '--name-status', '-z', ref, '--', ...scope).split('\0')
  const changes = new Map()
  for (let i = 0; i + 1 < diff.length; i += 2) changes.set(diff[i + 1], diff[i])
  for (const path of git('ls-files', '--others', '--exclude-standard', '-z', '--', ...scope).split('\0')) {
    if (path) changes.set(path, 'A')
  }

  const inputs = []
  for (const [path, status] of changes) {
    const crate = paths.find(dir => path.startsWith(`${dir}/`))
    const file = crate ? path.slice(crate.length + 1) : path
    // resources 和 licenses 下的说明也是随包分发的文件。
    if (!/^(resources|licenses)\//.test(file)) {
      if (/(^|\/)(tests?|benches|examples|docs)\/|\/(?:[^/]+_)?tests?\.rs$/.test(file)) continue
      if (/(^|\/)readme(?:\.[^/]*)?$/i.test(file)) continue
    }
    let normalize
    if (path === 'Cargo.lock') normalize = text => lockedInputs(text, dependencies)
    if (file === 'Cargo.toml') normalize = text => manifestInputs(text, keys)
    if (file === 'plugin.json') normalize = text => ({ ...JSON.parse(text), version: undefined })
    if (file.startsWith('src/') && file.endsWith('.rs')) {
      // 仓库中 rustfmt 格式的顶层单测模块；其余 Rust 改动按生产代码处理。
      normalize = text => text.replace(/^#\[cfg\(test\)\]\r?\nmod tests(?:;| \{[\s\S]*?^\})$/gm, '').trimEnd()
    }
    if (status === 'M' && normalize) {
      const before = normalize(git('show', `${ref}:${path}`))
      const after = normalize(readFileSync(join(root, path), 'utf8'))
      if (isDeepStrictEqual(before, after)) continue
    }
    inputs.push(path)
  }
  return inputs.sort()
}
