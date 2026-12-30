/**
 * P67 MP4 多进程下载冒烟测试
 *  A. config.get_download / config.set_download 包含 processes，越界值被拒绝
 *  B. processes=2 + connections=2 创建 MP4 precache 任务：子进程池成功启动并完成全量落盘
 *  C. /file 虚拟文件全量字节与 origin 一致，无残留 .part 临时分片
 *
 * 运行：node apps/core/scripts/smoke-mp4-multiproc.mjs（需先 pnpm core:build）
 */
import { spawn, execSync } from 'node:child_process'
import http from 'node:http'
import crypto from 'node:crypto'
import { existsSync, readdirSync, statSync } from 'node:fs'
import net from 'node:net'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const httpGet = (url, headers = {}) =>
  new Promise((resolve, reject) => {
    const req = http.get(url, { headers, timeout: 20000 }, (res) => {
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => resolve({ status: res.statusCode, body: Buffer.concat(chunks), headers: res.headers }))
    })
    req.on('timeout', () => req.destroy(new Error('http 超时')))
    req.on('error', reject)
  })

function startMp4Origin(state, sizeMiB = 16) {
  const size = sizeMiB * 1024 * 1024
  const body = crypto.randomBytes(size)
  const origin = http.createServer((req, res) => {
    const r = req.headers.range
    state.hits++
    if (!r) {
      res.writeHead(200, { 'content-length': size })
      res.end(body)
      return
    }
    const m = r.match(/bytes=(\d+)-(\d*)/)
    if (!m) {
      res.writeHead(416)
      res.end()
      return
    }
    const start = Number(m[1])
    const end = m[2] ? Math.min(Number(m[2]), size - 1) : size - 1
    state.rangeHits++
    res.writeHead(206, {
      'content-range': `bytes ${start}-${end}/${size}`,
      'content-length': end - start + 1,
      'accept-ranges': 'bytes'
    })
    res.end(body.subarray(start, end + 1))
  })
  return new Promise((resolve) => {
    origin.listen(0, '127.0.0.1', () =>
      resolve({ server: origin, url: `http://127.0.0.1:${origin.address().port}/video.mp4`, body, size })
    )
  })
}

function startCore(envOverride = {}) {
  const bin = binCandidates.find((p) => existsSync(p))
  if (!bin) throw new Error('未找到 pf-core.exe，请先执行: pnpm core:build')
  const proc = spawn(bin, {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
    env: { ...process.env, ...envOverride, PF_PROXY_ALLOW_PRIVATE: '1' }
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
  return { proc, portReady, getToken: () => rpcToken }
}

async function connectRpc(port, token) {
  const socket = net.connect(port, '127.0.0.1')
  socket.write('PF_AUTH ' + token + '\n')
  await new Promise((resolve, reject) => {
    socket.once('connect', resolve)
    socket.once('error', reject)
  })
  socket.setNoDelay(true)
  const notifications = []
  const pending = new Map()
  let lineBuf = ''
  let nextId = 1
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
      if (msg.method) {
        notifications.push(msg)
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
  return { socket, request, notifications }
}

function findPartFiles(dir) {
  const out = []
  if (!existsSync(dir)) return out
  for (const name of readdirSync(dir)) {
    const p = path.join(dir, name)
    let st
    try {
      st = statSync(p)
    } catch {
      continue
    }
    if (st.isDirectory()) out.push(...findPartFiles(p))
    else if (name.endsWith('.part')) out.push(p)
  }
  return out
}

const tmpRoot = path.join(process.env.TEMP ?? '.', `pf-smoke-mp4mp-${process.pid}`)
let proc = null
let extra = []

try {
  const bin = binCandidates.find((p) => existsSync(p))
  console.log(`${DIM}启动内核: ${bin}${RESET}`)
  const core = startCore({ LOCALAPPDATA: tmpRoot })
  proc = core.proc
  const port = await core.portReady
  const { request, notifications } = await connectRpc(port, core.getToken())

  console.log(`\n${DIM}—— A 轮：下载配置 processes ——${RESET}`)
  const cfg0 = await request('config.get_download')
  check('config.get_download 返回 processes=0', cfg0?.processes === 0, JSON.stringify(cfg0))
  const cfg1 = await request('config.set_download', { connections: 2, prefetchSlots: 1, processes: 2 })
  check(
    'config.set_download 保存 processes=2',
    cfg1?.connections === 2 && cfg1?.prefetchSlots === 1 && cfg1?.processes === 2,
    JSON.stringify(cfg1)
  )
  let invalidErr = ''
  try {
    await request('config.set_download', { processes: 9 })
  } catch (e) {
    invalidErr = e.message
  }
  check('processes 越界被拒绝', invalidErr.includes('processes'), invalidErr)

  console.log(`\n${DIM}—— B 轮：MP4 多进程下载 ——${RESET}`)
  const st = { hits: 0, rangeHits: 0 }
  const origin = await startMp4Origin(st, 16)
  extra.push(origin.server)
  const created = await request('task.create', { url: origin.url, title: 'P67-mp4mp', cacheMode: 'precache' })
  const task = created?.task
  check('MP4 任务创建', task?.protocol === 'mp4' && !!task?.playUrl, `id=${task?.id}`)
  // P68：16MiB ≤64MiB → 512KiB 分块 = 32 块
  const expectSegs = Math.ceil(origin.size / (512 * 1024))
  let segDone = 0
  for (let i = 0; i < 120; i++) {
    await sleep(300)
    const list = await request('task.list')
    segDone = list?.tasks?.find((t) => t.id === task.id)?.segDone ?? 0
    if (segDone >= expectSegs) break
  }
  check(`多进程完成全量落盘（${expectSegs} 块）`, segDone === expectSegs, `${segDone}/${expectSegs}`)
  const enabled = notifications.some(
    (n) => n.method === 'core.log' && String(n.params?.message ?? '').includes('MP4 多进程下载已启用')
  )
  check('日志确认多进程子进程池启动', enabled)
  check('origin 收到 Range 请求', st.rangeHits >= 4, `rangeHits=${st.rangeHits}`)

  const full = await httpGet(task.playUrl, { Range: 'bytes=0-' })
  check(
    '/file 全量字节与 origin 一致',
    full.status === 206 && full.body.equals(origin.body),
    `${full.body.length}B`
  )
  const parts = findPartFiles(tmpRoot)
  check('无残留 .part 临时分片', parts.length === 0, parts.slice(0, 3).join(', '))
} catch (e) {
  check('P67 冒烟执行', false, String(e.message).slice(0, 300))
} finally {
  try {
    for (const s of extra) s.close()
    proc?.kill()
    // 只杀本次脚本启动的内核进程树（含多进程 worker），避免误杀桌面端内核
    if (proc?.pid) execSync(`taskkill /PID ${proc.pid} /T /F 2>nul`)
  } catch {}
}

await sleep(500)
const failed = results.filter((x) => !x.ok).length
console.log(`\n${failed === 0 ? GREEN + '全部通过' : RED + `${failed}/${results.length} 项失败`}${RESET}（${results.length} 项）`)
process.exit(failed === 0 ? 0 : 1)
