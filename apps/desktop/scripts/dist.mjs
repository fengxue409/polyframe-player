#!/usr/bin/env node
// 打包流水线：electron-vite build → electron-builder，产物直接落 release/<version>/。
//
// 背景：electron-builder 的 directories.output 只能给静态目录（不支持 ${version} 插值），
// 先把产物写到临时目录，打包成功后再替换 release/<version>/。
//
// 用法：
//   pnpm dist                 # 完整打包（产物在 release/<version>/）
//   pnpm dist --portable      # 仅打包绿色版
//   node scripts/dist.mjs --dry-run   # 只校验版本号并打印将执行的命令
//
// 注意：打包前先改 apps/desktop/package.json 的 version（产物命名与目录都取自它）。
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const dryRun = process.argv.includes('--dry-run')
const portableOnly = process.argv.includes('--portable')

function fail(msg) {
  console.error(`[dist] ${msg}`)
  process.exit(1)
}

// 1. 版本号（与 electron-builder 产物命名同源）
const pkgPath = path.join(appRoot, 'package.json')
if (!existsSync(pkgPath)) fail(`找不到 ${pkgPath}`)
let pkg
try {
  pkg = JSON.parse(readFileSync(pkgPath, 'utf8'))
} catch (e) {
  fail(`package.json 解析失败：${e.message}`)
}
const { version } = pkg
const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/
if (!version || !SEMVER_RE.test(version)) fail(`版本号异常："${version}"（期望 主.次.修订，先改 package.json 再打包）`)

// 2. 版本目录：相对路径（cwd=appRoot），避免含空格的绝对路径在 shell 层被拆断
const releaseDir = path.join(appRoot, 'release')
const outDir = path.join(releaseDir, version)

const buildApp = ['exec', 'electron-vite', 'build']
const buildPackage = (output) => [
  'exec', 'electron-builder', '--win', ...(portableOnly ? ['portable'] : []), '--x64',
  `-c.directories.output=${output}`
]

console.log(`[dist] version=${version} → ${outDir}`)
if (dryRun) {
  for (const args of [buildApp, buildPackage('release/.dist-XXXXXX/build')]) {
    console.log(`[dry-run] pnpm ${args.join(' ')}`)
  }
  process.exit(0)
}

for (const { from } of pkg.build.extraResources) {
  if (!existsSync(path.resolve(appRoot, from))) fail(`缺少打包资源：${from}。请先完成 README 中的内核构建步骤。`)
}

// 3. 顺序执行；任一步非 0 退出码即终止。
// NO_UPDATE_NOTIFIER：electron-builder 启动时会查 npm registry 看有没有新版，
// 本机直连 registry 经常卡住 6 分钟+（还可能连累主流程），直接关掉。
const run = (args) => {
  const r = spawnSync('pnpm', args, {
    cwd: appRoot,
    stdio: 'inherit',
    shell: process.platform === 'win32', // Windows 下解析 pnpm.cmd
    env: { ...process.env, NO_UPDATE_NOTIFIER: '1' }
  })
  if (r.error) throw new Error(`pnpm 启动失败：${r.error.message}`)
  if (r.status !== 0) throw new Error(`pnpm ${args.join(' ')} 失败（${r.signal ?? `exit ${r.status}`}）`)
}

let stagingDir
let keepStaging = false
try {
  run(buildApp)
  mkdirSync(releaseDir, { recursive: true })
  stagingDir = mkdtempSync(path.join(releaseDir, '.dist-'))
  const stagedBuild = path.join(stagingDir, 'build')
  run(buildPackage(path.relative(appRoot, stagedBuild).split(path.sep).join('/')))

  for (const name of readdirSync(stagedBuild).filter((name) => /\.exe$/i.test(name))) {
    const file = path.join(stagedBuild, name)
    const hash = createHash('sha256')
    for await (const chunk of createReadStream(file)) hash.update(chunk)
    writeFileSync(`${file}.sha256`, `${hash.digest('hex')}  ${name}\n`, 'ascii')
  }

  const previousBuild = path.join(stagingDir, 'previous')
  if (existsSync(outDir)) renameSync(outDir, previousBuild)
  try {
    renameSync(stagedBuild, outDir)
  } catch (error) {
    if (existsSync(previousBuild)) {
      try {
        renameSync(previousBuild, outDir)
      } catch (restoreError) {
        keepStaging = true
        throw new Error(`${error.message}。旧产物保存在 ${previousBuild}（还原失败：${restoreError.message}）`)
      }
    }
    throw error
  }
  console.log(`[dist] 完成，产物目录：${outDir}`)
} catch (error) {
  console.error(`[dist] ${error.message}`)
  process.exitCode = 1
} finally {
  if (stagingDir && !keepStaging) rmSync(stagingDir, { recursive: true, force: true, maxRetries: 3 })
}
