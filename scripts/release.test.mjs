import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { readPackage } from './plugin-tools.mjs'
import { mergeIndex, packageRelease, publishedDelta, releasePlan, workspace } from './release.mjs'

const base = 'https://example.test/repo/releases/download'
function asset(id, version) {
  return { version, protocol: 1, url: `${base}/v${version}/${id}-${version}.tar.gz`, sha256: 'a'.repeat(64), size: 42 }
}
const plugins = ['lx', 'meting', 'musicsdk'].map(id => ({
  id, directory: id, protocol: 1, kind: id === 'musicsdk' ? 'platform' : 'source', version: '0.1.10'
}))
const source = { hostVersion: '1.0.0', plugins }
const market = {
  index: 1,
  plugins: plugins.map(({ id, kind }) => ({
    id, kind, name: id, description: id, homepage: 'https://example.test/',
    versions: [asset(id, '0.1.9'), asset(id, '0.1.2')]
  }))
}
const changed = () => ['crates/lxsc-outbound/src/pool.rs']

test('插件按各自的历史标签比较，单插件标签不编译宿主，版本必须前进', () => {
  const current = structuredClone(market)
  current.plugins[2].versions[0].url = `${base}/plugin-musicsdk-v0.1.9/musicsdk-0.1.9.tar.gz`
  const tag = 'plugin-musicsdk-v0.1.10'
  const plan = releasePlan(source, current, tag, 'auto', (id, previous) => {
    assert.equal(id, 'musicsdk')
    assert.equal(previous, 'plugin-musicsdk-v0.1.9')
    return changed()
  })
  assert.equal(plan.host, false)
  assert.equal(plan.prerelease, false)
  assert.deepEqual(plan.ids, ['musicsdk'])
  assert.throws(() => releasePlan(source, market, tag, 'lx', changed))
  assert.throws(() => releasePlan(source, market, 'plugin-lx-v0.1.9', 'auto', changed))
  assert.throws(() => releasePlan(source, market, tag, 'auto', () => []))
  current.plugins[2].versions.push(asset('musicsdk', '0.1.10'))
  assert.throws(() => releasePlan(source, current, tag, 'auto', changed))
})

test('自动选择要求生产输入和独立版本都变化，支持宿主、批量和全量发布', () => {
  const mixed = structuredClone(source)
  mixed.plugins[0].version = '0.1.9'
  const changes = id => id === 'meting' ? [] : changed()
  const plan = releasePlan(mixed, market, 'v1.0.0', 'auto', changes)
  assert.equal(plan.host, true)
  assert.deepEqual(plan.ids, ['musicsdk'])
  assert.deepEqual(releasePlan(source, market, 'v1.0.0', 'none', assert.fail).ids, [])
  assert.deepEqual(releasePlan(source, market, 'v1.0.0', 'all', changed).ids, ['lx', 'meting', 'musicsdk'])
  const batch = releasePlan(source, market, 'plugins-dec', 'lx, musicsdk', changed)
  assert.equal(batch.host, false)
  assert.deepEqual(batch.ids, ['lx', 'musicsdk'])
  for (const selection of ['unknown', 'lx,lx', 'lx,', 'none']) {
    assert.throws(() => releasePlan(source, market, 'plugins-dec', selection, changed))
  }
  assert.throws(() => releasePlan(source, market, 'v0.1.10', 'all', changed))
  assert.throws(() => releasePlan(mixed, market, 'v1.0.0', 'all', changed))
})

test('预发布插件仅在自己的预发布通道选中', () => {
  const preview = structuredClone(source)
  preview.plugins[0].version = '0.1.10-rc.1'
  const plan = releasePlan(preview, market, 'plugin-lx-v0.1.10-rc.1', 'auto', changed)
  assert.equal(plan.prerelease, true)
  assert.deepEqual(plan.ids, ['lx'])
  assert.deepEqual(releasePlan(preview, market, 'v1.0.0', 'auto', changed).ids, ['meting', 'musicsdk'])
  assert.throws(() => releasePlan(preview, market, 'plugins-dec', 'lx', changed))
})

test('合并只应用选中标签的资产，保留其它插件、历史和元数据，拒绝换包和版本倒退', () => {
  const prefix = `${base}/plugin-musicsdk-v0.1.10`
  const release = structuredClone(market)
  const item = asset('musicsdk', '0.1.10')
  item.url = `${prefix}/musicsdk-0.1.10.tar.gz`
  release.plugins[2].versions.push(item)
  const delta = publishedDelta(release, ['musicsdk'], prefix)
  delete delta.plugins[0].homepage
  const updated = mergeIndex(market, delta)
  assert.deepEqual(updated, release)
  assert.deepEqual(mergeIndex(updated, delta), updated)
  assert.equal(market.plugins[2].versions.length, 2)
  assert.throws(() => publishedDelta(release, ['lx'], prefix))
  for (const patch of [{ version: '0.1.7' }, { size: 12 }, { sha256: 'b'.repeat(64) }, { url: 'https://example.test/other' }]) {
    const bad = structuredClone(delta)
    Object.assign(bad.plugins[0].versions[0], patch)
    assert.throws(() => mergeIndex(updated, bad))
  }
})

test('按真实工作区清单生成所选双架构包，宿主独发时沿用原始索引', t => {
  const temp = mkdtempSync(join(tmpdir(), 'lxsc-release-'))
  t.after(() => rmSync(temp, { recursive: true, force: true }))
  for (const arch of ['amd64', 'arm64']) {
    mkdirSync(join(temp, arch))
    writeFileSync(join(temp, arch, 'lxsc-plugin-musicsdk'), arch)
  }
  const { version } = workspace().plugins.find(plugin => plugin.id === 'musicsdk')
  const file = `musicsdk-${version}.tar.gz`
  const output = join(temp, 'release')
  mkdirSync(output)
  const prefix = `${base}/plugin-musicsdk-v${version}`
  const initial = structuredClone(market)
  initial.plugins.find(plugin => plugin.id === 'musicsdk').versions = []
  packageRelease(['musicsdk'], prefix, false, initial, output, temp)
  assert.deepEqual(readdirSync(output).sort(), ['index.json', file])
  const { manifest, sha256, size } = readPackage(join(output, file))
  assert.equal(manifest.version, version)
  assert.deepEqual(Object.keys(manifest.entry), ['linux-amd64', 'linux-arm64'])
  const index = () => JSON.parse(readFileSync(join(output, 'index.json'), 'utf8'))
  assert.deepEqual(index().plugins.map(plugin => plugin.id), ['musicsdk'])
  assert.deepEqual(index().plugins[0].versions, [{ version, protocol: 1, url: `${prefix}/${file}`, sha256, size }])
  const full = mergeIndex(initial, index())
  packageRelease(['musicsdk'], prefix, true, initial, output, temp)
  assert.deepEqual(index(), full)
  packageRelease([], `${base}/v1.0.0`, true, market, output, temp)
  assert.deepEqual(index(), market)
})
