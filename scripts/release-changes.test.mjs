import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, dirname, join } from 'node:path'
import test from 'node:test'
import { pluginChanges } from './release-changes.mjs'

const lx = 'plugins/sources/lx'
const meting = 'plugins/sources/meting'
const workspace = `[workspace]
members = ["plugins/*/*", "crates/*"]
resolver = "3"
[workspace.package]
version = "1.0.0"
[workspace.dependencies]
host = { path = "crates/host" }
sdk = { path = "crates/sdk" }
jsrt = { path = "crates/jsrt" }
url = "1"
hex = "1"
`
const tests = '#[cfg(test)]\nmod tests {\n    #[test]\n    fn check() {}\n}\n'

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'lxsc-release-changes-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' })
  function write(path, text) {
    mkdirSync(dirname(join(root, path)), { recursive: true })
    writeFileSync(join(root, path), text)
  }
  write('Cargo.toml', workspace)
  let lock = 'version = 4\n'
  function crate(dir, deps, dev = []) {
    const name = basename(dir)
    let manifest = `[package]\nname = "${name}"\nversion.workspace = true\n[dependencies]\n`
    for (const dep of deps) manifest += `${dep}.workspace = true\n`
    if (dev.length) manifest += '[dev-dependencies]\n'
    for (const dep of dev) manifest += `${dep}.workspace = true\n`
    write(`${dir}/Cargo.toml`, manifest)
    write(`${dir}/src/lib.rs`, tests)
    lock += `\n[[package]]\nname = "${name}"\nversion = "1.0.0"\ndependencies = [\n`
    for (const dep of [...deps, ...dev]) lock += ` "${dep}",\n`
    lock += ']\n'
    return manifest
  }
  const manifest = crate(lx, ['jsrt'], ['host'])
  crate(meting, ['sdk'])
  crate('crates/jsrt', ['sdk', 'url'])
  crate('crates/sdk', [])
  crate('crates/host', ['hex'])
  for (const name of ['url', 'idna', 'hex']) {
    lock += `\n[[package]]\nname = "${name}"\nversion = "1.0.1"\nsource = "registry+https://example.org"\n`
    if (name === 'url') lock += 'dependencies = [\n "idna",\n]\n'
  }
  write('Cargo.lock', lock)
  write(`${lx}/plugin.json`, '{"id":"lx","version":"1.0.0"}')
  git('init', '--quiet')
  git('add', '.')
  git('tag', 'plugin-lx-v1.0.0', git('write-tree').trim())
  return { write, manifest, lock, changes: dir => pluginChanges(join(root, dir), 'plugin-lx-v1.0.0') }
}

test('版本独立、测试依赖、宿主、README 和单测变化均跳过', t => {
  const { write, manifest, lock, changes } = fixture(t)
  write('Cargo.toml', workspace.replace('1.0.0', '2.0.0').replace('hex = "1"', 'hex = "1.0"'))
  write('Cargo.lock', lock.replaceAll('1.0.0', '2.0.0').replace('"hex"\nversion = "1.0.1"', '"hex"\nversion = "1.0.2"'))
  write(`${lx}/Cargo.toml`, manifest.replace('version.workspace = true', 'version = "2.0.0"')
    .replace('host.workspace = true', 'host = { path = "../../../crates/host" }'))
  write(`${lx}/plugin.json`, '{"version":"2.0.0","id":"lx"}')
  write(`${lx}/tests/integration.rs`, '')
  write(`${lx}/src/tests.rs`, '')
  write(`${lx}/README.md`, '')
  write('crates/jsrt/src/lib.rs', tests.replace('check', 'verify'))
  write('crates/host/src/lib.rs', 'fn host() {}')
  assert.deepEqual(changes(lx), [])
})

test('按生产依赖链筛选插件资源、共享源码和第三方间接依赖', t => {
  const { write, lock, changes } = fixture(t)
  write('Cargo.lock', lock.replace('"idna"\nversion = "1.0.1"', '"idna"\nversion = "1.0.2"'))
  write('crates/jsrt/src/globals.js', 'export {}')
  write('crates/sdk/src/lib.rs', 'fn sdk() {}')
  write(`${lx}/resources/README.md`, 'resource')
  assert.deepEqual(changes(meting), ['crates/sdk/src/lib.rs'])
  assert.deepEqual(changes(lx), ['Cargo.lock', 'crates/jsrt/src/globals.js', 'crates/sdk/src/lib.rs', `${lx}/resources/README.md`])
})

test('单个插件清单实改只影响自身，发布构建配置影响所有插件', t => {
  const { write, changes } = fixture(t)
  write(`${lx}/plugin.json`, '{"id":"lx","version":"1.0.1","name":"lx"}')
  assert.deepEqual(changes(lx), [`${lx}/plugin.json`])
  assert.deepEqual(changes(meting), [])
  write('Cargo.toml', workspace + '[profile.release]\nlto = "thin"\n')
  assert.deepEqual(changes(lx), ['Cargo.toml', `${lx}/plugin.json`])
  assert.deepEqual(changes(meting), ['Cargo.toml'])
})
