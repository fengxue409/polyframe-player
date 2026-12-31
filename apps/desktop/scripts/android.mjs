#!/usr/bin/env node
/**
 * Android 交叉编译环境引导：
 * - 自动定位本机 Android NDK（NDK_HOME / ANDROID_NDK_HOME / ANDROID_HOME / 默认安装路径）
 * - 注入 aarch64-linux-android 的 CC / CXX / AR / RANLIB / linker 环境变量，
 *   避免直接运行 cargo 时因缺少 NDK clang 导致 aws-lc-sys / ring / rusqlite 等 C 依赖编译中断
 * - 清理 tauri-plugin-* 残留的 android/.tauri（重复构建会报 os error 183）
 *
 * 用法：
 *   node scripts/android.mjs cargo check --target aarch64-linux-android --manifest-path src-tauri/Cargo.toml
 *   node scripts/android.mjs pnpm exec tauri android build --debug --apk --target aarch64 --ci
 */
import { spawnSync } from 'node:child_process'
import { existsSync, readdirSync, rmSync, statSync, utimesSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'

/** P76：arm64-v8a + armeabi-v7a 双 ABI（覆盖 32 位投影仪/盒子） */
const TARGETS = [
  { rust: 'aarch64-linux-android', wrapper: 'aarch64-linux-android' },
  { rust: 'armv7-linux-androideabi', wrapper: 'armv7a-linux-androideabi' }
]
/** 与 Android minSdk 24 对齐的 clang wrapper 版本（Tauri 2 最低支持 API 24） */
const API = 24

function fail(message) {
  console.error(`[android-env] ${message}`)
  process.exit(1)
}

function isDir(dir) {
  try {
    return statSync(dir).isDirectory()
  } catch {
    return false
  }
}

function ndkValid(dir) {
  if (!dir || !isDir(dir)) return false
  const prebuilt = path.join(dir, 'toolchains', 'llvm', 'prebuilt')
  return isDir(prebuilt) && readdirSync(prebuilt).some((name) => isDir(path.join(prebuilt, name, 'bin')))
}

function versionParts(name) {
  return name.split(/[.-]/).map((part) => Number(part) || 0)
}

function compareVersion(a, b) {
  const x = versionParts(a)
  const y = versionParts(b)
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const diff = (x[i] ?? 0) - (y[i] ?? 0)
    if (diff) return diff
  }
  return 0
}

function ndkFromSdk(sdk) {
  if (!sdk) return ''
  const root = path.join(sdk, 'ndk')
  if (!isDir(root)) return ''
  const dirs = readdirSync(root)
    .filter((name) => ndkValid(path.join(root, name)))
    .sort(compareVersion)
  return dirs.length ? path.join(root, dirs[dirs.length - 1]) : ''
}

function findNdk() {
  for (const key of ['NDK_HOME', 'ANDROID_NDK_HOME']) {
    const value = process.env[key]
    if (value && ndkValid(value)) return value
  }
  for (const key of ['ANDROID_HOME', 'ANDROID_SDK_ROOT']) {
    const found = ndkFromSdk(process.env[key])
    if (found) return found
  }
  const defaults = [
    process.env.LOCALAPPDATA && path.join(process.env.LOCALAPPDATA, 'Android', 'Sdk'),
    path.join(os.homedir(), 'Library', 'Android', 'sdk'),
    path.join(os.homedir(), 'Android', 'Sdk')
  ].filter(Boolean)
  for (const sdk of defaults) {
    const found = ndkFromSdk(sdk)
    if (found) return found
  }
  return ''
}

function findBinDir(ndk) {
  const prebuilt = path.join(ndk, 'toolchains', 'llvm', 'prebuilt')
  const names = readdirSync(prebuilt).filter((name) => isDir(path.join(prebuilt, name, 'bin')))
  const host =
    process.platform === 'win32'
      ? 'windows-x86_64'
      : process.platform === 'darwin'
        ? 'darwin-x86_64'
        : 'linux-x86_64'
  const picked = names.find((name) => name === host) ?? names[0]
  return picked ? path.join(prebuilt, picked, 'bin') : ''
}

function pickClang(bin, prefix) {
  const wrappers = readdirSync(bin)
    .map((name) => name.replace(/\.cmd$/, ''))
    .filter((name) => new RegExp(`^${prefix}\\d+-clang$`).test(name))
  const wanted = `${prefix}${API}-clang`
  const apiOf = (name) => Number(/\d+/.exec(name)?.[0] ?? 0)
  const picked = wrappers.includes(wanted)
    ? wanted
    : wrappers.sort((a, b) => apiOf(b) - apiOf(a))[0]
  if (!picked) return ''
  const exts = process.platform === 'win32' ? ['.cmd', ''] : ['']
  for (const ext of exts) {
    const file = path.join(bin, picked + ext)
    if (existsSync(file)) return file
  }
  return ''
}

function findTool(bin, names) {
  const exts = process.platform === 'win32' ? ['.exe', '.cmd', ''] : ['']
  for (const name of names) {
    for (const ext of exts) {
      const file = path.join(bin, name + ext)
      if (existsSync(file)) return file
    }
  }
  return ''
}

/** 清理 tauri-plugin-* 残留的 android/.tauri，避免重复构建触发 os error 183 */
function cleanPluginCache() {
  const registry = path.join(os.homedir(), '.cargo', 'registry', 'src')
  if (!isDir(registry)) return
  let cleaned = 0
  for (const index of readdirSync(registry)) {
    const indexDir = path.join(registry, index)
    if (!isDir(indexDir)) continue
    for (const crate of readdirSync(indexDir)) {
      if (!crate.startsWith('tauri-plugin-')) continue
      const crateDir = path.join(indexDir, crate)
      const stale = path.join(crateDir, 'android', '.tauri')
      if (!isDir(stale)) continue
      rmSync(stale, { recursive: true, force: true })
      const buildRs = path.join(crateDir, 'build.rs')
      if (existsSync(buildRs)) {
        const now = new Date()
        try {
          utimesSync(buildRs, now, now)
        } catch {
          // 只 touch 失败不影响编译
        }
      }
      cleaned++
    }
  }
  if (cleaned) console.log(`[android-env] 已清理 ${cleaned} 个 tauri-plugin 的残留 android/.tauri`)
}

const argv = process.argv.slice(2)
if (!argv.length || argv[0] === '--help' || argv[0] === '-h') {
  console.log('用法: node scripts/android.mjs <command> [args...]')
  console.log(
    '示例: node scripts/android.mjs cargo check --target aarch64-linux-android --manifest-path src-tauri/Cargo.toml'
  )
  process.exit(argv.length ? 0 : 1)
}

const ndk = findNdk()
if (!ndk) fail('未找到 Android NDK。请安装 NDK（r27+），或设置 NDK_HOME / ANDROID_HOME 后重试。')
const bin = findBinDir(ndk)
const ar = findTool(bin, ['llvm-ar'])
const ranlib = findTool(bin, ['llvm-ranlib'])

const env = { ...process.env, NDK_HOME: ndk }
for (const target of TARGETS) {
  const clang = pickClang(bin, target.wrapper)
  if (!clang) fail(`NDK 中缺少 ${target.wrapper} clang：${bin}`)
  const clangxx = clang.endsWith('.cmd')
    ? clang.replace(/clang\.cmd$/, 'clang++.cmd')
    : clang.replace(/clang$/, 'clang++')
  const key = target.rust.replace(/-/g, '_')
  const upper = target.rust.toUpperCase().replace(/-/g, '_')
  for (const suffix of [key, target.rust]) {
    env[`CC_${suffix}`] = clang
    env[`CXX_${suffix}`] = clangxx
    if (ar) env[`AR_${suffix}`] = ar
    if (ranlib) env[`RANLIB_${suffix}`] = ranlib
  }
  env[`CARGO_TARGET_${upper}_LINKER`] = clang
  console.log(`[android-env] CC  ${clang}`)
}

// cargo / rustup 在 Git Bash 里常不在 PATH：补上 ~/.cargo/bin
const cargoBin = path.join(os.homedir(), '.cargo', 'bin')
const sep = path.delimiter
if (isDir(cargoBin) && !(env.PATH ?? '').split(sep).includes(cargoBin)) {
  env.PATH = cargoBin + sep + (env.PATH ?? '')
}
// Tauri CLI 需要 ANDROID_HOME；从 NDK 路径反推（<sdk>/ndk/<version>）
if (!env.ANDROID_HOME) {
  const sdk = path.dirname(path.dirname(ndk))
  if (isDir(path.join(sdk, 'platforms'))) env.ANDROID_HOME = sdk
}

cleanPluginCache()
console.log(`[android-env] NDK ${ndk}`)

const [command, ...args] = argv
const result = spawnSync(command, args, {
  cwd: process.cwd(),
  env,
  stdio: 'inherit',
  shell: process.platform === 'win32'
})
if (result.error) fail(`无法启动 ${command}：${result.error.message}`)
process.exit(result.status ?? 1)
