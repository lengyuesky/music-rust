// 所有测试经 scripts/dx 执行；合成包不依赖真实账号、网络服务或另一架构可执行能力。
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, mkdirSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as createSocketServer } from 'node:net'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as delay } from 'node:timers/promises'
import test from 'node:test'
import { gzipSync, gunzipSync } from 'node:zlib'
import { checkIndex, generateIndex, main, stalePlugins } from './generate-plugin-index.mjs'
import { readPackage, sha256, targets, validateIndex, validateManifest, validateUrl, validVersion } from './plugin-tools.mjs'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const official = validateIndex(JSON.parse(readFileSync(join(root, 'plugins/index.json'), 'utf8')))
// 稳定索引日后会出现已发布版本；空版本回归使用相同五份元数据构造夹具，不限制市场永远为空。
const unpublished = { index: 1, plugins: official.plugins.map(plugin => ({ ...plugin, versions: [] })) }
const base = 'https://example.test/owner/repo/main'
const cargo = version => `[workspace]\nmembers = ["sources/lx"]\n\n[workspace.package]\nversion = "${version}"\n`
function fixture(t) {
  const directory = mkdtempSync(join(tmpdir(), 'lxsc-pkg-test-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  const plugin = join(directory, 'sources', 'lx')
  mkdirSync(join(plugin, 'licenses'), { recursive: true })
  mkdirSync(join(plugin, 'dist'), { recursive: true })
  const manifest = JSON.parse(readFileSync(join(root, 'plugins/sources/lx/plugin.json'), 'utf8'))
  writeFileSync(join(plugin, 'plugin.json'), JSON.stringify(manifest))
  // 与真实插件相同：版本继承工作区，另带一个不应被当作包名的 [[bin]]。
  writeFileSync(join(directory, 'Cargo.toml'), cargo(manifest.version))
  writeFileSync(join(plugin, 'Cargo.toml'), '[package]\nname = "lxsc-plugin-lx"\nversion.workspace = true\npublish = false\n\n[[bin]]\nname = "lx-test-helper"\npath = "tests/helper.rs"\n')
  writeFileSync(join(plugin, 'NOTICE'), '合成第三方说明\n')
  writeFileSync(join(plugin, 'licenses', 'test-LICENSE'), '合成许可正文\n')
  mkdirSync(join(plugin, 'js-bridge', 'vendor'), { recursive: true })
  writeFileSync(join(plugin, 'js-bridge', 'vendor', 'PATCHES.md'), '合成 vendor 修改说明\n')
  const amd64 = join(directory, 'amd64 binary')
  const arm64 = join(directory, 'arm64=binary')
  writeFileSync(amd64, '#!/bin/sh\nprintf amd64\n')
  writeFileSync(arm64, '#!/bin/sh\nprintf arm64\n')
  return { directory, plugin, manifest, amd64, arm64, output: join(plugin, 'dist', `lx-${manifest.version}.tar.gz`) }
}
function invoke(args) {
  return spawnSync(join(root, 'scripts/package-plugin'), args, { encoding: 'utf8' })
}
function dual(f) {
  const result = invoke([f.plugin, f.output, '--bin', `linux-amd64=${f.amd64}`, '--bin', `linux-arm64=${f.arm64}`])
  assert.equal(result.status, 0, result.stderr)
  return readPackage(f.output)
}

test('初始五插件空版本索引通过校验，空版本不能伪造地址或摘要', () => {
  assert.equal(validateIndex(unpublished).plugins.length, 5)
  assert.deepEqual(official.plugins.map(plugin => plugin.id).sort(), ['chksz', 'fnmusic', 'lx', 'musicsdk', 'subsonic'])
  for (const plugin of unpublished.plugins) assert.deepEqual(plugin.versions, [])
})
test('SemVer 与下载 URL 边界校验', () => {
  for (const value of ['0.1.0', '1.2.3-rc.1+build.2']) assert.ok(validVersion(value))
  for (const value of ['v0.1.0', '01.2.3', '1.2.3-01', '1.2', '18446744073709551616.0.0']) assert.ok(!validVersion(value))
  for (const value of ['file:///tmp/pkg', 'https://user@example.test/pkg', 'https://example.test/pkg#', 'https://example.test/pkg#part']) assert.throws(() => validateUrl(value))
  assert.equal(validateUrl('https://example.test/pkg').protocol, 'https:')
})
test('清单协议、保留 id、入口和字段规则', () => {
  const base = JSON.parse(readFileSync(join(root, 'plugins/services/fnmusic/plugin.json'), 'utf8'))
  assert.equal(validateManifest(base).kind, 'service')
  for (const patch of [{ id: 'host' }, { protocol: 2 }, { entry: { 'linux-amd64': '../outside' } }, { source: {} }, { settings: null }, { service: { ...base.service, rootPaths: null } }, { service: { ...base.service, rootPaths: ['/music/../outside'] } }]) assert.throws(() => validateManifest({ ...base, ...patch }))
  const source = JSON.parse(readFileSync(join(root, 'plugins/sources/lx/plugin.json'), 'utf8'))
  assert.throws(() => validateManifest({ ...source, source: { ...source.source, instance: { ...source.source.instance, fields: null } } }))
  const musicsdk = JSON.parse(readFileSync(join(root, 'plugins/platforms/musicsdk/plugin.json'), 'utf8'))
  assert.equal(validateManifest(musicsdk).kind, 'platform')
})
for (const target of targets) test(`原有四参数单架构调用兼容：${target}`, t => {
  const f = fixture(t)
  const result = invoke([f.plugin, f.amd64, f.output, target])
  assert.equal(result.status, 0, result.stderr)
  assert.equal(result.stdout.trim(), f.output)
  const packaged = readPackage(f.output)
  assert.deepEqual(Object.keys(packaged.manifest.entry), [target])
  assert.ok(packaged.entries.has(packaged.manifest.entry[target]))
})
test('原有三参数调用按 Linux 本机架构打包', t => {
  const f = fixture(t)
  const result = invoke([f.plugin, f.arm64, f.output])
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(Object.keys(readPackage(f.output).manifest.entry), [process.arch === 'arm64' ? 'linux-arm64' : 'linux-amd64'])
})
test('双架构包保留两个入口、0755 执行权限、许可与确定性摘要', t => {
  const f = fixture(t)
  const packaged = dual(f)
  assert.deepEqual(Object.keys(packaged.manifest.entry), targets)
  for (const target of targets) assert.equal(packaged.entries.get(packaged.manifest.entry[target]).mode, 0o755)
  assert.equal(packaged.entries.get('NOTICE').bytes.toString(), '合成第三方说明\n')
  assert.ok(packaged.entries.has('licenses/test-LICENSE'))
  assert.equal(packaged.entries.get('js-bridge/vendor/PATCHES.md').bytes.toString(), '合成 vendor 修改说明\n')
  assert.ok(packaged.entries.has('LICENSE'))
  const first = readFileSync(f.output)
  assert.equal(gunzipSync(first).subarray(257, 263).toString(), 'ustar\0')
  dual(f)
  assert.deepEqual(readFileSync(f.output), first)
  assert.equal(spawnSync('tar', ['-tzf', f.output]).status, 0)
})
test('双架构参数拒绝重复、不支持架构、缺文件和错误后缀', t => {
  const f = fixture(t)
  for (const args of [
    [f.plugin, f.output, '--bin', `linux-arm64=${f.arm64}`, '--bin', `linux-arm64=${f.arm64}`],
    [f.plugin, f.output, '--bin', `darwin-arm64=${f.arm64}`],
    [f.plugin, f.output, '--bin', 'linux-amd64=/missing'],
    [f.plugin, `${f.output}.zip`, '--bin', `linux-arm64=${f.arm64}`],
    [f.plugin, f.output, '--bin'],
  ]) assert.equal(invoke(args).status, 2)
})
test('资源链接不能进入官方包', t => {
  const f = fixture(t)
  symlinkSync(f.amd64, join(f.plugin, 'licenses', 'unsafe-link'))
  assert.equal(invoke([f.plugin, f.amd64, f.output, 'linux-amd64']).status, 2)
})
test('索引按 dist 里的真实双架构包计算仓库地址、哈希与 size，并能 --check', t => {
  const f = fixture(t)
  dual(f)
  const index = generateIndex([f.plugin], base)
  const version = index.plugins[0].versions[0]
  assert.equal(version.url, `${base}/plugins/sources/lx/dist/lx-0.1.0.tar.gz`)
  assert.equal(version.sha256, sha256(readFileSync(f.output)))
  assert.equal(version.size, readFileSync(f.output).length)
  assert.deepEqual(checkIndex(index, [f.plugin]), [])
  const path = join(f.directory, 'index.json')
  main(['--base-url', base, '--output', path, f.plugin])
  main(['--check', path, f.plugin])
  assert.deepEqual(JSON.parse(readFileSync(path, 'utf8')), index)
  for (const patch of [{ sha256: 'abc' }, { size: -1 }, { url: 'file:///tmp/plugin' }]) {
    const bad = structuredClone(index)
    Object.assign(bad.plugins[0].versions[0], patch)
    assert.throws(() => validateIndex(bad))
  }
  for (const patch of [{ sha256: '0'.repeat(64) }, { size: version.size + 1 }, { version: '0.1.1' }, { url: `${base}/plugins/sources/lx/dist/other.tar.gz` }, { url: `${version.url}?v=1` }]) {
    const bad = structuredClone(index)
    Object.assign(bad.plugins[0].versions[0], patch)
    assert.throws(() => checkIndex(bad, [f.plugin]))
  }
  // dist 已有包但索引仍为空、描述被手改或多列插件，都不能通过。
  assert.throws(() => checkIndex({ index: 1, plugins: [{ ...index.plugins[0], versions: [] }] }, [f.plugin]))
  assert.throws(() => checkIndex({ index: 1, plugins: [{ ...index.plugins[0], description: '手改' }] }, [f.plugin]))
  assert.throws(() => checkIndex({ index: 1, plugins: [...index.plugins, { ...index.plugins[0], id: 'other' }] }, [f.plugin]))
  const repeated = structuredClone(index)
  repeated.plugins[0].versions.push(repeated.plugins[0].versions[0])
  assert.throws(() => validateIndex(repeated))
})
test('未打包插件生成空版本并列为待打包；dist 只能保留一个最新包', t => {
  const f = fixture(t)
  const empty = generateIndex([f.plugin], base)
  assert.deepEqual(empty.plugins[0].versions, [])
  assert.equal(empty.plugins[0].description, f.manifest.description)
  assert.deepEqual(checkIndex(empty, [f.plugin]), ['lx：源码清单 0.1.0，尚未打包'])
  assert.deepEqual(stalePlugins([f.plugin], { workspace: f.directory }), [f.plugin])
  dual(f)
  assert.deepEqual(stalePlugins([f.plugin], { workspace: f.directory }), [])
  assert.deepEqual(stalePlugins([f.plugin], { force: true, workspace: f.directory }), [f.plugin])
  writeFileSync(join(f.plugin, 'dist', '.DS_Store'), '')
  assert.equal(generateIndex([f.plugin], base).plugins[0].versions.length, 1)
  for (const name of ['lx-0.0.9.tar.gz', 'notes.txt']) {
    const extra = join(f.plugin, 'dist', name)
    writeFileSync(extra, readFileSync(f.output))
    assert.throws(() => generateIndex([f.plugin], base))
    assert.throws(() => stalePlugins([f.plugin], { workspace: f.directory }))
    rmSync(extra)
  }
  renameSync(f.output, join(f.plugin, 'dist', 'lx-latest.tar.gz'))
  assert.throws(() => generateIndex([f.plugin], base))
})
test('源码提升版本后旧包只算待打包，Cargo 版本或包名不一致时拒绝打包', t => {
  const f = fixture(t)
  dual(f)
  const index = generateIndex([f.plugin], base)
  writeFileSync(join(f.plugin, 'plugin.json'), JSON.stringify({ ...f.manifest, version: '0.2.0' }))
  assert.throws(() => generateIndex([f.plugin], base))
  assert.deepEqual(checkIndex(index, [f.plugin]), ['lx：源码清单 0.2.0，已打包 0.1.0'])
  assert.throws(() => stalePlugins([f.plugin], { workspace: f.directory }), /Cargo 包版本 0\.1\.0/)
  writeFileSync(join(f.directory, 'Cargo.toml'), cargo('0.2.0'))
  assert.deepEqual(stalePlugins([f.plugin], { workspace: f.directory }), [f.plugin])
  writeFileSync(join(f.plugin, 'Cargo.toml'), '[package]\nname = "lx"\nversion = "0.2.0"\n')
  assert.throws(() => stalePlugins([f.plugin], { workspace: f.directory }), /lxsc-plugin-lx/)
})
test('索引拒绝单架构包、重复插件与源码/包说明不一致', t => {
  const f = fixture(t)
  assert.equal(invoke([f.plugin, f.amd64, f.output, 'linux-amd64']).status, 0)
  assert.throws(() => generateIndex([f.plugin], base))
  dual(f)
  assert.throws(() => generateIndex([f.plugin, f.plugin], base))
  writeFileSync(join(f.plugin, 'plugin.json'), JSON.stringify({ ...f.manifest, description: '与包不一致' }))
  assert.throws(() => generateIndex([f.plugin], base))
})
test('归档读取拒绝损坏校验和、截断和终止块后的隐藏内容', t => {
  const f = fixture(t)
  dual(f)
  const bytes = gunzipSync(readFileSync(f.output))
  const changed = Buffer.from(bytes); changed[0] ^= 1
  for (const bad of [changed, bytes.subarray(0, bytes.length - 1), Buffer.concat([bytes, Buffer.from('hidden')])]) {
    writeFileSync(join(f.directory, 'bad.tar.gz'), gzipSync(bad))
    assert.throws(() => readPackage(join(f.directory, 'bad.tar.gz')))
  }
})

test('真实宿主 store/index 接受初始空版本和生成索引，包预检接受双架构 ustar', { skip: !process.env.LXSC_HOST_BINARY }, async t => {
  const f = fixture(t)
  dual(f)
  let served = unpublished
  const server = createServer((_request, response) => { response.setHeader('Content-Type', 'application/json'); response.end(JSON.stringify(served)) })
  server.listen(0, '127.0.0.1'); await once(server, 'listening')
  t.after(() => server.close())
  const indexBase = `http://127.0.0.1:${server.address().port}`
  const indexUrl = `${indexBase}/index.json`
  const portPicker = createSocketServer()
  portPicker.listen(0, '127.0.0.1'); await once(portPicker, 'listening')
  const port = portPicker.address().port
  await new Promise(resolve => portPicker.close(resolve))
  const origin = `http://127.0.0.1:${port}`
  const host = spawn(process.env.LXSC_HOST_BINARY, [], { env: { ...process.env, LXSC_DATA_DIR: join(f.directory, 'data'), LXSC_LISTEN: `127.0.0.1:${port}`, LXSC_ADMIN_PASSWORD: 'protocol-check-password', LXSC_ADMIN_USER: 'admin', LXSC_PLUGIN_INDEX: indexUrl, LXSC_PROXY: '', LXSC_TRUST_PROXY: 'false', LXSC_TRUSTED_PROXIES: '' }, stdio: ['ignore', 'ignore', 'pipe'] })
  let diagnostics = ''
  host.stderr.on('data', bytes => { diagnostics = (diagnostics + bytes.toString()).slice(-4096) })
  t.after(async () => { if (host.exitCode === null && host.signalCode === null) { host.kill('SIGTERM'); await once(host, 'exit') } })
  let ready = false
  for (let attempt = 0; attempt < 100 && !ready; attempt++) {
    try { ready = (await fetch(`${origin}/healthz`)).ok } catch { await delay(50) }
  }
  assert.ok(ready, diagnostics)
  const login = await fetch(`${origin}/web/api/auth/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: 'protocol-check-password' }) })
  assert.equal(login.status, 200)
  const cookie = login.headers.get('set-cookie').split(';')[0]
  const headers = { 'Content-Type': 'application/json', Cookie: cookie }
  const settings = await fetch(`${origin}/web/api/settings`, { method: 'PUT', headers, body: '{"networkAllowPrivate":true}' })
  assert.equal(settings.status, 200)
  async function index() { return fetch(`${origin}/web/api/plugins/index`, { headers }) }
  let response = await index()
  assert.equal(response.status, 200)
  const empty = await response.json()
  assert.equal(empty.plugins.length, 5)
  for (const plugin of empty.plugins) { assert.deepEqual(plugin.versions, []); assert.equal(plugin.latestCompatibleVersion, null) }
  served = generateIndex([f.plugin], indexBase)
  response = await index(); assert.equal(response.status, 200)
  assert.equal((await response.json()).plugins[0].latestCompatibleVersion, '0.1.0')
  const preview = await fetch(`${origin}/web/api/plugins/install/upload/preview`, { method: 'POST', headers: { Cookie: cookie, 'Content-Type': 'application/gzip' }, body: readFileSync(f.output) })
  assert.equal(preview.status, 200, await preview.clone().text())
  const token = (await preview.json()).confirmToken
  assert.equal((await fetch(`${origin}/web/api/plugins/install/staging/${token}`, { method: 'DELETE', headers })).status, 204)
  for (const patch of [{ sha256: 'invalid' }, { url: 'https://example.test/package#part' }]) {
    served = generateIndex([f.plugin], indexBase)
    Object.assign(served.plugins[0].versions[0], patch)
    assert.equal((await index()).status, 400)
  }
  served = generateIndex([f.plugin], indexBase)
  served.plugins[0].versions.push(served.plugins[0].versions[0])
  assert.equal((await index()).status, 400)
})
