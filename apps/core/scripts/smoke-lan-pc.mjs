/**
 * P62 局域网 PC 双角色冒烟：双内核实例（PC-A Hub / PC-B Hub+Client）同机回环
 *  1. 能力与配对：发现过滤自身（可选发现端口）→ 配对确认 → canPull / canServe 派生
 *  2. 缓存加速：A 整集预缓存 → B 同 URL 取片源站命中 0，两端统计（客户端/供片）
 *  3. 自动辅助：A 无任务时 B 起播触发 A 自动创建辅助任务并按播放头预热
 *  4. 双向配对：A 再向 B 配对一次 → 双方 canPull+canServe，授权/证书/地址保留，反向取片
 *  5. 负缓存：对端有会话未缓存时 B 后台预取回退源站且无每片 3s 停顿
 *  6. 历史同步：PC↔PC 记录/进度/删除墓碑自动同步
 *  7. 离线回退：A 关闭后 B 回退源站、onlinePeer 清空
 *
 * 运行：node apps/core/scripts/smoke-lan-pc.mjs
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
if (!bin) throw new Error('未找到 pf-core.exe，请先执行 cargo build --release -p pf-core')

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
const dataRoot = mkdtempSync(path.join(os.tmpdir(), 'pf-lan-pc-smoke-'))
const HOST_A = 47980
const DISC_A = 47981
const HOST_B = 47982
const DISC_B = 47983
const HOST_C = 47984
const DISC_C = 47985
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
    await sleep(150)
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

// 本地多路径 HLS 源站：/hlsN/master.m3u8 + /hlsN/media.m3u8 + /hlsN/segK.ts
function startOrigin() {
  const segHits = new Map()
  const paths = []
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
    resolve({ server, port: server.address().port, hitsOf, paths, resetHits: () => segHits.clear() })
  }))
}

let aProc, bProc, cProc, origin
try {
  origin = await startOrigin()
  const originBase = `http://127.0.0.1:${origin.port}`
  const url1 = `${originBase}/hls1/master.m3u8`
  const url2 = `${originBase}/hls2/master.m3u8`
  const url3 = `${originBase}/hls3/master.m3u8`
  const url4 = `${originBase}/hls4/master.m3u8`
  const url5 = `${originBase}/hls5/master.m3u8`
  const url6 = `${originBase}/hls6/master.m3u8`
  const url7 = `${originBase}/hls7/master.m3u8`

  const aCore = startCore(path.join(dataRoot, 'pc-a'))
  aProc = aCore.proc
  const A = await connectRpc(await aCore.portReady)
  const bCore = startCore(path.join(dataRoot, 'pc-b'))
  bProc = bCore.proc
  const B = await connectRpc(await bCore.portReady)
  const ar = A.request
  const br = B.request

  // ---------- 1. 默认不监听 / 开启本机互联 / 发现过滤自身 ----------
  const stA0 = await ar('lan.status')
  check('PC-A 默认不监听局域网端口', stA0.hostEnabled === false && stA0.hosting === false)
  await ar('lan.config.set', { hostEnabled: true, hostPort: HOST_A, discoveryPort: DISC_A })
  await br('lan.config.set', { discoveryPort: DISC_B })
  const stA = await ar('lan.status')
  const stB0 = await br('lan.status')
  check('PC-A 开启本机互联并监听', stA.hosting === true && stA.port === HOST_A, `port=${stA.port}`)

  const selfDisc = await ar('lan.discover', { timeoutMs: 1000, port: DISC_A })
  check(
    '发现结果过滤本机自身（deviceId）',
    !(selfDisc.hosts || []).some((h) => h.hostId === stA.deviceId),
    `hosts=${(selfDisc.hosts || []).length}`
  )
  const discA = await br('lan.discover', { timeoutMs: 1200, port: DISC_A })
  const foundA = (discA.hosts || []).find((h) => h.hostId === stA.deviceId)
  check(
    'PC-B 发现 PC-A（可选发现端口）且不含自身',
    !!foundA && foundA.certHex === stA.certHex && foundA.tcpPort === HOST_A &&
      !(discA.hosts || []).some((h) => h.hostId === stB0.deviceId),
    foundA?.address
  )

  // ---------- 2. 配对与能力派生 ----------
  const startedA = await ar('lan.pair.start')
  check('PC-A 生成 6 位配对码', /^\d{6}$/.test(startedA.code) && startedA.expiresAt > Date.now(), `code=${startedA.code}`)
  const conn1 = await br('lan.pair.connect', {
    host: '127.0.0.1', port: HOST_A, code: startedA.code, certHex: stA.certHex
  })
  const incA = await waitFor(async () => {
    const s = await ar('lan.status')
    return s.pairing.incoming.find((r) => r.requestId === conn1.requestId) || null
  }, 5000, 'PC-A 收到待确认请求')
  check('PC-A 收到 PC-B 的待确认请求', !!incA && incA.platform === 'windows', incA?.deviceName)
  await ar('lan.pair.approve', { requestId: conn1.requestId, accept: true })

  const bPaired = await waitFor(async () => {
    const s = await br('lan.status')
    const p = s.peers.find((x) => x.id === stA.deviceId)
    return p && !s.sync.clientPending ? s : null
  }, 8000, 'PC-B 配对完成')
  const aPaired = await waitFor(async () => {
    const s = await ar('lan.status')
    const p = s.peers.find((x) => x.id === bPaired.deviceId && x.online)
    return p ? s : null
  }, 8000, 'PC-A 看到 PC-B 在线')
  const bPeerA = bPaired.peers.find((x) => x.id === stA.deviceId)
  const aPeerB = aPaired.peers.find((x) => x.id === bPaired.deviceId)
  check(
    'PC-B 侧 A：可作为加速源（canPull=true, canServe=false）',
    bPeerA.canPull === true && bPeerA.canServe === false,
    `canPull=${bPeerA.canPull} canServe=${bPeerA.canServe}`
  )
  check(
    'PC-A 侧 B：可使用本机缓存（canServe=true, canPull=false）',
    aPeerB.canServe === true && aPeerB.canPull === false,
    `canPull=${aPeerB.canPull} canServe=${aPeerB.canServe}`
  )

  // ---------- 3. PC↔PC 观看记录自动同步 ----------
  await ar('catalog.history.record', {
    title: 'PC间同步测试片', episodeName: '第1集', episodeUrl: 'https://cdn.example/pc.m3u8',
    api: 'https://api.example', vodId: 'p62', groups: [], groupIndex: 0
  })
  const aList0 = await ar('catalog.history.list', { limit: 20, offset: 0 })
  const aItem = aList0.items.find((x) => x.title === 'PC间同步测试片')
  check('PC-A 写入历史记录', !!aItem, `key=${aItem?.key}`)
  const bSynced = await waitFor(async () => {
    const l = await br('catalog.history.list', { limit: 20, offset: 0 })
    return l.items.find((x) => x.title === 'PC间同步测试片') || null
  }, 8000, 'PC-A 历史同步到 PC-B')
  check('PC-A 历史自动同步到 PC-B', bSynced.title === 'PC间同步测试片', `pos=${bSynced.positionSec}`)

  await br('catalog.history.progress', { key: bSynced.key, position: 456, duration: 1000 })
  const aAfterB = await waitFor(async () => {
    const l = await ar('catalog.history.list', { limit: 20, offset: 0 })
    const it = l.items.find((x) => x.title === 'PC间同步测试片')
    return it && Math.round(it.positionSec) === 456 ? it : null
  }, 8000, 'PC-B 进度同步到 PC-A')
  check('PC-B 进度自动同步到 PC-A', Math.round(aAfterB.positionSec) === 456, `pos=${aAfterB.positionSec}`)

  await br('catalog.history.delete', { key: bSynced.key })
  const aDeleted = await waitFor(async () => {
    const l = await ar('catalog.history.list', { limit: 20, offset: 0 })
    return l.items.some((x) => x.title === 'PC间同步测试片') ? null : true
  }, 8000, 'PC-B 删除墓碑同步到 PC-A')
  check('删除墓碑同步生效（PC-A 端消失）', aDeleted === true)

  // ---------- 4. PC-A 预缓存 → PC-B 同 URL 取片走局域网 ----------
  const aTask1 = await ar('task.create', { url: url1, title: 'A-预缓存加速源', cacheMode: 'precache' })
  const aPre = await waitFor(async () => {
    const l = await ar('task.list')
    const t = l.tasks.find((x) => x.id === aTask1.task.id)
    return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
  }, 20000, 'PC-A 整集预缓存完成')
  check('PC-A 整集预缓存完成', aPre.segDone === aPre.segTotal, `${aPre.segDone}/${aPre.segTotal}`)

  origin.resetHits()
  const bTask1 = await br('task.create', { url: url1, title: 'B-同片播放', cacheMode: 'stream' })
  const bProg1 = await waitFor(async () => {
    const l = await br('task.list')
    const t = l.tasks.find((x) => x.id === bTask1.task.id)
    return t && t.segDone >= 3 ? t : null
  }, 20000, 'PC-B 分片推进')
  const bStatusAfter = await br('lan.status')
  const aStatusAfter = await ar('lan.status')
  check(
    'PC-B 分片来自 PC-A 缓存（源站分片命中 0）',
    origin.hitsOf('/hls1') === 0 && bStatusAfter.cache.hits > 0 && bStatusAfter.cache.bytesSaved > 0,
    `originHits=${origin.hitsOf('/hls1')} peerHits=${bStatusAfter.cache.hits} saved=${bStatusAfter.cache.bytesSaved} done=${bProg1.segDone}`
  )
  const serveA = aStatusAfter.cache.serve || { hits: 0, bytes: 0 }
  const bSession = aStatusAfter.cache.sessions.find((s) => s.deviceId === bStatusAfter.deviceId)
  check(
    'PC-A 供片统计累计（serve 总量 + 会话 servedHits/Bytes）',
    serveA.hits > 0 && serveA.bytes > 0 &&
      !!bSession && (bSession.servedHits || 0) > 0 && (bSession.servedBytes || 0) > 0,
    `serve=${serveA.hits}/${serveA.bytes} session=${bSession?.servedHits ?? 0}/${bSession?.servedBytes ?? 0}`
  )
  const pl = await httpGet(bTask1.task.playUrl)
  const segLine = pl.body.toString().split('\n').map((l) => l.trim()).find((l) => l.startsWith('/seg/'))
  check('PC-B 代理 playlist 可正常获取', pl.status === 200 && !!segLine, segLine || 'no seg')

  // ---------- 4b. online 模式（无 worker）纯代理取片也推送 ProxyStats ----------
  const url8 = `${originBase}/hls8/master.m3u8`
  const aTask8 = await ar('task.create', { url: url8, title: 'A-online源', cacheMode: 'precache' })
  await waitFor(async () => {
    const l = await ar('task.list')
    const t = l.tasks.find((x) => x.id === aTask8.task.id)
    return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
  }, 20000, 'PC-A 预缓存 hls8')
  const bHitsBeforeOnline = (await br('lan.status')).cache.hits
  const bTask8 = await br('task.create', { url: url8, title: 'B-online代理', cacheMode: 'online' })
  const pl8 = await httpGet(bTask8.task.playUrl)
  const seg8 = pl8.body.toString().split('\n').map((l) => l.trim()).find((l) => l.startsWith('/seg/'))
  const proxyOrigin = new URL(bTask8.task.playUrl).origin
  const seg8Res = seg8 ? await httpGet(proxyOrigin + seg8) : { status: 0, body: Buffer.alloc(0) }
  const onlineEvent = await waitFor(async () => {
    return B.notifications.find(
      (n) =>
        n.method === 'proxy.stats' &&
        n.params?.taskId === bTask8.task.id &&
        (n.params?.stats?.peerHits || 0) > 0 &&
        (n.params?.stats?.peerBytes || 0) > 0
    ) || null
  }, 4000, 'online 任务代理取片推送 proxy.stats（peerHits>0）').catch(() => null)
  const bStatusOnline = await br('lan.status')
  check(
    'online 任务纯代理取片命中对端并推送 ProxyStats（无 worker 也能刷新调试抽屉）',
    seg8Res.status === 200 && seg8Res.body.length > 0 && !!onlineEvent &&
      bStatusOnline.cache.hits > bHitsBeforeOnline,
    `seg=${seg8Res.status}/${seg8Res.body.length} eventPeerHits=${onlineEvent?.params?.stats?.peerHits ?? 0} cacheHits=${bHitsBeforeOnline}->${bStatusOnline.cache.hits}`
  )

  // ---------- 5. PC-A 无任务 → 自动辅助创建并预热 ----------
  const bTask3 = await br('task.create', { url: url3, title: '自动辅助测试', cacheMode: 'stream' })
  const aAssist = await waitFor(async () => {
    const l = await ar('task.list')
    const t = l.tasks.find((x) => x.url === url3)
    return t && t.segDone >= 1 ? t : null
  }, 25000, 'PC-A 自动创建辅助任务并预热')
  check(
    'PC-B 起播触发 PC-A 自动辅助任务并按播放头预热',
    !!aAssist && aAssist.url === url3 && aAssist.segDone >= 1,
    `task=${aAssist?.id} done=${aAssist?.segDone}/${aAssist?.segTotal}`
  )
  await br('task.delete', { taskId: bTask3.task.id }).catch(() => {})

  // ---------- 6. 双向配对：A 也向 B 配对一次 ----------
  // 先给 A 侧授权一个非默认值，验证反向配对不会重置主机侧权限
  await ar('lan.peer.update', {
    peerId: bPaired.deviceId,
    permissions: { syncHistory: false, useCache: true }
  })
  await br('lan.config.set', { hostEnabled: true, hostPort: HOST_B, discoveryPort: DISC_B })
  const bHosting = await br('lan.status')
  check('PC-B 开启本机互联（双角色）', bHosting.hosting === true && bHosting.port === HOST_B, `port=${bHosting.port}`)
  const startedB = await br('lan.pair.start')
  const discB = await ar('lan.discover', { timeoutMs: 1200, port: DISC_B })
  const foundB = (discB.hosts || []).find((h) => h.hostId === bHosting.deviceId)
  check(
    'PC-A 发现 PC-B（指定发现端口）',
    !!foundB && foundB.certHex === bHosting.certHex && foundB.tcpPort === HOST_B,
    foundB?.address
  )
  const conn2 = await ar('lan.pair.connect', {
    host: '127.0.0.1', port: HOST_B, code: startedB.code, certHex: bHosting.certHex
  })
  const incB = await waitFor(async () => {
    const s = await br('lan.status')
    return s.pairing.incoming.find((r) => r.requestId === conn2.requestId) || null
  }, 5000, 'PC-B 收到 PC-A 的待确认请求')
  check('PC-B 收到来自 PC-A 的待确认请求', !!incB && incB.platform === 'windows', incB?.deviceName)
  await br('lan.pair.approve', { requestId: conn2.requestId, accept: true })

  const bothA = await waitFor(async () => {
    const s = await ar('lan.status')
    const p = s.peers.find((x) => x.id === bHosting.deviceId)
    return p && p.canPull && p.canServe && !s.sync.clientPending ? s : null
  }, 8000, 'PC-A 双向配对完成')
  const bothB = await waitFor(async () => {
    const s = await br('lan.status')
    const p = s.peers.find((x) => x.id === stA.deviceId)
    return p && p.canPull && p.canServe ? s : null
  }, 8000, 'PC-B 双向配对完成')
  const aPB = bothA.peers.find((x) => x.id === bHosting.deviceId)
  const bPA = bothB.peers.find((x) => x.id === stA.deviceId)
  check('双向配对后双方均具备 canPull + canServe', aPB.canPull && aPB.canServe && bPA.canPull && bPA.canServe)
  check(
    '双向配对保留主机侧授权（A 侧权限未被重置）且证书未丢',
    aPB.permissions.syncHistory === false && aPB.permissions.useCache === true &&
      aPB.certFp === bHosting.fingerprint && bPA.certFp === stA.fingerprint,
    `A.perms=${JSON.stringify(aPB.permissions)} A.certFp=${(aPB.certFp || '').slice(0, 8)} B.certFp=${(bPA.certFp || '').slice(0, 8)}`
  )
  check(
    '双向配对证书与地址合并（A 侧新地址置前、B 侧保留带端口地址）',
    aPB.addresses.includes(`127.0.0.1:${HOST_B}`) && aPB.addresses.includes('127.0.0.1') &&
      bPA.addresses.includes(`127.0.0.1:${HOST_A}`) && bPA.addresses.includes('127.0.0.1'),
    `A->B ${JSON.stringify(aPB.addresses)} B->A ${JSON.stringify(bPA.addresses)}`
  )

  // 反向取片：B 预缓存 → A 从 B 取片
  const bTask5 = await br('task.create', { url: url5, title: 'B-双向供片源', cacheMode: 'precache' })
  const bPre5 = await waitFor(async () => {
    const l = await br('task.list')
    const t = l.tasks.find((x) => x.id === bTask5.task.id)
    return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
  }, 20000, 'PC-B 整集预缓存完成')
  check('PC-B 整集预缓存完成', bPre5.segDone === bPre5.segTotal, `${bPre5.segDone}/${bPre5.segTotal}`)
  origin.resetHits()
  const bServeBefore = (await br('lan.status')).cache.serve || { hits: 0, bytes: 0 }
  const aTask5 = await ar('task.create', { url: url5, title: 'A-从B取片', cacheMode: 'stream' })
  const aProg5 = await waitFor(async () => {
    const l = await ar('task.list')
    const t = l.tasks.find((x) => x.id === aTask5.task.id)
    return t && t.segDone >= 3 ? t : null
  }, 20000, 'PC-A 从 PC-B 取片推进')
  const aSt5 = await ar('lan.status')
  const bSt5 = await br('lan.status')
  const bServeAfter = bSt5.cache.serve || { hits: 0, bytes: 0 }
  const aSession = bSt5.cache.sessions.find((s) => s.deviceId === aSt5.deviceId)
  check(
    '双向后 PC-A 可从 PC-B 缓存取片（反向加速）',
    origin.hitsOf('/hls5') === 0 && aSt5.cache.hits > 0,
    `originHits=${origin.hitsOf('/hls5')} A.peerHits=${aSt5.cache.hits} done=${aProg5.segDone}`
  )
  check(
    'PC-B 供片统计包含 PC-A 会话',
    bServeAfter.hits > 0 && !!aSession && (aSession.servedHits || 0) > 0 && (aSession.servedBytes || 0) > 0,
    `serve=${bServeAfter.hits}（前 ${bServeBefore.hits}） session=${aSession?.servedHits ?? 0}/${aSession?.servedBytes ?? 0}`
  )

  // ---------- 7. 负缓存：对端有会话但未缓存，预取无每片 3s 停顿 ----------
  const aTask4 = await ar('task.create', { url: url4, title: 'A-在线未缓存任务', cacheMode: 'online' })
  const aTask4Row = await waitFor(async () => {
    const l = await ar('task.list')
    const t = l.tasks.find((x) => x.id === aTask4.task.id)
    return t && t.status === 'ready' ? t : null
  }, 15000, 'PC-A 在线任务就绪')
  check('PC-A 在线任务就绪且未预缓存', (aTask4Row.segDone || 0) === 0, `done=${aTask4Row.segDone}/${aTask4Row.segTotal}`)
  origin.resetHits()
  const t0 = Date.now()
  const bTask4 = await br('task.create', { url: url4, title: 'B-负缓存测试', cacheMode: 'stream' })
  const bProg4 = await waitFor(async () => {
    const l = await br('task.list')
    const t = l.tasks.find((x) => x.id === bTask4.task.id)
    return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
  }, 15000, 'PC-B 负缓存任务推进完成')
  const elapsed4 = Date.now() - t0
  const aServe4 = (await ar('lan.status')).cache.serve || { hits: 0, bytes: 0 }
  check(
    '对端有会话未缓存：回退源站完成且无每片 3s 停顿',
    origin.hitsOf('/hls4') > 0 && elapsed4 < 5500,
    `elapsed=${elapsed4}ms originHits=${origin.hitsOf('/hls4')} done=${bProg4.segDone}/${bProg4.segTotal} A.serve=${aServe4.hits}`
  )

  // ---------- 8. 多来源调度：按实测延迟择优 / 主来源离线自动切换 / 延迟统计 ----------
  const cCore = startCore(path.join(dataRoot, 'pc-c'))
  cProc = cCore.proc
  const C = await connectRpc(await cCore.portReady)
  const cr = C.request
  await cr('lan.config.set', { hostEnabled: true, hostPort: HOST_C, discoveryPort: DISC_C })
  const stC = await waitFor(async () => {
    const s = await cr('lan.status')
    return s.hosting ? s : null
  }, 8000, 'PC-C 监听就绪')
  const startedC = await cr('lan.pair.start')
  const conn3 = await br('lan.pair.connect', {
    host: '127.0.0.1', port: HOST_C, code: startedC.code, certHex: stC.certHex
  })
  await waitFor(async () => {
    const s = await cr('lan.status')
    return s.pairing.incoming.find((r) => r.requestId === conn3.requestId) || null
  }, 5000, 'PC-C 收到 PC-B 的待确认请求')
  await cr('lan.pair.approve', { requestId: conn3.requestId, accept: true })
  const bWithC = await waitFor(async () => {
    const s = await br('lan.status')
    const pc = s.peers.find((x) => x.id === stC.deviceId)
    return pc && pc.canPull && pc.online ? s : null
  }, 8000, 'PC-B 关联 PC-C 并上线')
  const bSources = bWithC.peers.filter((p) => p.canPull)
  check(
    'PC-B 同时关联两个加速来源（A + C），内核给出当前生效来源',
    bSources.length === 2 && bWithC.sync.activePeerId === stA.deviceId,
    `sources=${bSources.length} active=${(bWithC.sync.activePeerId || '').slice(0, 8)}`
  )

  const precacheAndWait = async (request, url, title) => {
    const r = await request('task.create', { url, title, cacheMode: 'precache' })
    return waitFor(async () => {
      const l = await request('task.list')
      const t = l.tasks.find((x) => x.id === r.task.id)
      return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
    }, 20000, title)
  }
  // A 与 B 已双向配对：先关闭 A 的客户端取片，避免 A 预缓存时触发 B 的自动辅助任务，
  // 保证下面 B 的 url6/url7 任务必须真实从多来源取片
  await ar('lan.config.set', { autoCacheAccel: false })
  await precacheAndWait(ar, url6, 'PC-A 预缓存 hls6')
  await precacheAndWait(cr, url6, 'PC-C 预缓存 hls6')
  await precacheAndWait(cr, url7, 'PC-C 预缓存 hls7')

  // 8a. 两个在线来源都有该片：按实测延迟选优 → 已曾命中的 PC-A 优先
  origin.resetHits()
  const aServe6Before = ((await ar('lan.status')).cache.serve || { hits: 0 }).hits
  const cServe6Before = ((await cr('lan.status')).cache.serve || { hits: 0 }).hits
  const bTask6 = await br('task.create', { url: url6, title: 'B-多来源择优', cacheMode: 'stream' })
  const bProg6 = await waitFor(async () => {
    const l = await br('task.list')
    const t = l.tasks.find((x) => x.id === bTask6.task.id)
    return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
  }, 20000, 'PC-B 多来源择优任务完成')
  const aSt6 = await ar('lan.status')
  const cSt6 = await cr('lan.status')
  const bSt6 = await br('lan.status')
  const aServe6After = (aSt6.cache.serve || { hits: 0 }).hits
  const cServe6After = (cSt6.cache.serve || { hits: 0 }).hits
  check(
    '多来源按实测延迟择优：PC-B 优先走已测得延迟的 PC-A（PC-C 未被使用）',
    bProg6.segDone === bProg6.segTotal && origin.hitsOf('/hls6') === 0 &&
      aServe6After > aServe6Before && cServe6After === cServe6Before &&
      bSt6.sync.activePeerId === stA.deviceId,
    `origin=${origin.hitsOf('/hls6')} A.serve=${aServe6Before}->${aServe6After} C.serve=${cServe6Before}->${cServe6After} active=${(bSt6.sync.activePeerId || '').slice(0, 8)}`
  )
  const bPeerA6 = bSt6.peers.find((p) => p.id === stA.deviceId)
  check(
    '延迟统计：全局 PeerStats 与来源行均记录 avgLatencyMs / lastLatencyMs',
    (bSt6.cache.avgLatencyMs || 0) > 0 && (bSt6.cache.lastLatencyMs || 0) > 0 &&
      (bPeerA6?.avgLatencyMs || 0) > 0 && (bPeerA6?.lastLatencyMs || 0) > 0,
    `global=${bSt6.cache.avgLatencyMs}/${bSt6.cache.lastLatencyMs}ms peerA=${bPeerA6?.avgLatencyMs}/${bPeerA6?.lastLatencyMs}ms`
  )

  // 8b. 主来源 PC-A 离线：按 peer 熔断/失联只影响 A，自动切换 PC-C 且源站 0 命中
  await stopCore(aProc)
  aProc = null
  await sleep(500)
  origin.resetHits()
  const cServe7Before = ((await cr('lan.status')).cache.serve || { hits: 0 }).hits
  const bHitsBefore7 = ((await br('lan.status')).cache.hits || 0)
  const bTask7 = await br('task.create', { url: url7, title: 'B-多来源故障切换', cacheMode: 'stream' })
  const bProg7 = await waitFor(async () => {
    const l = await br('task.list')
    const t = l.tasks.find((x) => x.id === bTask7.task.id)
    return t && t.segTotal > 0 && t.segDone >= t.segTotal ? t : null
  }, 20000, 'PC-B 主来源离线后切换备用来源')
  const cSt7 = await cr('lan.status')
  const bSt7 = await br('lan.status')
  const cServe7After = (cSt7.cache.serve || { hits: 0 }).hits
  const bPeerC7 = bSt7.peers.find((p) => p.id === stC.deviceId)
  const bPeerA7 = bSt7.peers.find((p) => p.id === stA.deviceId)
  check(
    '主来源 PC-A 离线后自动切换 PC-C（源站 0 命中、按 peer 熔断不互相影响）',
    bProg7.segDone === bProg7.segTotal && origin.hitsOf('/hls7') === 0 &&
      cServe7After > cServe7Before && bSt7.cache.hits > bHitsBefore7 &&
      bSt7.sync.activePeerId === stC.deviceId &&
      (bPeerC7?.avgLatencyMs || 0) > 0 && bPeerA7?.online === false,
    `origin=${origin.hitsOf('/hls7')} C.serve=${cServe7Before}->${cServe7After} active=${(bSt7.sync.activePeerId || '').slice(0, 8)} peerC.lat=${bPeerC7?.avgLatencyMs}/${bPeerC7?.lastLatencyMs}ms A.online=${bPeerA7?.online}`
  )
  check(
    '切换后延迟统计来自新来源（平均/最近延迟均更新）',
    (bSt7.cache.avgLatencyMs || 0) > 0 && (bSt7.cache.lastLatencyMs || 0) > 0,
    `global=${bSt7.cache.avgLatencyMs}/${bSt7.cache.lastLatencyMs}ms`
  )

  // ---------- 9. 来源均未命中 → 回退本机源站；全部离线后 onlinePeer / activePeerId 清空 ----------
  const bTask2 = await br('task.create', { url: url2, title: 'A离线回退测试', cacheMode: 'stream' })
  const bFallback = await waitFor(async () => {
    const l = await br('task.list')
    const t = l.tasks.find((x) => x.id === bTask2.task.id)
    return t && t.segDone >= 2 ? t : null
  }, 20000, '来源未命中后 PC-B 回退源站')
  check(
    '在线来源未命中该片时回退本机源站（PC-A 离线、PC-C 无该任务）',
    !!bFallback && origin.hitsOf('/hls2') > 0,
    `originHits=${origin.hitsOf('/hls2')} status=${bFallback?.status} done=${bFallback?.segDone}`
  )
  await stopCore(cProc)
  cProc = null
  const bOffline = await waitFor(async () => {
    const s = await br('lan.status')
    return s.sync.onlinePeer == null && s.sync.activePeerId == null ? s : null
  }, 10000, 'PC-B 全部来源离线后 onlinePeer/activePeerId 清空').catch(() => null)
  check(
    '全部来源（PC-A / PC-C）离线后 onlinePeer 与 activePeerId 清空',
    bOffline !== null,
    `onlinePeer=${bOffline ? 'null' : '未清空'} activePeerId=${bOffline ? 'null' : '未清空'}`
  )
} catch (e) {
  console.error(`${RED}冒烟异常:${RESET}`, e)
  results.push({ name: 'unexpected error', ok: false })
} finally {
  for (const p of sockets) p.destroy()
  await stopCore(aProc)
  await stopCore(bProc)
  await stopCore(cProc)
  if (origin?.server) origin.server.close()
  const failed = results.filter((r) => !r.ok)
  console.log(`\n${results.length - failed.length}/${results.length} 项通过`)
  if (failed.length) {
    console.log(`${RED}失败项：${RESET}${failed.map((f) => f.name).join('；')}`)
    process.exitCode = 1
  }
}
