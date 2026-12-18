// 必须经插件目录的 rebuild 命令在 Docker 中执行；依赖只从 /cache/node 解析。
import fs from 'node:fs'
import path from 'node:path'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'

const root = path.dirname(fileURLToPath(import.meta.url))
const cache = '/cache/node/lxsc-lx-prelude'
const require = createRequire(path.join(cache, 'package.json'))
const esbuild = require('esbuild')
const check = process.argv.includes('--check')
const result = await esbuild.build({
  absWorkingDir: root,
  entryPoints: ['prelude/lx.js'],
  outfile: path.resolve(root, '../assets/prelude.js'),
  bundle: true,
  write: false,
  format: 'iife',
  target: ['es2017'],
  platform: 'neutral',
  nodePaths: [path.join(cache, 'node_modules')],
  mainFields: ['module', 'main'],
  legalComments: 'inline',
  minify: false,
  logLevel: 'info',
  define: { 'process.env.NODE_ENV': '"production"' },
  banner: { js: '// 洛雪桥接产物，使用 js-bridge/rebuild 重建；来源和许可证见插件目录的 NOTICE 与 licenses/。' },
})
const assets = [[path.resolve(root, '../assets/prelude.js'), result.outputFiles[0].contents]]
for (const name of ['buffer', 'base64-js', 'ieee754', 'esbuild']) {
  const folder = path.join(cache, 'node_modules', name)
  const license = ['LICENSE', 'LICENSE.md', 'LICENSE.txt'].map(file => path.join(folder, file)).find(file => fs.existsSync(file))
  if (!license) throw new Error(`依赖 ${name} 缺少许可证`)
  assets.push([path.resolve(root, '../licenses', `${name}-LICENSE`), fs.readFileSync(license)])
}
for (const [destination, bytes] of assets) {
  if (check) {
    if (!fs.existsSync(destination) || !fs.readFileSync(destination).equals(Buffer.from(bytes))) {
      throw new Error(`提交的产物不一致：${path.relative(root, destination)}`)
    }
  } else {
    fs.mkdirSync(path.dirname(destination), { recursive: true })
    fs.writeFileSync(destination, bytes)
  }
}
console.log(check ? '产物与许可证均与提交一致' : '已重建 prelude 与第三方许可证')
