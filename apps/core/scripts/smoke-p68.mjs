/**
 * P68 冒烟测试：MP4 快进不卡（seek 抢占取消 / 单飞回源 / 1MiB-512KiB 分块 / 字节级流式 + 部分命中 tee）
 *  A. 在线流式：限速源（16KiB/40ms）整块 512KiB → /file 首字节远早于整块完成（边收边推）
 *     + 客户端断开（模拟 seek）→ 源站连接被取消
 *  B. 分块几何：32MiB（≤64MiB）→ 512KiB 分块 = 64 块
 *  C. 单飞：同一块并发两个 /file 请求 → 源站只收到 1 次 Range（第二请求等首请求落盘后命中缓存）
 *  D. 部分命中/tee：限速源下首请求收 ~96KiB 后断开 → 二次请求从已 tee 的偏移续传（Range 起点 > 块起点）
 *     + 整片收齐后落盘，再请求零回源
 *
 * 运行：node apps/core/scripts/smoke-p68.mjs（需先 pnpm core:build）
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

/** GET 并记录首字节时间；abortAfter > 0 时收到该字节数后主动断开（模拟 seek/停止） */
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
          done({
            status: res.statusCode,
            headers: res.headers,
            firstByteMs,
            totalMs: Date.now() - t0,
            aborted: true,
            body: Buffer.concat(chunks)
          })
        }
      })
      res.on('end', () =>
        done({
          status: res.statusCode,
          headers: res.headers,
          firstByteMs,
          totalMs: Date.now() - t0,
          aborted: false,
          body: Buffer.concat(chunks)
        })
      )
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

const tmpRoot = path.join(process.env.TEMP ?? '.', `pf-smoke-p68-${process.pid}`)
let proc = null
const extra = []
const CHUNK = 512 * 1024

try {
  const bin = binCandidates.find((p) => existsSync(p))
  console.log(`${DIM}启动内核: ${bin}${RESET}`)
  const first = startCore({ LOCALAPPDATA: tmpRoot })
  proc = first.proc
  const port = await first.portReady
  const { request } = await connectRpc(port, first.token())

  // ================= A 轮：在线流式 + 断开取消 =================
  console.log(`\n${DIM}—— A 轮：限速源字节级流式 + 断开取消 ——${RESET}`)
  const stA = { hits: 0, ranges: [] }
  const originA = await startThrottledOrigin(stA, 8)
  extra.push(originA.server)
  const createdA = await request('task.create', { url: originA.url, title: 'P68-stream', cacheMode: 'online' })
  const taskA = createdA?.task
  check('online 任务创建（/file 虚拟文件）', taskA?.protocol === 'mp4' && taskA?.playUrl?.includes('/file/'))

  const rA = await httpGetTimed(taskA.playUrl, { Range: `bytes=0-${CHUNK - 1}` })
  check(
    '流式首字节远早于整块完成（边收边推）',
    rA.status === 206 &&
      rA.body.equals(originA.body.subarray(0, CHUNK)) &&
      rA.firstByteMs < 800 &&
      rA.totalMs > 900,
    `首字节 ${rA.firstByteMs}ms / 全块 ${rA.totalMs}ms`
  )

  // 模拟 seek：请求块 0 收到 ~64KiB 后断开，紧接着请求块 4
  const beforeAbort = stA.ranges.length
  const rSeekOld = await httpGetTimed(taskA.playUrl, { Range: `bytes=0-${CHUNK - 1}` }, { abortAfter: 64 * 1024 })
  const offB = 4 * CHUNK
  const rSeekNew = await httpGetTimed(taskA.playUrl, { Range: `bytes=${offB}-${offB + CHUNK - 1}` })
  await sleep(400)
  const oldEntry = stA.ranges
    .slice(beforeAbort)
    .find((e) => e.start === 0 && e.end === 256 * 1024 - 1)
  check(
    'seek 断开后源站连接被取消 + 新位置快速首字节',
    rSeekOld.aborted &&
      !!oldEntry?.aborted &&
      rSeekNew.status === 206 &&
      rSeekNew.body.equals(originA.body.subarray(offB, offB + CHUNK)) &&
      rSeekNew.firstByteMs < 800,
    `旧连接 aborted=${oldEntry?.aborted} / 新位置首字节 ${rSeekNew.firstByteMs}ms`
  )

  // ================= B 轮：分块几何（512KiB） =================
  console.log(`\n${DIM}—— B 轮：MP4 分块几何（≤64MiB → 512KiB） ——${RESET}`)
  const stB = { hits: 0, ranges: [] }
  const originB = await startThrottledOrigin(stB, 32)
  extra.push(originB.server)
  const createdB = await request('task.create', { url: originB.url, title: 'P68-chunk', cacheMode: 'precache' })
  const taskB = createdB?.task
  // 立刻暂停下载 job：让后续 /file 流式请求独占测试（暂停不影响代理播放）
  await request('task.pause', { taskId: taskB.id })
  let rowB = null
  for (let i = 0; i < 20; i++) {
    const list = await request('task.list')
    rowB = list?.tasks?.find((t) => t.id === taskB.id)
    if (rowB?.segTotal > 0) break
    await sleep(100)
  }
  check('32MiB 任务 segTotal=64（512KiB 分块）', rowB?.segTotal === 64, `segTotal=${rowB?.segTotal}`)

  // ================= C 轮：同块并发单飞 =================
  console.log(`\n${DIM}—— C 轮：同块并发单飞回源 ——${RESET}`)
  const off40 = 40 * CHUNK
  const beforeC = stB.ranges.length
  const [c1, c2] = await Promise.all([
    httpGetTimed(taskB.playUrl, { Range: `bytes=${off40}-${off40 + CHUNK - 1}` }),
    httpGetTimed(taskB.playUrl, { Range: `bytes=${off40}-${off40 + CHUNK - 1}` })
  ])
  const entriesC = stB.ranges
    .slice(beforeC)
    .filter((e) => e.start >= off40 && e.start < off40 + CHUNK && e.end <= off40 + CHUNK - 1)
  const bytesC = entriesC.reduce((a, e) => a + (e.end - e.start + 1), 0)
  check(
    '同块并发两次请求 → 源站仅拉取 1 份字节 + 两路字节一致',
    c1.body.equals(originB.body.subarray(off40, off40 + CHUNK)) &&
      c2.body.equals(c1.body) &&
      bytesC === CHUNK,
    `origin 分片段=${entriesC.length} 共 ${bytesC}B`
  )
  check(
    '首段回源切片 256KiB（缩短 seek 首帧等待）',
    entriesC[0]?.start === off40 && entriesC[0]?.end === off40 + 256 * 1024 - 1,
    `首段=${entriesC[0] ? entriesC[0].end - entriesC[0].start + 1 : '?'}B`
  )

  // ================= D 轮：部分命中/tee 续传 =================
  console.log(`\n${DIM}—— D 轮：部分缓存 tee + 断点续传 ——${RESET}`)
  const off50 = 50 * CHUNK
  const beforeD = stB.ranges.length
  const dAbort = await httpGetTimed(
    taskB.playUrl,
    { Range: `bytes=${off50}-${off50 + CHUNK - 1}` },
    { abortAfter: 96 * 1024 }
  )
  await sleep(500)
  const dFull = await httpGetTimed(taskB.playUrl, { Range: `bytes=${off50}-${off50 + CHUNK - 1}` })
  const entriesD = stB.ranges
    .slice(beforeD)
    .filter((e) => e.start >= off50 && e.start <= off50 + CHUNK - 1)
  const firstD = entriesD[0]
  const secondD = entriesD[1]
  check(
    '首请求断开后二次请求从部分缓存偏移续传',
    dAbort.aborted &&
      dFull.status === 206 &&
      dFull.body.equals(originB.body.subarray(off50, off50 + CHUNK)) &&
      !!firstD &&
      firstD.start === off50 &&
      !!secondD &&
      secondD.start > off50 &&
      secondD.start < off50 + CHUNK,
    `resumeFrom=+${secondD ? secondD.start - off50 : '?'}B`
  )
  const beforeHit = stB.ranges.length
  const dHit = await httpGetTimed(taskB.playUrl, { Range: `bytes=${off50}-${off50 + CHUNK - 1}` })
  await sleep(200)
  check(
    '整片收齐落盘后再次请求零回源（缓存命中）',
    dHit.body.equals(dFull.body) && stB.ranges.length === beforeHit,
    `新增回源=${stB.ranges.length - beforeHit}`
  )

  // ================= E 轮：下载 job 的 seek 抢占（取消旧块在途回源） =================
  console.log(`\n${DIM}—— E 轮：下载调度 seek 抢占旧回源 ——${RESET}`)
  const stE = { hits: 0, ranges: [] }
  const originE = await startThrottledOrigin(stE, 16)
  extra.push(originE.server)
  const createdE = await request('task.create', { url: originE.url, title: 'P68-seek-job', cacheMode: 'stream' })
  const taskE = createdE?.task
  // 等下载 job 真正开始拉块 0..（限速源下 1.3s/块，足够观察）
  for (let i = 0; i < 40; i++) {
    const started = stE.ranges.some(
      (e) => (e.start > 0 && e.start < CHUNK) || (e.start === 0 && e.end >= 256 * 1024 - 1)
    )
    if (started) break
    await sleep(50)
  }
  const off20 = 20 * CHUNK
  const eSeek = await httpGetTimed(taskE.playUrl, { Range: `bytes=${off20}-${off20 + CHUNK - 1}` })
  await sleep(600)
  const oldEntries = stE.ranges.filter((e) => e.start < 4 * CHUNK && e.end < 5 * CHUNK)
  const preempted = oldEntries.filter((e) => e.aborted).length
  const hit20 = stE.ranges.some((e) => e.start === off20)
  const prefetch21 = stE.ranges.some((e) => e.start === 21 * CHUNK)
  check(
    'seek 后旧在途分片回源被取消 + 新位置生效',
    eSeek.status === 206 &&
      eSeek.body.equals(originE.body.subarray(off20, off20 + CHUNK)) &&
      preempted >= 1 &&
      hit20,
    `旧块取消 ${preempted} 个 / 新块回源=${hit20}`
  )
  check('seek 后调度按新锚点预取后续分片', prefetch21, `chunk21=${prefetch21}`)
} catch (e) {
  check('P68 冒烟执行', false, String(e?.stack ?? e).slice(0, 400))
} finally {
  try {
    for (const s of extra) s.close()
    proc?.kill()
    // 只杀本次脚本启动的内核进程树（含多进程 worker），不能按映像名全杀，
    // 否则会误杀桌面端正在运行的内核导致播放中断/代理端口失效
    if (proc?.pid) execSync(`taskkill /PID ${proc.pid} /T /F 2>nul`)
  } catch {}
}

await sleep(500)
const failed = results.filter((x) => !x.ok).length
console.log(`\n${failed === 0 ? GREEN + '全部通过' : RED + `${failed}/${results.length} 项失败`}${RESET}（${results.length} 项）`)
process.exit(failed === 0 ? 0 : 1)
