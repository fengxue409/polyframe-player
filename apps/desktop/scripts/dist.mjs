#!/usr/bin/env node
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const version = JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8')).version
const release = path.join(root, 'release')
const releaseBuild = process.argv.includes('--release')
const output = path.join(release, releaseBuild ? version : 'local')
const stem = releaseBuild ? 'PolyFrame.Player.' + version : 'PolyFrame.Player'
const target = 'x86_64-pc-windows-msvc'
const cargoOutput = path.resolve(root, process.env.CARGO_TARGET_DIR || 'src-tauri/target')
const native = path.join(cargoOutput, target, 'release')
const tauriConfig = 'src-tauri/tauri.bundle.json'
const portableOnly = process.argv.includes('--portable')
const installerOnly = process.argv.includes('--installer')
const dryRun = process.argv.includes('--dry-run')

// P71：yt-dlp 随包分发（可选资源）。放到 apps/core/vendor/ytdlp/yt-dlp.exe 即会被打进
// resources/pf-core/yt-dlp.exe；未放置时照常打包，运行时自动降级（find_ytdlp 找不到即跳过）。
// 注意：Tauri 的 resources 不支持可选文件，因此这里在存在时生成一份临时 bundle 配置叠加。
const bundleConfig = JSON.parse(readFileSync(path.join(root, tauriConfig), 'utf8'))
const ytdlpVendor = path.resolve(root, '../../core/vendor/ytdlp/yt-dlp.exe')
const bundleWithYtdlp = existsSync(ytdlpVendor)
if (bundleWithYtdlp) {
  bundleConfig.bundle.resources['../../core/vendor/ytdlp/yt-dlp.exe'] = 'pf-core/yt-dlp.exe'
}
const resourceConfig = bundleConfig.bundle.resources
let generatedConfig = ''
function tauriArgsFor() {
  if (!bundleWithYtdlp) return ['exec', 'tauri', 'build', '--ci', '--target', target, '--config', tauriConfig]
  if (!generatedConfig) {
    generatedConfig = path.join(os.tmpdir(), `polyframe-tauri-bundle-${process.pid}.json`)
    writeFileSync(generatedConfig, JSON.stringify(bundleConfig, null, 2))
  }
  return ['exec', 'tauri', 'build', '--ci', '--target', target, '--config', generatedConfig]
}

function run(bin, args, cwd, shell = false) {
  const result = spawnSync(bin, args, { cwd, shell, stdio: 'inherit' })
  if (result.error) throw result.error
  if (result.status !== 0) throw new Error(bin + ' 构建失败（' + (result.status ?? result.signal) + '）')
}

function nsisCompiler() {
  const roots = [process.env.LOCALAPPDATA, process.env.ProgramFiles, process.env['ProgramFiles(x86)']].filter(Boolean)
  return [process.env.PF_MAKENSIS, path.join(cargoOutput, '.tauri', 'NSIS', 'makensis.exe'), ...roots.flatMap((dir) =>
    [path.join(dir, 'tauri', 'NSIS', 'makensis.exe'), path.join(dir, 'NSIS', 'makensis.exe')])]
    .find((file) => file && existsSync(file)) ?? 'makensis.exe'
}

async function checksum(file) {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  writeFileSync(file + '.sha256', hash.digest('hex') + '  ' + path.basename(file) + '\n', 'ascii')
}

if (dryRun) {
  console.log('[dist] pnpm ' + tauriArgsFor().join(' '))
  console.log('[dist] yt-dlp 随包：' + (bundleWithYtdlp ? '是（' + ytdlpVendor + '）' : '否（apps/core/vendor/ytdlp/yt-dlp.exe 未放置，可选项）'))
  if (!installerOnly) console.log('[dist] NSIS 封装便携版')
  console.log('[dist] 产物目录 ' + output)
  if (generatedConfig) rmSync(generatedConfig, { force: true })
  process.exit(0)
}

let stage
let preserveStage = false
try {
  if (process.platform !== 'win32') throw new Error('Windows 安装包需要在 Windows 上构建')
  if (portableOnly && installerOnly) throw new Error('--portable 和 --installer 只能选一个')
  for (const from of Object.keys(resourceConfig)) {
    if (!existsSync(path.resolve(root, 'src-tauri', from))) throw new Error('缺少打包资源 ' + from)
  }
  run('pnpm', tauriArgsFor(), root, true)
  mkdirSync(release, { recursive: true })
  stage = mkdtempSync(path.join(release, '.build-'))
  const artifacts = path.join(stage, 'artifacts')
  mkdirSync(artifacts)
  const files = []

  if (!portableOnly) {
    const nsisDir = path.join(native, 'bundle', 'nsis')
    const source = readdirSync(nsisDir).find((name) => name.includes('_' + version + '_') && name.endsWith('-setup.exe'))
    if (!source) throw new Error('找不到当前版本的 Tauri NSIS 安装包')
    const installer = path.join(artifacts, stem + '.Setup.exe')
    copyFileSync(path.join(nsisDir, source), installer)
    files.push(installer)
  }

  if (!installerOnly) {
    const payload = path.join(stage, 'payload')
    mkdirSync(path.join(payload, 'pf-core'), { recursive: true })
    const binary = ['PolyFrame Player.exe', 'polyframe-player.exe'].map((name) => path.join(native, name)).find(existsSync)
    if (!binary) throw new Error('找不到 Tauri 产物')
    copyFileSync(binary, path.join(payload, 'PolyFrame Player.exe'))
    for (const [from, to] of Object.entries(resourceConfig)) {
      copyFileSync(path.resolve(root, 'src-tauri', from), path.join(payload, to))
    }
    const portable = path.join(artifacts, stem + '.exe')
    run(nsisCompiler(), ['/V2', '/DPAYLOAD=' + payload, '/DOUTPUT=' + portable, 'portable.nsi'], path.join(root, 'src-tauri'))
    files.push(portable)
  }

  for (const file of files) await checksum(file)
  const previous = path.join(stage, 'previous')
  if (existsSync(output)) {
    // Keep the other package when rebuilding only one distribution.
    for (const name of readdirSync(output)) {
      if ((portableOnly && name.startsWith(stem + '.Setup.exe')) || (installerOnly && name.startsWith(stem + '.exe'))) {
        copyFileSync(path.join(output, name), path.join(artifacts, name))
      }
    }
    renameSync(output, previous)
  }
  try {
    renameSync(artifacts, output)
  } catch (error) {
    if (existsSync(previous)) {
      preserveStage = true
      renameSync(previous, output)
      preserveStage = false
    }
    throw error
  }
  console.log('[dist] ' + output)
} catch (error) {
  console.error('[dist] ' + error.message + (preserveStage ? '。上次产物保存在 ' + path.join(stage, 'previous') : ''))
  process.exitCode = 1
} finally {
  if (stage && !preserveStage) rmSync(stage, { recursive: true, force: true, maxRetries: 3 })
  if (generatedConfig) rmSync(generatedConfig, { force: true })
}
