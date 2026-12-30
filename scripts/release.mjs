#!/usr/bin/env node
/**
 * 发布流程固化脚本（P70 §3.2）
 *
 * 一条命令完成：三处版本号同步 → 验证门禁 → 三形态打包 → SHA256 清单。
 * 不上传、不自动打 tag，最后打印后续 git / gh 命令由人工确认执行。
 *
 * 用法：
 *   node scripts/release.mjs 0.2.13                 # 完整发布流程
 *   node scripts/release.mjs 0.2.13 --dry-run       # 只打印将执行的动作
 *   node scripts/release.mjs 0.2.13 --skip-checks   # 跳过单测/冒烟（仅版本+打包）
 *   node scripts/release.mjs 0.2.13 --skip-android  # 只打 Windows 两形态
 *   node scripts/release.mjs 0.2.13 --skip-dist     # 只同步版本+跑门禁
 *
 * 门禁清单（v0.2.12 沿用）：
 *   cargo test（全 workspace）→ pnpm typecheck → pnpm build → pnpm smoke:core → pnpm smoke
 */
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, createReadStream, existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const args = process.argv.slice(2)
const version = args.find((a) => !a.startsWith('-')) ?? ''
const dryRun = args.includes('--dry-run')
const skipChecks = args.includes('--skip-checks')
const skipDist = args.includes('--skip-dist')
const skipAndroid = args.includes('--skip-android')

if (!version || args.includes('--help') || args.includes('-h')) {
  console.log('用法: node scripts/release.mjs <x.y.z> [--dry-run] [--skip-checks] [--skip-dist] [--skip-android]')
  process.exit(args.includes('--help') || args.includes('-h') ? 0 : 1)
}
if (!/^\d+\.\d+\.\d+$/.test(version)) {
  console.error(`[release] 版本号格式错误：${version}（应为 x.y.z）`)
  process.exit(1)
}

const files = {
  rootPkg: path.join(root, 'package.json'),
  desktopPkg: path.join(root, 'apps/desktop/package.json'),
  tauriCargo: path.join(root, 'apps/desktop/src-tauri/Cargo.toml'),
  tauriLock: path.join(root, 'apps/desktop/src-tauri/Cargo.lock')
}
const releaseDir = path.join(root, 'apps/desktop/release', version)

const cargoBin = path.join(os.homedir(), '.cargo', 'bin')
const env = { ...process.env }
if (existsSync(cargoBin) && !(env.PATH ?? '').split(path.delimiter).includes(cargoBin)) {
  env.PATH = cargoBin + path.delimiter + (env.PATH ?? '')
}

function log(message) {
  console.log(`[release] ${message}`)
}

function run(command, commandArgs, cwd = root) {
  log(`$ ${command} ${commandArgs.join(' ')}  (${path.relative(root, cwd) || '.'})`)
  if (dryRun) return
  const result = spawnSync(command, commandArgs, {
    cwd,
    env,
    stdio: 'inherit',
    shell: process.platform === 'win32'
  })
  if (result.error) throw result.error
  if (result.status !== 0) throw new Error(`${command} ${commandArgs.join(' ')} 失败（${result.status ?? result.signal}）`)
}

// ---------- 1. 版本号同步 ----------

function bumpJsonVersion(file, next) {
  const raw = readFileSync(file, 'utf8')
  const data = JSON.parse(raw)
  const prev = data.version
  data.version = next
  if (!dryRun) writeFileSync(file, JSON.stringify(data, null, 2) + '\n', 'utf8')
  log(`版本 ${prev} → ${next}：${path.relative(root, file)}`)
}

function bumpTauriCargo() {
  const raw = readFileSync(files.tauriCargo, 'utf8')
  const eol = raw.includes('\r\n') ? '\r\n' : '\n'
  const lines = raw.split(/\r?\n/)
  let inPkg = false
  let done = false
  for (let i = 0; i < lines.length; i++) {
    const t = lines[i].trim()
    if (t === '[package]') {
      inPkg = true
      continue
    }
    if (inPkg && t.startsWith('[')) break
    if (inPkg && /^version\s*=/.test(t)) {
      lines[i] = `version = "${version}"`
      done = true
      break
    }
  }
  if (!done) throw new Error(`未在 ${files.tauriCargo} 找到 [package] version`)
  if (!dryRun) writeFileSync(files.tauriCargo, lines.join(eol), 'utf8')
  log(`版本 → ${version}：${path.relative(root, files.tauriCargo)}`)
}

function bumpTauriLock() {
  if (!existsSync(files.tauriLock)) return
  const raw = readFileSync(files.tauriLock, 'utf8')
  const pattern = /(name = "polyframe-player"\r?\nversion = )"[^"]+"/
  if (!pattern.test(raw)) {
    log(`Cargo.lock 中未找到 polyframe-player 版本行，跳过`)
    return
  }
  const next = raw.replace(pattern, (_m, prefix) => `${prefix}"${version}"`)
  if (!dryRun) writeFileSync(files.tauriLock, next, 'utf8')
  log(`版本 → ${version}：${path.relative(root, files.tauriLock)}`)
}

bumpJsonVersion(files.rootPkg, version)
bumpJsonVersion(files.desktopPkg, version)
bumpTauriCargo()
bumpTauriLock()

// ---------- 2. 验证门禁 ----------

if (!skipChecks) {
  run('cargo', ['test', '--manifest-path', 'apps/core/Cargo.toml'])
  run('pnpm', ['typecheck'])
  run('pnpm', ['build'])
  run('pnpm', ['smoke:core'])
  run('pnpm', ['smoke'])
} else {
  log('已跳过验证门禁（--skip-checks）')
}

// ---------- 3. 打包产物 ----------

async function checksum(file) {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  const text = hash.digest('hex') + '  ' + path.basename(file) + '\n'
  if (!dryRun) writeFileSync(file + '.sha256', text, 'ascii')
  return text
}

function findApk(dir) {
  if (!existsSync(dir)) return ''
  const found = []
  const walk = (current) => {
    for (const name of readdirSync(current)) {
      const full = path.join(current, name)
      if (statSync(full).isDirectory()) walk(full)
      else if (name.endsWith('-release.apk') || name.endsWith('release.apk')) found.push(full)
    }
  }
  walk(dir)
  return found.sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0] ?? ''
}

if (!skipDist) {
  run('pnpm', ['core:build'])
  run('pnpm', ['dist', '--release'])
  if (!skipAndroid) {
    // Android arm64 release APK：复用 NDK 环境引导脚本，产物统一命名进 release/<version>/
    run('node', [
      'scripts/android.mjs',
      'pnpm',
      'exec',
      'tauri',
      'android',
      'build',
      '--apk',
      '--target',
      'aarch64',
      '--ci'
    ], path.join(root, 'apps/desktop'))
    if (!dryRun) {
      const outRoot = path.join(root, 'apps/desktop/src-tauri/gen/android/app/build/outputs/apk')
      const apk = findApk(outRoot)
      if (!apk) throw new Error(`未找到 Android release APK（搜索目录：${outRoot}）`)
      mkdirSync(releaseDir, { recursive: true })
      const target = path.join(releaseDir, `PolyFrame.Player.${version}-arm64.apk`)
      copyFileSync(apk, target)
      log(`APK 产物：${path.relative(root, target)}`)
    }
  } else {
    log('已跳过 Android 打包（--skip-android）')
  }
  if (!dryRun) {
    // 汇总清单：把 release/<version> 下所有产物的 SHA256 写进 SHA256SUMS
    const sums = []
    for (const name of readdirSync(releaseDir).sort()) {
      if (name.endsWith('.sha256') || name === 'SHA256SUMS') continue
      const file = path.join(releaseDir, name)
      if (!statSync(file).isFile()) continue
      const line = await checksum(file)
      sums.push(line)
      log(`SHA256：${name} → ${line.split('  ')[0].slice(0, 16)}…`)
    }
    writeFileSync(path.join(releaseDir, 'SHA256SUMS'), sums.join(''), 'ascii')
    log(`清单：${path.relative(root, path.join(releaseDir, 'SHA256SUMS'))}`)
  }
} else {
  log('已跳过打包（--skip-dist）')
}

// ---------- 4. 后续人工步骤提示 ----------

log('完成。后续发布命令（人工确认后执行）：')
console.log(`  git add -A && git commit -m "release: v${version}"`)
console.log(`  git tag v${version} && git push origin main v${version}`)
console.log(`  gh release create v${version} apps/desktop/release/${version}/* --title "v${version}" --notes-file <notes.md>`)
