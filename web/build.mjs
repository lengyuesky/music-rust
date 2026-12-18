// 本脚本只由 web/rebuild 在 Docker 中执行，工作副本与依赖均留在缓存卷。
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { spawnSync } from 'node:child_process'
import { join, relative } from 'node:path'
import { brotliCompressSync, gzipSync, constants } from 'node:zlib'

const source = '/workspace/web'
const cache = '/cache/node/lxsc-web'
const work = join(cache, 'workspace')
const output = '/workspace/crates/lxsc-host/assets/web'
const mode = process.argv[2] ?? ''
if (!['', '--check', '--typecheck', '--test', '--lock'].includes(mode) || process.argv.length > 3) {
  console.error('用法：LXSC_DX_SLOT=p2 web/rebuild [--check|--typecheck|--test|--lock]')
  process.exit(2)
}
if (process.env.LXSC_DX_SLOT && !['p1', 'p2'].includes(process.env.LXSC_DX_SLOT)) {
  console.error('前端构建仅使用 p1 或 p2 槽位')
  process.exit(2)
}
mkdirSync(cache, { recursive: true })
const lock = join(cache, '.rebuild-lock')
try { mkdirSync(lock) } catch { console.error('已有前端构建使用缓存卷，请等待其结束'); process.exit(1) }
function run(command, args, cwd = cache) {
  const result = spawnSync(command, args, { cwd, stdio: 'inherit', env: process.env })
  if (result.error) throw result.error
  if (result.status !== 0) throw new Error('容器内前端命令失败')
}
function files(directory, prefix = '') {
  return readdirSync(directory, { withFileTypes: true }).sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0)
    .flatMap(entry => entry.isDirectory() ? files(join(directory, entry.name), `${prefix}${entry.name}/`) : [`${prefix}${entry.name}`])
}
function serviceWorker(dist) {
  const assetNames = files(join(dist, 'assets'))
  const version = `lxsc-shell-${createHash('sha256').update(JSON.stringify(assetNames)).digest('hex').slice(0, 12)}`
  const policy = JSON.parse(readFileSync(join(source, 'src/utils/pwa-shell.json'), 'utf8'))
  const template = readFileSync(join(source, 'service-worker.js'), 'utf8')
  writeFileSync(join(dist, 'sw.js'), template.replace('__CACHE_VERSION__', JSON.stringify(version)).replace('__SHELL_POLICY__', JSON.stringify(policy)))
}
function precompress(dist) {
  for (const path of files(dist)) {
    if (!/\.(?:html|js|mjs|css|svg|json|txt|xml|webmanifest)$/i.test(path)) continue
    const raw = readFileSync(join(dist, path))
    if (raw.length < 1024) continue
    const variants = [
      ['br', brotliCompressSync(raw, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } })],
      ['gz', gzipSync(raw, { level: 9 })],
    ]
    for (const [extension, compressed] of variants) {
      if (compressed.length < raw.length * 0.95) writeFileSync(join(dist, `${path}.${extension}`), compressed)
    }
  }
}
function notices(dist) {
  const packages = JSON.parse(readFileSync(join(cache, 'package-lock.json'), 'utf8')).packages
  const sections = [readFileSync(join(source, 'NOTICE'), 'utf8'), '锁文件依赖许可与版权原文（平台专属的构建工具二进制不进入网页产物）']
  for (const path of Object.keys(packages).sort()) {
    if (!path || packages[path].os || packages[path].cpu) continue
    const directory = join(cache, path)
    if (!existsSync(join(directory, 'package.json'))) throw new Error(`许可清单缺少依赖：${path}`)
    const metadata = JSON.parse(readFileSync(join(directory, 'package.json'), 'utf8'))
    const license = typeof metadata.license === 'string' ? metadata.license : JSON.stringify(metadata.license ?? packages[path].license ?? '未声明')
    const texts = readdirSync(directory).sort().filter(name => /^(?:licen[sc]e|copying|copyright|notice)(?:$|[._-])/i.test(name))
    sections.push(`\n========== ${metadata.name} ${packages[path].version} · ${license} ==========\n`)
    for (const name of texts) {
      try { sections.push(`--- ${name} ---\n${readFileSync(join(directory, name), 'utf8').replace(/\r\n/g, '\n')}`) }
      catch (error) { if (error.code !== 'EISDIR') throw error }
    }
  }
  writeFileSync(join(dist, 'NOTICE.txt'), `${sections.join('\n')}\n`)
}
try {
  cpSync(join(source, 'package.json'), join(cache, 'package.json'))
  if (existsSync(join(source, 'package-lock.json')) && mode !== '--lock') {
    cpSync(join(source, 'package-lock.json'), join(cache, 'package-lock.json'))
  } else {
    run('npm', ['install', '--package-lock-only', '--prefix', cache, '--ignore-scripts', '--no-audit', '--no-fund'])
    cpSync(join(cache, 'package-lock.json'), join(source, 'package-lock.json'))
  }
  if (mode !== '--lock') {
    run('npm', ['ci', '--prefix', cache, '--ignore-scripts', '--no-audit', '--no-fund'])
    rmSync(work, { recursive: true, force: true })
    mkdirSync(work, { recursive: true })
    for (const path of ['src', 'tests', 'public', 'package.json', 'tsconfig.json', 'vite.config.ts', 'index.html', 'service-worker.js']) {
      cpSync(join(source, path), join(work, path), { recursive: true })
    }
    if (mode !== '--test') run(join(cache, 'node_modules/.bin/vue-tsc'), ['--noEmit'], work)
    if (mode !== '--typecheck') run(join(cache, 'node_modules/.bin/vitest'), ['run'], work)
    if (!['--typecheck', '--test'].includes(mode)) {
      run(join(cache, 'node_modules/.bin/vite'), ['build'], work)
      const dist = join(work, 'dist')
      notices(dist)
      serviceWorker(dist)
      precompress(dist)
      if (mode === '--check') {
        const generated = files(dist)
        const committed = existsSync(output) ? files(output) : []
        const differences = [...new Set([...generated, ...committed])].filter(path =>
          !existsSync(join(dist, path)) || !existsSync(join(output, path)) || !readFileSync(join(dist, path)).equals(readFileSync(join(output, path))))
        if (differences.length) throw new Error(`前端产物与源码不一致，请重新运行 web/rebuild：\n${differences.join('\n')}`)
        console.log(`产物校验通过：${generated.length} 个文件逐字节一致`)
      } else {
        rmSync(output, { recursive: true, force: true })
        cpSync(dist, output, { recursive: true })
        console.log(`已更新嵌入资源：${relative('/workspace', output)}`)
      }
    }
  }
  const forbidden = []
  const ignoredTopLevel = new Set(['.git', '.claude', '.ref', '.spike', 'tmp'])
  function inspect(directory, isRoot = false) {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (isRoot && ignoredTopLevel.has(entry.name)) continue
      if (entry.name === '.git') continue
      if (entry.name === 'node_modules') forbidden.push(join(directory, entry.name))
      else if (entry.isDirectory()) inspect(join(directory, entry.name))
    }
  }
  inspect('/workspace', true)
  if (forbidden.length) throw new Error(`源码树不能有 node_modules：${forbidden.join(', ')}`)
  console.log('源码树 node_modules 核验通过')
} catch (error) {
  console.error(error instanceof Error ? error.message : '前端构建失败')
  process.exitCode = 1
} finally {
  rmSync(lock, { recursive: true, force: true })
}
