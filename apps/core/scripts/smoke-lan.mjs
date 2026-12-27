/**
 * P61 局域网互联无头冒烟：双内核实例（电脑 Hub + 手机 Client）同机回环
 *  1. 配对：开启互联 → 配对码 → UDP 发现 → 输入配对码 → 电脑确认 → 双方名册在线
 *  2. 安全：未带 token 的请求 401；错误配对码被拒
 *  3. 观看记录：电脑记录 → 手机自动同步；手机更新进度/删除 → 电脑自动同步
 *  4. 预缓存加速：电脑整集预缓存后，手机同 URL 起播分片全部来自局域网（源站分片命中 0）
 *  5. 自动辅助：电脑无任务时，手机起播触发电脑自动创建辅助任务
 *  6. 回退：电脑离线后，手机新任务回退本机源站正常播放
 *
 * 运行：node apps/core/scripts/smoke-lan.mjs
 */
import { spawn } from 'node:child_process'
import http from 'node:http'
import https from 'node:https'
import { existsSync, mkdtempSync, statSync } from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const coreRoot = path.resolve(here, '..')
const bin = [
  path.join(coreRoot, 'target/release/pf-core.exe'),
  path.join(coreRoot, 'target/debug/pf-core.exe')
]
  .filter((p) => existsSync(p))
  .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0]
if (!bin) throw new Error('未找到 pf-core.exe，请先执行 cargo build -p pf-core')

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
const dataRoot = mkdtempSync(path.join(os.tmpdir(), 'pf-lan-smoke-'))
const HOST_PORT = 47990
const DISC_PORT = 47991
const procs = new Map()
const sockets = new Set()

function startCore(dataDir) {
  const proc = spawn(bin, {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
    env: { ...process.env, LOCALAPPDATA: dataDir, PF_PROXY_ALLOW_PRIVATE: '1' }
  })
  proc.stderr.resume()
  procs.set(proc, new Promise((resolve) => proc.once('close', () => { procs.delete(proc); resolve() })))
  const portReady = new Promise((resolve, reject) => {
    let buf = ''
    const timer = setTimeout(() => reject(new Error('等待内核端口超时')), 15000)
    const onData = (d) => {
      buf += d.toString()
      const m = buf.match(/^PF_CORE_PORT=(\d+)\r?\n/m)
      const t = buf.match(/^PF_CORE_TOKEN=([0-9a-f]+)\r?\n/m)
      if (m && t) {
        clearTimeout(timer)
        proc.stdout.off('data', onData)
        resolve({ port: Number(m[1]), token: t[1] })
      }
    }
    proc.stdout.on('data', onData)
    proc.once('exit', (code) => { clearTimeout(timer); reject(new Error(`内核提前退出 code=${code}`)) })
  })
  return { proc, portReady }
}

async function stopCore(proc) {
  if (!proc) return
  const closed = procs.get(proc)
  if (!closed) return
  if (proc.exitCode === null && proc.signalCode === null) proc.kill()
  await closed
}

async function connectRpc({ port, token }) {
  const socket = net.connect(port, '127.0.0.1')
  sockets.add(socket)
  socket.once('close', () => sockets.delete(socket))
  await new Promise((resolve, reject) => { socket.once('connect', resolve); socket.once('error', reject) })
  socket.write('PF_AUTH ' + token + '\n')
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
      try { msg = JSON.parse(line) } catch { continue }
      if (msg.method) { notifications.push(msg); continue }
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
      const timer = setTimeout(() => { pending.delete(id); reject(new Error(`超时: ${method}`)) }, 30000)
      pending.set(id, { resolve, reject, timer })
      socket.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    })
  return { socket, request, notifications }
}

async function waitFor(fn, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs
  let last
  while (Date.now() < deadline) {
    try {
      const v = await fn()
      if (v) return v
      last = v
    } catch (e) { last = e }
    await sleep(200)
  }
  throw new Error(`等待超时: ${label} (last=${last instanceof Error ? last.message : JSON.stringify(last)})`)
}

const httpGet = (url) =>
  new Promise((resolve, reject) => {
    const req = http.get(url, { timeout: 15000 }, (res) => {
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => resolve({ status: res.statusCode, body: Buffer.concat(chunks) }))
    })
    req.on('timeout', () => req.destroy(new Error('http 超时')))
    req.on('error', reject)
  })

const httpsGetStatus = (url) =>
  new Promise((resolve, reject) => {
    const req = https.get(url, { rejectUnauthorized: false, timeout: 5000 }, (res) => {
      res.resume()
      res.on('end', () => resolve(res.statusCode))
    })
    req.on('timeout', () => req.destroy(new Error('https 超时')))
    req.on('error', reject)
  })

// 本地多路径 HLS 源站：/hlsN/master.m3u8 + /hlsN/media.m3u8 + /hlsN/segK.ts
function startOrigin() {
  const segHits = new Map()
  const paths = []
  const totalHits = () => [...segHits.values()].reduce((a, b) => a + b, 0)
  const hitsOf = (prefix) => segHits.get(prefix.replace(/^\//, '')) || 0
  const segs = Array.from({ length: 8 }, (_, i) => Buffer.alloc(64 * 1024, 0x41 + i))
  const server = http.createServer((req, res) => {
    const p = (req.url || '/').split('?')[0]
    paths.push(p)
    if (paths.length > 80) paths.shift()
    const m = p.match(/^\/(hls\d+)\/(.+)$/)
    if (!m) { res.writeHead(404); res.end('nf'); return }
    const [, prefix, file] = m
    if (file === 'master.m3u8') {
      res.writeHead(200, { 'content-type': 'application/vnd.apple.mpegurl' })
      res.end('#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-STREAM-INF:BANDWIDTH=800000\nmedia.m3u8\n')
      return
    }
    if (file === 'media.m3u8') {
      const lines = ['#EXTM3U', '#EXT-X-VERSION:3', '#EXT-X-TARGETDURATION:4', '#EXT-X-MEDIA-SEQUENCE:0']
      segs.forEach((_, i) => lines.push('#EXTINF:4.000000,', `seg${i}.ts`))
      lines.push('#EXT-X-ENDLIST', '')
      res.writeHead(200, { 'content-type': 'application/vnd.apple.mpegurl' })
      res.end(lines.join('\n'))
      return
    }
    const sm = file.match(/^seg(\d+)\.ts$/)
    if (sm) {
      segHits.set(prefix, (segHits.get(prefix) || 0) + 1)
      res.writeHead(200, { 'content-type': 'video/mp2t' })
      res.end(segs[Number(sm[1])])
      return
    }
    res.writeHead(404); res.end('nf')
  })
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => {
    resolve({ server, port: server.address().port, hitsOf, totalHits, paths, resetHits: () => segHits.clear() })
  }))
}

let hostProc, phoneProc, origin
try {
  origin = await startOrigin()
  const originBase = `http://127.0.0.1:${origin.port}`
  const url1 = `${originBase}/hls1/master.m3u8`
  const url2 = `${originBase}/hls2/master.m3u8`
  const url3 = `${originBase}/hls3/master.m3u8`

  // 两个独立内核：host 电脑端，phone 手机端（同为 Windows 进程，用角色/配置区分）
  const hostCore = startCore(path.join(dataRoot, 'host'))
  hostProc = hostCore.proc
  const host = await connectRpc(await hostCore.portReady)
  const phoneCore = startCore(path.join(dataRoot, 'phone'))
  phoneProc = phoneCore.proc
  const phone = await connectRpc(await phoneCore.portReady)
  const hr = host.request
  const pr = phone.request

  // ---------- 1. 默认不监听 / 开启互联 ----------
  const st0 = await hr('lan.status')
  check('默认不监听局域网端口', st0.hostEnabled === false && st0.hosting === false)
  await hr('lan.config.set', { hostEnabled: true, hostPort: HOST_PORT, discoveryPort: DISC_PORT })
  await pr('lan.config.set', { discoveryPort: DISC_PORT })
  const stHost = await hr('lan.status')
  check('电脑开启互联并监听', stHost.hosting === true && stHost.port === HOST_PORT, `port=${stHost.port}`)
  const started = await hr('lan.pair.start')
  check('生成 6 位配对码', /^\d{6}$/.test(started.code) && started.expiresAt > Date.now(), `code=${started.code}`)

  // 安全：无 token 请求被拒
  const unauth = await httpsGetStatus(`https://127.0.0.1:${HOST_PORT}/lan/v1/ping`)
  check('未授权请求返回 401', unauth === 401, `status=${unauth}`)

  // ---------- 2. UDP 发现（同机回环） ----------
  const disc = await pr('lan.discover', { timeoutMs: 1200 })
  const found = (disc.hosts || []).find((h) => h.hostId === stHost.deviceId)
  check('手机 UDP 发现电脑', !!found && found.certHex === stHost.certHex && found.tcpPort === HOST_PORT, found?.address)

  // 错误配对码被拒
  const badCode = started.code === '000000' ? '111111' : '000000'
  const badRes = await pr('lan.pair.connect', { host: '127.0.0.1', port: HOST_PORT, code: badCode, certHex: stHost.certHex }).then(
    () => ({ ok: true }),
    (e) => ({ ok: false, msg: e.message })
  )
  check('错误配对码被拒绝', badRes.ok === false, badRes.msg)

  // ---------- 3. 配对确认流程 ----------
  const connectRes = await pr('lan.pair.connect', {
    host: '127.0.0.1', port: HOST_PORT, code: started.code, certHex: stHost.certHex
  })
  check('手机发起配对请求', typeof connectRes.requestId === 'string' && connectRes.requestId.length > 8)
  const incoming = await waitFor(async () => {
    const s = await hr('lan.status')
    return s.pairing.incoming.find((r) => r.requestId === connectRes.requestId)
  }, 5000, '电脑收到配对请求')
  check('电脑收到待确认请求', incoming && incoming.requestId === connectRes.requestId, incoming.deviceName)
  await hr('lan.pair.approve', { requestId: connectRes.requestId, accept: true })

  const phonePaired = await waitFor(async () => {
    const s = await pr('lan.status')
    return s.peers.some((p) => p.role === 'host' && p.id === stHost.deviceId) && !s.sync.clientPending ? s : null
  }, 8000, '手机配对完成')
  const hostPaired = await waitFor(async () => {
    const s = await hr('lan.status')
    const p = s.peers.find((x) => x.role === 'client' && x.id === phonePaired.deviceId)
    return p && p.online ? s : null
  }, 8000, '电脑看到手机在线')
  check('双方名册建立且在线', hostPaired.peers.length === 1 && phonePaired.peers.length === 1)

  // ---------- 4. 观看记录双向自动同步 ----------
  await hr('catalog.history.record', {
    title: '局域网同步测试片', episodeName: '第1集', episodeUrl: 'https://cdn.example/1.m3u8',
    api: 'https://api.example', vodId: 'p61', groups: [], groupIndex: 0
  })
  const hostList0 = await hr('catalog.history.list', { limit: 20, offset: 0 })
  const hostItem = hostList0.items[0]
  await hr('catalog.history.progress', { key: hostItem.key, position: 123, duration: 1000 }).catch(() => {})
  check('电脑写入历史记录', hostItem?.title === '局域网同步测试片', `key=${hostItem?.key}`)
  const phoneSynced = await waitFor(async () => {
    const l = await pr('catalog.history.list', { limit: 20, offset: 0 })
    const it = l.items.find((x) => x.title === '局域网同步测试片')
    return it ? it : null
  }, 8000, '电脑历史同步到手机')
  check('电脑历史自动同步到手机', phoneSynced.title === '局域网同步测试片', `pos=${phoneSynced.positionSec}`)

  await pr('catalog.history.progress', { key: phoneSynced.key, position: 456, duration: 1000 })
  const hostAfterPhone = await waitFor(async () => {
    const l = await hr('catalog.history.list', { limit: 20, offset: 0 })
    const it = l.items.find((x) => x.title === '局域网同步测试片')
    return it && Math.round(it.positionSec) === 456 ? it : null
  }, 8000, '手机进度同步到电脑')
  check('手机进度自动同步到电脑', Math.round(hostAfterPhone.positionSec) === 456, `pos=${hostAfterPhone.positionSec}`)

  await pr('catalog.history.delete', { key: phoneSynced.key })
  const hostDeleted = await waitFor(async () => {
    const l = await hr('catalog.history.list', { limit: 20, offset: 0 })
    return l.items.some((x) => x.title === '局域网同步测试片') ? null : true
  }, 8000, '手机删除墓碑同步到电脑')
  check('删除墓碑同步生效（电脑端消失）', hostDeleted === true)

  // ---------- 5. 电脑预缓存 → 手机同 URL 取片走局域网 ----------
  const hostTaskRes = await hr('task.create', { url: url1, title: '预缓存加速测试', cacheMode: 'precache' })
  const hostTaskId = hostTaskRes.task.id
  const hostPrecached = await waitFor(async () => {
    const l = await hr('task.list')
    const t = l.tasks.find((x) => x.id === hostTaskId)
    return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
  }, 20000, '电脑整集预缓存完成')
  check('电脑整集预缓存完成', hostPrecached.segDone === hostPrecached.segTotal, `${hostPrecached.segDone}/${hostPrecached.segTotal}`)

  origin.resetHits()
  const phoneTaskRes = await pr('task.create', { url: url1, title: '手机端同片播放', cacheMode: 'stream' })
  const phoneTaskId = phoneTaskRes.task.id
  const phoneProgress = await waitFor(async () => {
    const l = await pr('task.list')
    const t = l.tasks.find((x) => x.id === phoneTaskId)
    return t && t.segDone >= 3 ? t : null
  }, 20000, '手机端分片推进')
  const phoneStatusAfter = await pr('lan.status')
  check(
    '手机分片来自电脑缓存（源站分片命中 0）',
    origin.hitsOf('/hls1') === 0 && phoneStatusAfter.cache.hits > 0,
    `originHits=${origin.hitsOf('/hls1')} peerHits=${phoneStatusAfter.cache.hits} done=${phoneProgress.segDone}`
  )
  // 手机代理 playlist 可正常获取（/seg 路由与 worker 都走引擎同一注入点）
  const pl = await httpGet(phoneTaskRes.task.playUrl)
  const segLine = pl.body.toString().split('\n').map((l) => l.trim()).find((l) => l.startsWith('/seg/'))
  check('手机代理 playlist 可正常获取', pl.status === 200 && !!segLine, segLine || 'no seg')

  // ---------- 6. 电脑无任务 → 自动辅助创建 ----------
  const phoneTask3 = await pr('task.create', { url: url3, title: '自动辅助测试', cacheMode: 'stream' })
  const hostAssist = await waitFor(async () => {
    const l = await hr('task.list')
    return l.tasks.find((x) => x.url === url3) || null
  }, 20000, '电脑自动创建辅助任务')
  check('手机起播触发电脑自动辅助任务', !!hostAssist && hostAssist.url === url3, `hostTask=${hostAssist?.id}`)
  await pr('task.delete', { taskId: phoneTask3.task.id }).catch(() => {})

  // ---------- 7. 电脑离线回退源站 ----------
  await stopCore(hostProc)
  hostProc = null
  await sleep(600)
  const phoneTask2 = await pr('task.create', { url: url2, title: '电脑离线回退测试', cacheMode: 'stream' })
  const phoneFallback = await waitFor(async () => {
    const l = await pr('task.list')
    const t = l.tasks.find((x) => x.id === phoneTask2.task.id)
    return t && t.segDone >= 2 ? t : null
  }, 20000, '电脑离线后手机回退源站')
  check(
    '电脑离线后手机回退本机源站',
    !!phoneFallback && origin.hitsOf('/hls2') > 0,
    `originHits=${origin.hitsOf('/hls2')} status=${phoneFallback?.status} done=${phoneFallback?.segDone} paths=${origin.paths.filter((x) => x.includes('/hls2')).slice(-4).join(',')}`
  )
} catch (e) {
  console.error(`${RED}冒烟异常:${RESET}`, e)
  results.push({ name: 'unexpected error', ok: false })
} finally {
  for (const p of sockets) p.destroy()
  await stopCore(hostProc)
  await stopCore(phoneProc)
  if (origin?.server) origin.server.close()
  const failed = results.filter((r) => !r.ok)
  console.log(`\n${results.length - failed.length}/${results.length} 项通过`)
  if (failed.length) {
    console.log(`${RED}失败项：${RESET}${failed.map((f) => f.name).join('；')}`)
    process.exitCode = 1
  }
}
