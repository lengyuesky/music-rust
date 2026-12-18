// 经 rebuild 在 Docker 中执行；精确版本依赖只从容器卷解析。
import fs from 'node:fs'
import crypto from 'node:crypto'
import path from 'node:path'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'

const root = path.dirname(fileURLToPath(import.meta.url))
const cache = '/cache/node/lxsc-musicsdk-bundle'
const require = createRequire(path.join(cache, 'package.json'))
const esbuild = require('esbuild')
const check = process.argv.includes('--check')
const aliases = {
  crypto: 'shims/crypto.js', 'node:crypto': 'shims/crypto.js',
  zlib: 'shims/zlib.js', 'node:zlib': 'shims/zlib.js',
  dns: 'shims/dns.js', 'node:dns': 'shims/dns.js',
  needle: 'shims/needle.js', 'iconv-lite': 'shims/iconv-lite.js',
  '@renderer/utils': 'shims/renderer-utils.js',
  '@renderer/utils/musicSdk/kg/vendors/infSign.min': 'vendor/musicSdk/kg/vendors/infSign.min.js',
  '@common/utils/lyricUtils/kg': 'vendor/common/lyricUtils/kg.js',
}
const result = await esbuild.build({
  absWorkingDir: root,
  entryPoints: ['sdk-entry.js'],
  outfile: path.resolve(root, '../assets/sdk.bundle.js'),
  bundle: true, write: false, format: 'iife', target: ['es2020'], platform: 'neutral',
  nodePaths: [path.join(cache, 'node_modules')], mainFields: ['module', 'main'],
  legalComments: 'inline', minify: false, logLevel: 'info', metafile: true,
  define: { 'process.env.NODE_ENV': '"production"' },
  banner: { js: '// 洛雪 musicSdk 桥接产物；用 js-bridge/rebuild 重建，完整许可和修改说明见插件 NOTICE 与 licenses/。' },
  plugins: [{
    name: 'musicsdk-alias',
    setup(build) {
      build.onResolve({ filter: /.*/ }, args => {
        if (aliases[args.path]) return { path: path.resolve(root, aliases[args.path]) }
        if (args.path.startsWith('@renderer/') || args.path.startsWith('@common/')) throw new Error(`未映射别名 ${args.path}`)
        return null
      })
    },
  }],
})
const assets = [[path.resolve(root, '../assets/sdk.bundle.js'), result.outputFiles[0].contents]]
const dependencies = ['buffer', 'base64-js', 'ieee754', 'esbuild'].map(name => {
  const folder = path.join(cache, 'node_modules', name)
  const pkg = JSON.parse(fs.readFileSync(path.join(folder, 'package.json'), 'utf8'))
  const license = ['LICENSE', 'LICENSE.md', 'LICENSE.txt'].map(file => path.join(folder, file)).find(file => fs.existsSync(file))
  if (!license) throw new Error(`依赖 ${name} 缺少许可证`)
  assets.push([path.resolve(root, '../licenses', `${name}-LICENSE`), fs.readFileSync(license)])
  return { name, version: pkg.version }
})
const inputs = Object.keys(result.metafile.inputs).map(input => {
  if (input.includes('node_modules/')) return input.slice(input.lastIndexOf('node_modules/'))
  return input
}).sort()
assets.push([path.join(root, 'bundle-inputs.json'), Buffer.from(JSON.stringify({ esbuildVersion: esbuild.version, dependencies, inputs }, null, 2) + '\n')])
// 原 Go 审计只作为来源证据归档；此清单记录本插件当前文件（含修改标记）的真实摘要。
const archive = JSON.parse(fs.readFileSync(path.resolve(root, '../licenses/go-vendor-provenance.json'), 'utf8'))
const sha256 = bytes => crypto.createHash('sha256').update(bytes).digest('hex')
const evidence = new Map(archive.files.map(file => [file.path.replace(/^js-bridge\//, ''), file]))
const provenance = {
  originalImportRevision: archive.originalImportRevision,
  sourceArchive: 'go-vendor-provenance.json',
  referenceRepository: archive.repository,
  referenceRevision: archive.referenceRevision,
  note: 'Go 审计摘要按其原规则排除补记标记；currentSha256 则覆盖本插件完整文件，两者不冒充同一次审计。',
  bundleSha256: sha256(result.outputFiles[0].contents),
  files: inputs.filter(input => !input.startsWith('node_modules/')).map(input => {
    const original = evidence.get(input)
    return {
      path: `js-bridge/${input}`,
      currentSha256: sha256(fs.readFileSync(path.join(root, input))),
      ...(original ? { goArchiveSha256: original.localSha256, referencePath: original.referencePath, referenceSha256: original.referenceSha256 } : {}),
    }
  }),
}
assets.push([path.resolve(root, '../licenses/vendor-provenance.json'), Buffer.from(JSON.stringify(provenance, null, 2) + '\n')])
for (const [destination, bytes] of assets) {
  if (check) {
    if (!fs.existsSync(destination) || !fs.readFileSync(destination).equals(Buffer.from(bytes))) throw new Error(`提交产物不一致 ${path.relative(root, destination)}`)
  } else {
    fs.mkdirSync(path.dirname(destination), { recursive: true })
    fs.writeFileSync(destination, bytes)
  }
}
console.log(check ? 'bundle、输入清单、来源摘要与许可证均逐字节一致' : '已重建 musicSdk bundle、输入清单、来源摘要与完整第三方许可')
