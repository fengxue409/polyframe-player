/**
 * P68 S1 · MP4 快进观感自动化验收（等价于 docs/P68 §3.2 实机清单）
 *
 * 覆盖：
 *   A. 大文件（200MiB → 1MiB 分块 = 200 块）限速源 + online 档：
 *      冷启动首字节 → 5 次随机拖动首字节（每次 < 阈值，无「长时间转圈」）
 *      → 反方向回退确认旧回源被取消（无带宽堆积）→ 收集 P68 指标。
 *   B. 三档缓存语义快查（小文件快速源）：online 不落盘 / stream 窗口预取 / precache 全量落盘零回源。
 *
 * 判定阈值：限速 16KiB/40ms 下，256KiB 首段回源 ≈ 640ms；整块 1MiB ≈ 2.5s。
 *   firstByteMs < 1200 即证明「首段切片流式输出」生效（不是等整块），观感上即无长时间转圈。
 *
 * 运行：node apps/core/scripts/smoke-p68-accept.mjs（需先 pnpm core:build）
 */
import { spawn, execSync } from 'node:child_process'
import http from 'node:http'
import crypto from 'node:crypto'
import { existsSync } from 'node:fs'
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

/** 限速 MP4 origin：Range 响应按 stepBytes / delayMs 分片慢发，记录每次 Range 与是否被客户端中断 */
function startThrottledOrigin(state, sizeMiB, stepBytes = 16 * 1024, delayMs = 40) {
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
    const entry = { start, end, aborted: false, done: false }
    state.ranges.push(entry)
    res.writeHead(206, {
      'content-range': `bytes ${start}-${end}/${size}`,
      'content-length': end - start + 1,
      'accept-ranges': 'bytes'
    })
    let pos = start
    const tick = () => {
      if (res.destroyed) {
        if (!entry.done) entry.aborted = true
        return
      }
      if (pos > end) {
        entry.done = true
        res.end()
        return
      }
      const next = Math.min(end + 1, pos + stepBytes)
      res.write(body.subarray(pos, next))
      pos = next
      setTimeout(tick, delayMs)
    }
    res.on('close', () => {
      if (!entry.done) entry.aborted = true
    })
    tick()
  })
  return new Promise((resolve) => {
    origin.listen(0, '127.0.0.1', () =>
      resolve({ server: origin, url: `http://127.0.0.1:${origin.address().port}/video.mp4`, body, size })
    )
  })
}

/** 快速 origin（无节流）：三档语义快查用 */
function startFastOrigin(state, sizeMiB = 8) {
  const size = sizeMiB * 1024 * 1024
  const body = crypto.randomBytes(size)
  const origin = http.createServer((req, res) => {
    const r = req.headers.range
    state.hits++
    const start = Number((r?.match(/bytes=(\d+)-/) ?? [])[1] ?? 0)
    const end = r ? Math.min(Number((r.match(/-(\d*)/) ?? [])[1]) || size - 1, size - 1) : size - 1
    if (r) {
      res.writeHead(206, {
        'content-range': `bytes ${start}-${end}/${size}`,
        'content-length': end - start + 1,
        'accept-ranges': 'bytes'
      })
    } else {
      res.writeHead(200, { 'content-length': size })
    }
    res.end(body.subarray(start, end + 1))
  })
  return new Promise((resolve) => {
    origin.listen(0, '127.0.0.1', () =>
      resolve({ server: origin, url: `http://127.0.0.1:${origin.address().port}/video.mp4`, body, size })
    )
  })
}

/** GET 并记录首字节；abortAfter > 0 收到该字节数后主动断开（模拟连续拖动） */
function httpGetTimed(url, headers = {}, opts = {}) {
  return new Promise((resolve, reject) => {
    const t0 = Date.now()
    let settled = false
    const done = (v) => {
      if (settled) return
      settled = true
      resolve(v)
    }
    const req = http.get(url, { headers, timeout: 30000 }, (res) => {
      let firstByteMs = 0
      let received = 0
      const chunks = []
      res.on('data', (c) => {
        if (!firstByteMs) firstByteMs = Date.now() - t0
        chunks.push(c)
        received += c.length
        if (opts.abortAfter && received >= opts.abortAfter) {
          req.destroy()
          done({ status: res.statusCode, firstByteMs, aborted: true, body: Buffer.concat(chunks) })
        }
      })
      res.on('end', () => done({ status: res.statusCode, firstByteMs, aborted: false, body: Buffer.concat(chunks) }))
      res.on('error', () => {})
    })
    req.on('timeout', () => req.destroy(new Error('http 超时')))
    req.on('error', (e) => {
      if (opts.abortAfter && settled) return
      reject(e)
    })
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
  const notifications = []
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

const tmpRoot = path.join(process.env.TEMP ?? '.', `pf-smoke-p68-accept-${process.pid}`)
const CHUNK = 1024 * 1024 // 200MiB 文件 → 1MiB 分块
const SEEK_FB_MAX = 1200 // 首字节阈值（ms）
let proc = null
const extra = []

try {
  const bin = binCandidates.find((p) => existsSync(p))
  console.log(`${DIM}启动内核: ${bin}${RESET}`)
  const started = startCore({ LOCALAPPDATA: tmpRoot })
  proc = started.proc
  const port = await started.portReady
  const { request, notifications } = await connectRpc(port, started.token())
  const pstats = () => notifications.filter((n) => n.method === 'proxy.stats')

  // ================= A 轮：大文件 seek 观感（online） =================
  console.log(`\n${DIM}—— A 轮：200MiB 大文件在线快进观感（限速 16KiB/40ms） ——${RESET}`)
  const stA = { hits: 0, ranges: [] }
  const originA = await startThrottledOrigin(stA, 200)
  extra.push(originA.server)
  const createdA = await request('task.create', { url: originA.url, title: 'P68-accept', cacheMode: 'online' })
  const taskA = createdA?.task
  check('online 任务创建（protocol=mp4 + /file 虚拟文件）', taskA?.protocol === 'mp4' && taskA?.playUrl?.includes('/file/'), `${taskA?.protocol}`)

  // 冷启动首字节
  const cold = await httpGetTimed(taskA.playUrl, { Range: `bytes=0-${CHUNK - 1}` })
  check(
    '冷启动首字节（256KiB 首段流式，非等整块）',
    cold.status === 206 && cold.body.equals(originA.body.subarray(0, CHUNK)) && cold.firstByteMs < SEEK_FB_MAX,
    `${cold.firstByteMs}ms`
  )

  // 5 次随机拖动：目标块随机散布，每次只量首字节（收到首段就断，模拟连续拖走）
  const targets = []
  while (targets.length < 5) {
    const c = 2 + Math.floor(Math.random() * 195) // 块 2..197，避开首尾
    if (!targets.includes(c)) targets.push(c)
  }
  const seekFirstBytes = []
  for (let i = 0; i < targets.length; i++) {
    const off = targets[i] * CHUNK
    const r = await httpGetTimed(taskA.playUrl, { Range: `bytes=${off}-${off + CHUNK - 1}` }, { abortAfter: 96 * 1024 })
    seekFirstBytes.push(r.firstByteMs)
  }
  const seekMax = Math.max(...seekFirstBytes)
  check(
    `5 次随机拖动首字节全部 < ${SEEK_FB_MAX}ms（无长时间转圈）`,
    seekFirstBytes.every((t) => t > 0 && t < SEEK_FB_MAX),
    `[${seekFirstBytes.join(', ')}]`
  )

  // 反方向回退：先向前拖到远处（收 64KiB 即断，模拟还没播完又拖回），再回退到近处
  const farOff = 180 * CHUNK
  const nearOff = 5 * CHUNK
  const beforeReverse = stA.ranges.length
  const fwd = await httpGetTimed(taskA.playUrl, { Range: `bytes=${farOff}-${farOff + CHUNK - 1}` }, { abortAfter: 64 * 1024 })
  const back = await httpGetTimed(taskA.playUrl, { Range: `bytes=${nearOff}-${nearOff + CHUNK - 1}` }, { abortAfter: 64 * 1024 })
  await sleep(500)
  // 引擎流式回源首段只向源站请求 256KiB 切片（STREAM_FIRST_SPAN），按 start 对齐匹配即可
  const farEntry = stA.ranges.slice(beforeReverse).find((e) => e.start === farOff)
  const nearEntry = stA.ranges.find((e) => e.start === nearOff)
  check(
    '反方向回退：旧位置回源被取消，新位置首字节快速',
    fwd.aborted && !!farEntry?.aborted && !!nearEntry && back.firstByteMs < SEEK_FB_MAX,
    `回退首字节 ${back.firstByteMs}ms / 旧回源 aborted=${farEntry?.aborted}`
  )

  // P68 指标（proxy.stats 通知；online 档无下载 worker，seek 抢占计数恒 0，属预期，
  // 下载 worker 的抢占取消已由 smoke-p68 E 轮断言覆盖）
  await sleep(300)
  const stats = pstats()
  const last = stats[stats.length - 1]?.params?.stats ?? {}
  console.log(`  ${DIM}P68 指标：seek 抢占 ${last.seekPreempts ?? 0} 次 · 单飞命中 ${last.singleFlightHits ?? 0} · 流式首字节 ${last.streamFirstByteMs ?? 0}ms · 续传 ${last.streamResumeBytes ?? 0}B${RESET}`)
  check(
    'P68 指标：流式首字节耗时 < 阈值（代理已边收边推，非整块缓冲）',
    (last.streamFirstByteMs ?? 0) < SEEK_FB_MAX,
    `streamFirstByteMs=${last.streamFirstByteMs}`
  )

  // ================= B 轮：三档缓存语义快查 =================
  console.log(`\n${DIM}—— B 轮：三档缓存语义（8MiB 快速源） ——${RESET}`)
  const stB = { hits: 0, ranges: [] }
  const originB = await startFastOrigin(stB, 8)
  extra.push(originB.server)

  // online：不落盘
  const on = await request('task.create', { url: originB.url, title: 'accept-online', cacheMode: 'online' })
  const onSeg = on?.task
  await httpGetTimed(onSeg.playUrl, { Range: 'bytes=0-262143' })
  await sleep(200)
  const onRow = (await request('task.list'))?.tasks?.find((t) => t.id === onSeg.id)
  check('online 档：回源播放但不落盘（segDone=0）', onRow?.segDone === 0, `segDone=${onRow?.segDone}`)

  // stream：窗口预取
  const st = await request('task.create', { url: originB.url, title: 'accept-stream', cacheMode: 'stream' })
  const stSeg = st?.task
  await httpGetTimed(stSeg.playUrl, { Range: 'bytes=0-262143' })
  let stRow = null
  for (let i = 0; i < 40; i++) {
    stRow = (await request('task.list'))?.tasks?.find((t) => t.id === stSeg.id)
    if (stRow?.segDone > 0) break
    await sleep(100)
  }
  check('stream 档：播放头附近窗口预取落盘', (stRow?.segDone ?? 0) > 0, `segDone=${stRow?.segDone}/${stRow?.segTotal}`)

  // precache：全量落盘 + seek 零回源
  const pc = await request('task.create', { url: originB.url, title: 'accept-precache', cacheMode: 'precache' })
  const pcSeg = pc?.task
  let pcRow = null
  for (let i = 0; i < 100; i++) {
    pcRow = (await request('task.list'))?.tasks?.find((t) => t.id === pcSeg.id)
    if (pcRow?.segTotal > 0 && pcRow?.segDone >= pcRow?.segTotal) break
    await sleep(100)
  }
  check('precache 档：全量落盘', pcRow?.segDone === pcRow?.segTotal, `segDone=${pcRow?.segDone}/${pcRow?.segTotal}`)
  const beforeHit = stB.hits
  const hit = await httpGetTimed(pcSeg.playUrl, { Range: 'bytes=5242880-5505023' })
  check(
    'precache 档：seek 命中缓存零回源且字节一致',
    hit.status === 206 && hit.body.equals(originB.body.subarray(5242880, 5505024)) && stB.hits === beforeHit,
    `新增回源=${stB.hits - beforeHit}`
  )
} catch (e) {
  check('P68 观感验收执行', false, String(e?.stack ?? e).slice(0, 400))
} finally {
  try {
    for (const s of extra) s.close()
    proc?.kill()
    if (proc?.pid) execSync(`taskkill /PID ${proc.pid} /T /F 2>nul`)
  } catch {}
}

await sleep(500)
const failed = results.filter((x) => !x.ok).length
console.log(`\n${failed === 0 ? GREEN + '全部通过' : RED + `${failed}/${results.length} 项失败`}${RESET}（${results.length} 项）`)
process.exit(failed === 0 ? 0 : 1)
