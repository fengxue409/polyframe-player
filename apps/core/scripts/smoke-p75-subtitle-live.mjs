/**
 * P75 真机验证：OpenSubtitles 真实外网搜索 + 下载（手动，需配真实 Key）
 *
 * 用法（Git Bash）：
 *   PF_OPENSUBTITLES_KEY=<你的Key> node apps/core/scripts/smoke-p75-subtitle-live.mjs
 *
 * 不配 Key 时静默跳过（exit 0），便于塞进手动验收清单。
 * 验证：config.set → search（真实外网，片名 Inception）→ download 首个 .srt → 落盘内容含时间轴。
 */
import { spawn } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import net from 'node:net'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const KEY = process.env.PF_OPENSUBTITLES_KEY ?? ''
if (!KEY) {
  console.log('跳过：未配置 PF_OPENSUBTITLES_KEY（真实外网验证需用户自备 Key）')
  process.exit(0)
}

const here = path.dirname(fileURLToPath(import.meta.url))
const coreRoot = path.resolve(here, '..')
const binCandidates = [
  path.join(coreRoot, 'target/release/pf-core.exe'),
  path.join(coreRoot, 'target/debug/pf-core.exe')
]

const GREEN = '\x1b[32m'
const RED = '\x1b[31m'
const DIM = '\x1b[2m'
const RESET = '\x1b[0m'
const results = []
const check = (name, ok, detail = '') => {
  results.push({ name, ok })
  console.log(`  ${ok ? GREEN + 'PASS' : RED + 'FAIL'}${RESET} ${name}${detail ? ` ${DIM}(${detail})${RESET}` : ''}`)
}

function startCore(envOverride = {}) {
  const bin = binCandidates.find((p) => existsSync(p))
  if (!bin) throw new Error('未找到 pf-core.exe，请先执行: pnpm core:build')
  const proc = spawn(bin, {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
    env: { ...process.env, ...envOverride }
  })
  let rpcToken = ''
  const portReady = new Promise((resolve, reject) => {
    let buf = ''
    const timer = setTimeout(() => reject(new Error('等待 PF_CORE_PORT 超时')), 15000)
    const onData = (d) => {
      buf += d.toString()
      const m = buf.match(/PF_CORE_PORT=(\d+)/)
      const t = buf.match(/PF_CORE_TOKEN=([0-9a-f]+)/)
      if (t) rpcToken = t[1]
      if (m) {
        clearTimeout(timer)
        proc.stdout.off('data', onData)
        resolve(Number(m[1]))
      }
    }
    proc.stdout.on('data', onData)
    proc.on('exit', (code) => {
      clearTimeout(timer)
      reject(new Error(`内核提前退出 code=${code}`))
    })
  })
  return { proc, portReady, token: () => rpcToken }
}

async function connectRpc(port, token) {
  const socket = net.connect(port, '127.0.0.1')
  socket.write('PF_AUTH ' + token + '\n')
  await new Promise((resolve, reject) => {
    socket.once('connect', resolve)
    socket.once('error', reject)
  })
  socket.setNoDelay(true)
  let lineBuf = ''
  let nextId = 1
  const pending = new Map()
  socket.on('data', (d) => {
    lineBuf += d.toString()
    let idx
    while ((idx = lineBuf.indexOf('\n')) >= 0) {
      const line = lineBuf.slice(0, idx).trim()
      lineBuf = lineBuf.slice(idx + 1)
      if (!line) continue
      let msg
      try {
        msg = JSON.parse(line)
      } catch {
        continue
      }
      if (msg.id !== undefined) {
        const p = pending.get(msg.id)
        if (p) {
          pending.delete(msg.id)
          clearTimeout(p.timer)
          msg.error ? p.reject(new Error(msg.error.message)) : p.resolve(msg.result)
        }
      }
    }
  })
  const request = (method, params) =>
    new Promise((resolve, reject) => {
      const id = nextId++
      const timer = setTimeout(() => {
        pending.delete(id)
        reject(new Error(`超时: ${method}`))
      }, 30000)
      pending.set(id, { resolve, reject, timer })
      socket.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    })
  return { socket, request }
}

const tmpRoot = path.join(process.env.TEMP ?? '.', `pf-smoke-p75-live-${process.pid}`)
let proc = null

try {
  const started = startCore({ LOCALAPPDATA: tmpRoot })
  proc = started.proc
  const port = await started.portReady
  const { request } = await connectRpc(port, started.token())

  await request('subtitle.config.set', { key: KEY })

  const search = await request('subtitle.search', { name: 'Inception', year: '2010' })
  check('真实外网搜索返回候选', Array.isArray(search?.items) && search.items.length > 0, `${search?.items?.length ?? 0} 条`)

  const srt = (search?.items ?? []).find((c) => /\.srt$/i.test(c.fileName))
  check('候选含 .srt 字幕', !!srt, srt?.fileName)

  if (srt) {
    const dl = await request('subtitle.download', { fileId: srt.fileId })
    const content = dl?.path ? readFileSync(dl.path, 'utf8') : ''
    check('下载落盘含时间轴（-->)', /-->/.test(content), dl?.fileName)
    check('返回剩余配额', typeof dl?.remaining === 'number', `remaining=${dl?.remaining}`)
  }
} catch (e) {
  console.log(`${RED}真机验证失败：${e.message}${RESET}`)
  results.push({ name: '整体流程', ok: false })
} finally {
  try {
    if (proc) proc.kill('SIGKILL')
  } catch {}
}

const failed = results.filter((r) => !r.ok).length
console.log(`\n${failed === 0 ? GREEN : RED}结果：${results.length - failed}/${results.length} 通过${RESET}`)
process.exit(failed === 0 ? 0 : 1)
