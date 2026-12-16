/**
 * 解析 / 网盘 / 磁力 三类功能「边界校验」补充冒烟
 *
 * 与既有冒烟的分工：
 *  - smoke-p10.mjs     主链路（预置接口 / JSON / HTML / 播放页 / 关停 / 起播）
 *  - smoke-netdisk.mjs 主链路（账号 / 分页 / shim / 过期换链 / 加入任务 / 续期）
 *  - smoke-p12.mjs     主链路（做种 → 下载 → 选片 → Range → 重启 → 删除）
 * 本脚本只补「参数校验、异常返回、协议细节、缓存失效、换集」等边界，全部本地假源：
 *  A 解析：参数错误 / 更新接口 / 8MB 上限 / 404 / 空响应 / 非播放页 / CSP 禁嵌 /
 *          候选去重截断 / 临时接口 / 直链缓存命中与删除失效 / 输入归一
 *  B 网盘：授权参数校验 / pageSize 夹取 / 非法游标 / owner 缺失 / shim 密钥与 owner 校验 /
 *          未知文件 502 / HEAD / 后缀 Range / 续期失败标记 expired / 分享文本混排与边界
 *  C 磁力：链接归一错误 / 裸 hash 与 base32 / 文件列表与选集校验 / 换集后可播 /
 *          onlyFile 显式选片 / /bt 的 HEAD·后缀 Range·越界 416·多区间 / 幂等删除
 *
 * 运行：node apps/core/scripts/smoke-verify3.mjs
 * 前置：cargo build --release -p pf-core -p pf-magnet
 */
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const coreRoot = path.resolve(here, '..')
const binCandidates = [
  path.join(coreRoot, 'target/release/pf-core.exe'),
  path.join(coreRoot, 'target/debug/pf-core.exe')
]
const seedBinCandidates = [
  path.join(coreRoot, 'target/release/pf-bt-seed.exe'),
  path.join(coreRoot, 'target/debug/pf-bt-seed.exe')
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
const sha256 = (b) => createHash('sha256').update(b).digest('hex')

/** 期望抛错：返回错误文案（成功则返回空串） */
async function expectError(fn) {
  try {
    await fn()
    return ''
  } catch (e) {
    return e.message || String(e)
  }
}

/** 原生 HTTP 请求（支持 HEAD / Range，避免 fetch 对 416 等细节的包装差异） */
function httpReq(url, { method = 'GET', headers = {} } = {}) {
  return new Promise((resolve, reject) => {
    const u = new URL(url)
    const req = http.request(
      { hostname: u.hostname, port: u.port, path: `${u.pathname}${u.search}`, method, headers },
      (res) => {
        const chunks = []
        res.on('data', (c) => chunks.push(c))
        res.on('end', () =>
          resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) })
        )
      }
    )
    req.on('error', reject)
    req.setTimeout(30000, () => req.destroy(new Error('HTTP 超时')))
    req.end()
  })
}

// ============================== 内核 RPC ==============================

let rpcToken = ''
function startCore(envOverride = {}) {
  const bin = binCandidates.find((p) => fs.existsSync(p))
  if (!bin) throw new Error('未找到 pf-core.exe，请先执行: pnpm core:build')
  const proc = spawn(bin, {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
    env: { ...process.env, ...envOverride, PF_PROXY_ALLOW_PRIVATE: '1' }
  })
  const portsReady = new Promise((resolve, reject) => {
    let buf = ''
    const timer = setTimeout(() => reject(new Error('等待端口发现超时')), 25000)
    const onData = (d) => {
      buf += d.toString()
      const core = buf.match(/PF_CORE_PORT=(\d+)/)
      const proxy = buf.match(/PF_PROXY_PORT=(\d+)/)
      const t = buf.match(/PF_CORE_TOKEN=([0-9a-f]+)/)
      if (t) rpcToken = t[1]
      if (core && proxy) {
        clearTimeout(timer)
        proc.stdout.off('data', onData)
        resolve({ core: Number(core[1]), proxy: Number(proxy[1]) })
      }
    }
    proc.stdout.on('data', onData)
    proc.on('exit', (code) => {
      clearTimeout(timer)
      reject(new Error(`内核提前退出 code=${code}`))
    })
  })
  return { proc, portsReady }
}

function connectRpc(port) {
  const socket = net.connect(port, '127.0.0.1')
  socket.write('PF_AUTH ' + rpcToken + '\n')
  let buf = ''
  let nextId = 1
  const pending = new Map()
  socket.setEncoding('utf8')
  socket.on('error', () => {})
  socket.on('data', (chunk) => {
    buf += chunk
    let idx
    while ((idx = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, idx).trim()
      buf = buf.slice(idx + 1)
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
      }, 90000)
      pending.set(id, { resolve, reject, timer })
      socket.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    })
  return { socket, request }
}

// ============================== A 解析假源 ==============================

function startParseOrigin() {
  const state = { json: 0, html: 0, big: 0, dead: 0 }
  const server = http.createServer((req, res) => {
    const u = new URL(req.url ?? '/', 'http://127.0.0.1')
    const port = server.address().port
    const base = `http://127.0.0.1:${port}`

    if (u.pathname === '/json-array') {
      state.json++
      res.writeHead(200, { 'Content-Type': 'application/json; charset=utf-8' })
      res.end(
        JSON.stringify({
          code: 200,
          data: {
            list: [
              { url: `${base}/media/a.m3u8?x=1` },
              { url: `${base}/pic.jpg` },
              { play_url: `${base}/media/b.mp4` }
            ],
            poster: `${base}/pic.jpg`
          }
        })
      )
      return
    }
    if (u.pathname === '/json-bad') {
      // 非法 JSON（缺右括号），但内部有转义直链 → 走原文兜底提取
      res.writeHead(200, { 'Content-Type': 'application/json' })
      res.end(`{"code":200,"url":"http:\\/\\/127.0.0.1:${port}\\/media\\/a.m3u8"`)
      return
    }
    if (u.pathname === '/html-rel') {
      state.html++
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end('<html><body><video src="/media/rel.m3u8"></video></body></html>')
      return
    }
    if (u.pathname === '/empty') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end('')
      return
    }
    if (u.pathname === '/plain') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end('<html><body><h1>nothing here</h1></body></html>')
      return
    }
    if (u.pathname === '/csp') {
      res.writeHead(200, {
        'Content-Type': 'text/html; charset=utf-8',
        'Content-Security-Policy': "default-src 'self'; frame-ancestors 'self'"
      })
      res.end('<html><body><div id="player"></div><script src="/hls.js"></script></body></html>')
      return
    }
    if (u.pathname === '/big') {
      state.big++
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end(Buffer.alloc(9 * 1024 * 1024, 0x41))
      return
    }
    if (u.pathname === '/dead404') {
      res.writeHead(404, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end('404 Not Found')
      return
    }
    if (u.pathname === '/dead') {
      state.dead++
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end('<!doctype html><html><body>江湖路远，后会无期</body></html>')
      return
    }
    if (u.pathname === '/probe500') {
      res.writeHead(500, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end('boom')
      return
    }
    if (u.pathname === '/many') {
      const urls = Array.from({ length: 25 }, (_, i) => `${base}/media/f${i}.m3u8`)
      urls.push(`${base}/media/f0.m3u8`) // 重复项
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
      res.end(urls.map((x) => `<script src="${x}"></script>`).join('\n'))
      return
    }
    if (u.pathname.startsWith('/media/')) {
      res.writeHead(200, { 'Content-Type': 'application/vnd.apple.mpegurl' })
      res.end('#EXTM3U\n#EXT-X-ENDLIST\n')
      return
    }
    res.writeHead(404).end()
  })
  return {
    state,
    start: () =>
      new Promise((resolve) => {
        server.listen(0, '127.0.0.1', () => resolve(`http://127.0.0.1:${server.address().port}`))
      }),
    close: () => server.close()
  }
}

// ============================== B 网盘假网关 ==============================

const ND_TOKEN = 'tok-ok'
const ND_FILE = Buffer.alloc(512 * 1024)
for (let i = 0; i < ND_FILE.length; i++) ND_FILE[i] = (i * 17 + 3) & 0xff

function startGateway() {
  const state = {
    sig: 'sig-1',
    seq: 0,
    resolveHits: 0,
    lastSize: 0,
    lastResolveId: '',
    failRefresh: false
  }
  const ITEMS = [
    { id: 'dir1', name: '子目录', isDir: true },
    { id: 'movie', name: 'movie.mp4', isDir: false, size: ND_FILE.length },
    { id: 'song', name: 'song.mp3', isDir: false, size: 4096 },
    { id: 'poster', name: 'poster.JPG', isDir: false, size: 2048 },
    { id: 'doc', name: 'readme.pdf', isDir: false, size: 1024 },
    { id: 'clip', name: 'clip.MOV', isDir: false, size: ND_FILE.length }
  ]

  function sendJson(res, code, obj) {
    const body = JSON.stringify(obj)
    res.writeHead(code, {
      'Content-Type': 'application/json',
      'Content-Length': Buffer.byteLength(body)
    })
    res.end(body)
  }

  const server = http.createServer((req, res) => {
    const u = new URL(req.url ?? '/', 'http://127.0.0.1')
    const auth = req.headers['authorization'] ?? ''

    if (u.pathname === '/api/list') {
      if (auth !== `Bearer ${ND_TOKEN}`) return sendJson(res, 401, { error: 'bad token' })
      const size = Math.max(1, Number(u.searchParams.get('size') || 100))
      state.lastSize = size
      const cursor = u.searchParams.get('cursor')
      if (cursor === 'bogus') return sendJson(res, 400, { error: 'bad cursor' })
      const dir = u.searchParams.get('dir') || 'root'
      const all = dir === 'root' ? ITEMS : []
      const start = cursor ? Number(cursor) : 0
      const items = all.slice(start, start + size)
      const next = start + size < all.length ? String(start + size) : null
      return sendJson(res, 200, {
        // modifiedAt 用「秒」：校验统一归一到毫秒
        items: items.map((it) => ({ ...it, modifiedAt: 1_700_000_000 })),
        nextCursor: next,
        total: all.length
      })
    }

    if (u.pathname === '/api/resolve') {
      if (auth !== `Bearer ${ND_TOKEN}`) return sendJson(res, 401, { error: 'bad token' })
      state.resolveHits++
      const id = u.searchParams.get('id') || ''
      state.lastResolveId = id
      return sendJson(res, 200, {
        url: `/dl/${encodeURIComponent(id)}?sig=${state.sig}`,
        expiresAt: Date.now() + 90_000,
        headers: { 'X-Gw-Header': 'injected' }
      })
    }

    if (u.pathname === '/api/refresh' && req.method === 'POST') {
      if (state.failRefresh) return sendJson(res, 401, { error: 'refresh rejected' })
      state.seq++
      state.sig = `sig-${state.seq + 1}`
      return sendJson(res, 200, {
        accessToken: ND_TOKEN,
        refreshToken: ND_TOKEN,
        expiresAt: Date.now() + 3600_000
      })
    }

    if (u.pathname.startsWith('/dl/')) {
      if (auth !== `Bearer ${ND_TOKEN}`) return sendJson(res, 401, { error: 'bad token' })
      if (u.searchParams.get('sig') !== state.sig) return sendJson(res, 403, { error: 'expired' })
      const id = decodeURIComponent(u.pathname.slice(4))
      if (id === 'missing') return sendJson(res, 404, { error: 'file not found' })
      const range = req.headers.range
      if (range) {
        // 支持 bytes=a-b / a- / -n 三种形态（代理会原样转发客户端 Range）
        const spec = range.replace(/^bytes=/, '')
        let start = 0
        let end = ND_FILE.length - 1
        if (spec.startsWith('-')) {
          const n = Number(spec.slice(1))
          start = Math.max(0, ND_FILE.length - n)
        } else {
          const [a, b] = spec.split('-')
          start = Number(a || 0)
          if (b) end = Math.min(Number(b), ND_FILE.length - 1)
        }
        const chunk = ND_FILE.subarray(start, end + 1)
        res.writeHead(206, {
          'Content-Type': 'video/mp4',
          'Content-Length': chunk.length,
          'Content-Range': `bytes ${start}-${end}/${ND_FILE.length}`,
          'Accept-Ranges': 'bytes'
        })
        return res.end(chunk)
      }
      res.writeHead(200, {
        'Content-Type': 'video/mp4',
        'Content-Length': ND_FILE.length,
        'Accept-Ranges': 'bytes'
      })
      return res.end(ND_FILE)
    }

    sendJson(res, 404, { error: 'not found' })
  })

  let port = 0
  return {
    state,
    start: () =>
      new Promise((resolve) => {
        server.listen(0, '127.0.0.1', () => {
          port = server.address().port
          resolve(`http://127.0.0.1:${port}`)
        })
      }),
    close: () => server.close()
  }
}

// ============================== C 做种器 ==============================

function startSeeder(target) {
  const bin = seedBinCandidates.find((p) => fs.existsSync(p))
  if (!bin) throw new Error('未找到 pf-bt-seed.exe，请先 cargo build --release -p pf-magnet')
  const proc = spawn(bin, [target], { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
  const ready = new Promise((resolve, reject) => {
    let out = ''
    const timer = setTimeout(() => reject(new Error('做种器启动超时')), 30000)
    const onData = (d) => {
      out += d.toString()
      const magnet = out.match(/PF_BT_SEED_MAGNET=(magnet:\S+)/)?.[1]
      const peer = out.match(/PF_BT_SEED_PEER=([\d.]+:\d+)/)?.[1]
      if (magnet && peer) {
        clearTimeout(timer)
        proc.stdout.off('data', onData)
        resolve({ magnet, peer })
      }
    }
    proc.stdout.on('data', onData)
    proc.on('exit', (code) => {
      clearTimeout(timer)
      reject(new Error(`做种器提前退出 code=${code}`))
    })
  })
  return { proc, ready }
}

function base32OfHex(hex) {
  const A = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
  const bytes = Buffer.from(hex, 'hex')
  let out = ''
  let buf = 0
  let bits = 0
  for (const b of bytes) {
    buf = (buf << 8) | b
    bits += 8
    while (bits >= 5) {
      bits -= 5
      out += A[(buf >> bits) & 31]
    }
  }
  if (bits > 0) out += A[(buf << (5 - bits)) & 31]
  return out
}

// ============================== 主流程 ==============================

let core = null
let socket = null
let request = null
let parseOrigin = null
let gateway = null
let seeder = null
let workspace = ''

async function main() {
  console.log('\n=== 解析 / 网盘 / 磁力 边界校验 ===\n')
  workspace = fs.mkdtempSync(path.join(os.tmpdir(), 'pf-verify3-'))

  // 做种素材：正片 + 第二集 + 样片 + 说明 + 封面
  const payload = path.join(workspace, 'payload')
  fs.mkdirSync(payload, { recursive: true })
  const e01 = Buffer.alloc(2 * 1024 * 1024)
  for (let i = 0; i < e01.length; i++) e01[i] = (i * 7 + 11) & 0xff
  const e02 = Buffer.alloc(1024 * 1024)
  for (let i = 0; i < e02.length; i++) e02[i] = (i * 13 + 5) & 0xff
  const sample = Buffer.alloc(300 * 1024, 0xab)
  fs.writeFileSync(path.join(payload, 'Show.S01E01.1080p.mp4'), e01)
  fs.writeFileSync(path.join(payload, 'Show.S01E02.mkv'), e02)
  fs.writeFileSync(path.join(payload, 'sample.mp4'), sample)
  fs.writeFileSync(path.join(payload, 'readme.txt'), 'polyframe verify3\n')
  fs.writeFileSync(path.join(payload, 'cover.jpg'), Buffer.alloc(200 * 1024, 0x99))
  const e01Hash = sha256(e01)
  const e02Hash = sha256(e02)
  const sampleHash = sha256(sample)

  parseOrigin = startParseOrigin()
  const parseBase = await parseOrigin.start()
  gateway = startGateway()
  const gwBase = await gateway.start()
  seeder = startSeeder(payload)
  const seed = await seeder.ready
  const infoHash = seed.magnet.match(/xt=urn:btih:([0-9a-fA-F]{40})/i)?.[1]?.toLowerCase() ?? ''

  const started = startCore({ LOCALAPPDATA: path.join(workspace, 'appdata') })
  core = started.proc
  const { core: corePort, proxy: proxyPort } = await started.portsReady
  const conn = connectRpc(corePort)
  socket = conn.socket
  request = conn.request
  const hello = await request('core.hello')
  const proxyToken = hello.proxyToken

  // ================= A 解析 =================
  console.log(`\n${DIM}—— A 解析：参数 / 异常 / 缓存 ——${RESET}`)

  let err = await expectError(() => request('parse.resolve', {}))
  check('resolve 缺 url 报参数错误', /url required/.test(err), err)
  err = await expectError(() => request('parse.service.add', { name: '', api: `${parseBase}/json-array?url=` }))
  check('service.add 空名称被拒', /invalid params/.test(err), err)
  err = await expectError(() => request('parse.service.add', { name: '坏接口', api: 'ftp://x' }))
  check('service.add 非 http 地址被拒', /invalid params/.test(err), err)
  err = await expectError(() => request('parse.service.probe', { api: 'ftp://x' }))
  check('probe 非法地址报参数错误', /invalid params/.test(err), err)

  const beforeProbe = (await request('parse.service.list')).services.length
  const probeOk = await request('parse.service.probe', { api: `${parseBase}/json-array?url=` })
  check('probe 未入库接口可用且不落库',
    probeOk.probe.ok === true && (await request('parse.service.list')).services.length === beforeProbe,
    `${probeOk.probe.latencyMs}ms`)
  const probeDead = await request('parse.service.probe', { api: `${parseBase}/dead?url=` })
  check('probe 关停页给出可读原因', probeDead.probe.ok === false && /关停/.test(probeDead.probe.error ?? ''), probeDead.probe.error)
  const probe500 = await request('parse.service.probe', { api: `${parseBase}/probe500?url=` })
  check('probe 5xx 报服务端错误', probe500.probe.ok === false && /500/.test(probe500.probe.error ?? ''), probe500.probe.error)

  const added = await request('parse.service.add', { name: '边界JSON', api: `${parseBase}/json-array?url=` })
  const svcId = added.service.id
  check('新增接口测活通过', added.probe.ok === true)
  const renamed = await request('parse.service.update', { id: svcId, name: '边界JSON-改名' })
  check('update 改名回显', renamed.service.name === '边界JSON-改名', renamed.service.name)
  const disabled = await request('parse.service.update', { id: svcId, enabled: false })
  check('update 停用回显', disabled.service.enabled === false)
  const listed = await request('parse.service.list')
  check('列表反映停用状态', listed.services.find((s) => s.id === svcId)?.enabled === false)
  await request('parse.service.update', { id: svcId, enabled: true })
  err = await expectError(() => request('parse.service.update', { id: svcId, api: 'ftp://x' }))
  check('update 非法地址被拒', /接口地址无效/.test(err), err)
  err = await expectError(() => request('parse.service.update', { id: 'nope', name: 'x' }))
  check('update 不存在接口报错', /接口不存在/.test(err), err)

  const pageA = 'https://v.qq.com/x/cover/verify-a.html'
  const rJson = await request('parse.resolve', { url: pageA, serviceId: svcId })
  check('JSON 数组提取直链且 m3u8 优先',
    rJson.kind === 'direct' && rJson.via === 'json' && /\.m3u8/.test(rJson.candidates?.[0] ?? ''),
    rJson.candidates?.[0])
  check('候选不含图片', !(rJson.candidates ?? []).some((u) => /\.jpg$/i.test(u)), JSON.stringify(rJson.candidates))

  const rRel = await request('parse.resolve', { url: pageA, api: `${parseBase}/html-rel?url=` })
  check('HTML 相对路径归一为绝对地址',
    rRel.kind === 'direct' && rRel.via === 'html' && rRel.playUrl === `${parseBase}/media/rel.m3u8`,
    rRel.playUrl)
  const rBadJson = await request('parse.resolve', { url: pageA, api: `${parseBase}/json-bad?url=` })
  check('非法 JSON 走原文兜底提取',
    rBadJson.kind === 'direct' && rBadJson.via === 'json' && /\/media\/a\.m3u8/.test(rBadJson.playUrl ?? ''),
    `${rBadJson.via}/${rBadJson.playUrl}`)

  const rEmpty = await request('parse.resolve', { url: pageA, api: `${parseBase}/empty?url=` })
  check('空响应转播放页并说明空响应',
    rEmpty.kind === 'page' && /空响应/.test(rEmpty.note ?? ''), rEmpty.note)
  const rPlain = await request('parse.resolve', { url: pageA, api: `${parseBase}/plain?url=` })
  check('非播放器页标注可能改版',
    rPlain.kind === 'page' && rPlain.playerLike === false && /改版/.test(rPlain.note ?? ''), rPlain.note)
  const rCsp = await request('parse.resolve', { url: pageA, api: `${parseBase}/csp?url=` })
  check('CSP frame-ancestors 判定不可内嵌',
    rCsp.kind === 'page' && rCsp.frameable === false && rCsp.playerLike === true)

  err = await expectError(() => request('parse.resolve', { url: pageA, api: `${parseBase}/big?url=` }))
  check('超过 8MB 响应被拒且文案明确', /响应体超限/.test(err), err.slice(0, 60))
  err = await expectError(() => request('parse.resolve', { url: pageA, api: `${parseBase}/dead404?url=` }))
  check('接口 404 报 HTTP 404', /HTTP 404/.test(err), err)

  const rMany = await request('parse.resolve', { url: pageA, api: `${parseBase}/many?url=` })
  check('候选去重并截断到 20 条',
    (rMany.candidates ?? []).length === 20 && new Set(rMany.candidates).size === 20,
    `${rMany.candidates?.length} 条`)

  const tempApi = `${parseBase}/json-array?url=`
  const beforeTemp = (await request('parse.service.list')).services.length
  const rTemp = await request('parse.resolve', { url: pageA, api: tempApi })
  check('临时接口可解析且不落库',
    rTemp.kind === 'direct' && rTemp.serviceName === '临时接口' &&
      (await request('parse.service.list')).services.length === beforeTemp,
    rTemp.serviceName)

  const rUpper = await request('parse.resolve', { url: `${parseBase}/media/A.M3U8?t=1` })
  check('大写扩展名直链直接识别', rUpper.via === 'input' && /A\.M3U8/.test(rUpper.playUrl ?? ''), rUpper.via)
  const rBare = await request('parse.resolve', { url: 'v.qq.com/x/cover/verify-bare.html' })
  check('缺协议页面地址补 https', rBare.kind === 'page' && (rBare.pageUrl ?? '').startsWith('https://'), rBare.pageUrl)
  err = await expectError(() => request('parse.resolve', { url: 'ftp://a.com/x' }))
  check('非 http(s) 页面地址被拒', /合法/.test(err), err)

  const cachePage = 'https://v.qq.com/x/cover/verify-cache.html'
  const c1 = await request('parse.resolve', { url: cachePage, api: tempApi })
  const c2 = await request('parse.resolve', { url: cachePage, api: tempApi })
  check('直链缓存：首次未命中、二次命中', c1.cached === false && c2.cached === true, `${c1.cached} → ${c2.cached}`)
  const rmSvc = await request('parse.service.remove', { id: svcId })
  const c3 = await request('parse.resolve', { url: cachePage, api: tempApi })
  check('删除接口后直链缓存被清空', rmSvc.removed === true && c3.cached === false, `removed=${rmSvc.removed}`)

  // ================= B 网盘 =================
  console.log(`\n${DIM}—— B 网盘：授权 / 分页 / shim / 续期 / 分享 ——${RESET}`)

  err = await expectError(() => request('netdisk.account.add', { accessToken: 'x' }))
  check('account.add 缺 provider 报参数错误', /provider required/.test(err), err)
  err = await expectError(() => request('netdisk.account.add', { provider: 'nope', accessToken: 'x' }))
  check('account.add 未知网盘类型被拒', /不支持的网盘类型/.test(err), err)
  err = await expectError(() => request('netdisk.account.add', { provider: 'http', accessToken: 'x' }))
  check('account.add 网关缺 baseUrl 被拒', /baseUrl required/.test(err), err)
  err = await expectError(() => request('netdisk.account.add', { provider: 'http', baseUrl: gwBase }))
  check('account.add 缺凭据被拒', /至少一项/.test(err), err)
  err = await expectError(() =>
    request('netdisk.account.add', { provider: 'http', baseUrl: 'ftp://x', accessToken: ND_TOKEN }))
  check('account.add 非法网关地址报 http(s)', /http\(s\)/.test(err), err)

  const acc = await request('netdisk.account.add', {
    provider: 'http',
    baseUrl: gwBase,
    accessToken: ND_TOKEN,
    name: '边界网关'
  })
  const accId = acc.account.id

  const p0 = await request('netdisk.list', { accountId: accId, pageSize: 0 })
  check('pageSize=0 被夹到 1', gateway.state.lastSize === 1 && p0.items.length === 1, `size=${gateway.state.lastSize}`)
  const pBig = await request('netdisk.list', { accountId: accId, pageSize: 9999 })
  check('pageSize 超上限夹到 200', gateway.state.lastSize === 200 && pBig.items.length === 6,
    `size=${gateway.state.lastSize}/${pBig.items.length} 项`)
  const kinds = Object.fromEntries(pBig.items.map((i) => [i.id, i.kind]))
  check('条目归类（视频/音频/图片/其他/大写扩展名）',
    kinds.movie === 'video' && kinds.clip === 'video' && kinds.song === 'audio' &&
      kinds.poster === 'image' && kinds.doc === 'other' && kinds.dir1 === 'dir',
    JSON.stringify(kinds))
  check('秒级时间戳归一为毫秒', pBig.items[0].modifiedAt > 1e12, String(pBig.items[0].modifiedAt))

  err = await expectError(() => request('netdisk.list', { accountId: accId, cursor: 'bogus' }))
  check('非法游标透出 HTTP 400', /HTTP 400/.test(err), err)
  err = await expectError(() => request('netdisk.list', { accountId: 'nope' }))
  check('不存在账号报错', /网盘账号不存在/.test(err), err)
  err = await expectError(() => request('netdisk.list', { shareId: 'nope' }))
  check('不存在分享报错', /分享不存在/.test(err), err)
  const pEmpty = await request('netdisk.list', { accountId: accId, dirId: 'dir1' })
  check('空目录返回空列表且无游标', pEmpty.items.length === 0 && !pEmpty.nextCursor)

  err = await expectError(() => request('netdisk.resolve', { fileId: 'movie' }))
  check('resolve 缺 owner 报参数错误', /需要 accountId 或 shareId/.test(err), err)
  err = await expectError(() => request('netdisk.resolve', { accountId: accId, fileId: '' }))
  check('resolve 空 fileId 被参数校验拦下', /fileId required|fileId 为空/.test(err), err)

  const specialId = 'a b!c'
  const rSpecial = await request('netdisk.resolve', { accountId: accId, fileId: specialId })
  check('特殊字符 fileId 编码后回传网关原值',
    rSpecial.url.includes('a%20b!c') && gateway.state.lastResolveId === specialId,
    `${gateway.state.lastResolveId} | ${rSpecial.url.split('/').slice(-2).join('/')}`)

  const resolved = await request('netdisk.resolve', { accountId: accId, fileId: 'movie' })
  const shim = resolved.url
  const ndSecret = shim.match(/\/nd\/([0-9a-f]+)\//)?.[1] ?? ''
  check('shim 地址含独立密钥段', ndSecret.length >= 8, ndSecret.slice(0, 8))

  const badSecret = await httpReq(shim.replace(`/nd/${ndSecret}/`, '/nd/00000000/'))
  check('shim 密钥不匹配 → 403', badSecret.status === 403, `status=${badSecret.status}`)
  const badOwner = await httpReq(`http://127.0.0.1:${proxyPort}/nd/${ndSecret}/x-bad/movie/v.mp4`)
  check('shim 非法 owner 段 → 400', badOwner.status === 400, `status=${badOwner.status}`)

  const missResolve = await request('netdisk.resolve', { accountId: accId, fileId: 'missing' })
  const missing = await httpReq(missResolve.url)
  check('源站 404 → shim 502 且带上游状态', missing.status === 502 && /404/.test(missing.body.toString()), `status=${missing.status}`)

  const head = await httpReq(shim, { method: 'HEAD' })
  check('shim HEAD 返回总长', head.status === 200 && Number(head.headers['content-length']) === ND_FILE.length,
    `${head.status} ${head.headers['content-length']}`)
  const tail = await httpReq(shim, { headers: { Range: 'bytes=-100' } })
  check('shim 后缀 Range 精确返回末尾字节',
    tail.status === 206 && tail.body.equals(ND_FILE.subarray(ND_FILE.length - 100)),
    `${tail.status} ${tail.body.length}B`)

  gateway.state.failRefresh = true
  err = await expectError(() => request('netdisk.account.refresh', { id: accId }))
  check('续期失败返回上游 401', /HTTP 401/.test(err), err)
  const expired = await request('netdisk.account.list')
  check('续期失败标记 expired 且需重新授权',
    expired.accounts[0].status === 'expired' && expired.accounts[0].needReauth === true,
    `${expired.accounts[0].status}/${expired.accounts[0].needReauth}`)
  gateway.state.failRefresh = false
  const refreshed = await request('netdisk.account.refresh', { id: accId })
  check('续期恢复后状态复位', refreshed.account.status === 'ok' && refreshed.account.needReauth === false)

  const pMixed = await request('netdisk.share.parse', {
    url: '链接: https://pan.baidu.com/s/1AbCd 提取码: k9m2'
  })
  check('分享文本「链接+提取码」混排可识别',
    pMixed.provider === 'baidu' && pMixed.shareId === '1AbCd' && pMixed.pwd === 'k9m2',
    JSON.stringify(pMixed))
  const pSurl = await request('netdisk.share.parse', { url: 'https://pan.baidu.com/share/init?surl=AbCdEf' })
  check('百度 surl 形态补 1 前缀', pSurl.shareId === '1AbCdEf', pSurl.shareId)
  err = await expectError(() => request('netdisk.share.parse', { url: '   ' }))
  check('空白分享链接被拒', /分享链接为空|url required/.test(err), err)

  err = await expectError(() => request('netdisk.share.add', { url: 'https://www.alipan.com/s/shrNoAcc' }))
  check('阿里云盘分享缺账号时给出可操作提示', /需要先添加/.test(err), err)
  err = await expectError(() => request('netdisk.share.add', { url: 'https://pan.baidu.com/s/1AbCd' }))
  check('百度分享不支持直接播放', /暂不支持分享/.test(err), err)
  const rmShare = await request('netdisk.share.remove', { id: 'nope' })
  check('删除不存在分享返回 removed=false', rmShare.removed === false)

  const rmAcc = await request('netdisk.account.remove', { id: accId })
  check('删除账号返回 removed=true', rmAcc.removed === true)
  const shimAfter = await httpReq(shim)
  check('删号后 shim 立即失效（502 + 账号不存在）',
    shimAfter.status === 502 && /网盘账号不存在/.test(shimAfter.body.toString()),
    `status=${shimAfter.status}`)
  const accAfter = await request('netdisk.account.list')
  check('账号列表已清空', accAfter.accounts.length === 0)

  // ================= C 磁力 =================
  console.log(`\n${DIM}—— C 磁力：归一 / 选集 / BT 协议 ——${RESET}`)

  err = await expectError(() => request('magnet.add', {}))
  check('add 缺 url 报参数错误', /url required/.test(err), err)
  err = await expectError(() => request('magnet.add', { url: '   ' }))
  check('add 空白地址报「地址为空」', /地址为空/.test(err), err)
  err = await expectError(() => request('magnet.add', { url: 'magnet:?dn=x' }))
  check('add 缺 xt 段报错', /缺少 xt/.test(err), err)
  err = await expectError(() => request('magnet.add', { url: 'magnet:?xt=urn:btih:123' }))
  check('add 非法 hash 长度报错', /长度不对/.test(err), err)
  err = await expectError(() => request('magnet.add', { url: 'https://example.com/page.html' }))
  check('add 普通网页被拒', /看不懂/.test(err), err)

  const addedMagnet = await request('magnet.add', { url: infoHash.toUpperCase(), initialPeers: [seed.peer] })
  const magnetId = addedMagnet.task?.id
  check('裸大写 hash 建任务并归一为小写', !!magnetId && addedMagnet.task.infoHash === infoHash,
    addedMagnet.task?.infoHash?.slice(0, 12))

  let task = null
  for (let i = 0; i < 150; i++) {
    const l = await request('magnet.list')
    task = l.tasks.find((t) => t.id === magnetId)
    if (task && ['done', 'error'].includes(task.status)) break
    await sleep(300)
  }
  check('下载完成', task?.status === 'done', task ? `${task.status} ${task.doneBytes}/${task.totalBytes}` : '未取到任务')
  if (task?.status !== 'done') throw new Error(`磁力任务未完成：${JSON.stringify(task)}`)

  check('自动挑中最大正片', task.fileName === 'Show.S01E01.1080p.mp4', task.fileName)
  check('文件列表完整（5 个）', task.files?.length === 5, `${task.files?.length} 个`)
  check('isVideo 只标记一个正片', task.files.filter((f) => f.isVideo).length === 1,
    task.files.filter((f) => f.isVideo).map((f) => f.name).join(','))
  const idxE02 = task.files.find((f) => f.name.endsWith('.mkv'))?.index
  const idxSample = task.files.find((f) => f.name === 'sample.mp4')?.index
  check('能定位第二集与样片下标', Number.isInteger(idxE02) && Number.isInteger(idxSample),
    `mkv=${idxE02} sample=${idxSample}`)

  const play1 = await request('magnet.play', { id: magnetId })
  const btUrl = play1.playUrl
  check('/bt 播放地址生成', /\/bt\/[0-9a-f]+\//.test(btUrl), btUrl.split('/').slice(-2).join('/'))

  const wrongToken = await httpReq(btUrl.replace(/\/bt\/[0-9a-f]+\//, '/bt/deadbeef/'))
  check('/bt 密钥错误 → 403', wrongToken.status === 403, `status=${wrongToken.status}`)
  const noTask = await httpReq(`http://127.0.0.1:${proxyPort}/bt/${proxyToken}/nope/0`)
  check('/bt 任务不存在 → 404', noTask.status === 404, `status=${noTask.status}`)
  const btHead = await httpReq(btUrl, { method: 'HEAD' })
  check('/bt HEAD 返回总长', btHead.status === 200 && Number(btHead.headers['content-length']) === e01.length,
    `${btHead.status} ${btHead.headers['content-length']}`)
  const btTail = await httpReq(btUrl, { headers: { Range: 'bytes=-128' } })
  check('/bt 后缀 Range 返回末尾字节',
    btTail.status === 206 && btTail.body.equals(e01.subarray(e01.length - 128)),
    `${btTail.status} ${btTail.body.length}B`)
  const btOpen = await httpReq(btUrl, { headers: { Range: 'bytes=0-' } })
  check('/bt 开放式 Range 返回全量 206', btOpen.status === 206 && btOpen.body.length === e01.length,
    `${btOpen.status} ${btOpen.body.length}B`)
  const btOver = await httpReq(btUrl, { headers: { Range: `bytes=${e01.length + 1000}-` } })
  check('/bt 越界 Range → 416 且带总长',
    btOver.status === 416 && btOver.headers['content-range'] === `bytes */${e01.length}`,
    `${btOver.status} ${btOver.headers['content-range']}`)
  const btMulti = await httpReq(btUrl, { headers: { Range: 'bytes=0-9,20-29' } })
  check('/bt 多区间按整文件返回（只支持单区间）', btMulti.status === 200 && btMulti.body.length === e01.length,
    `${btMulti.status}`)

  err = await expectError(() => request('magnet.files', { id: 'nope' }))
  check('files 不存在任务报错', /磁力任务不存在/.test(err), err)
  err = await expectError(() => request('magnet.select', { id: 'nope', fileIndex: 0 }))
  check('select 不存在任务报错', /磁力任务不存在/.test(err), err)
  err = await expectError(() => request('magnet.select', { id: magnetId }))
  check('select 缺 fileIndex 报参数错误', /fileIndex required/.test(err), err)
  err = await expectError(() => request('magnet.select', { id: magnetId, fileIndex: 999 }))
  check('select 非法下标被拒', /文件下标不存在/.test(err), err)

  const selected = await request('magnet.select', { id: magnetId, fileIndex: idxE02 })
  check('换集回显新文件名', selected.task.fileName === 'Show.S01E02.mkv', selected.task.fileName)
  check('换集后状态回到下载中', selected.task.status === 'downloading', selected.task.status)

  // 等第二集落盘并可播（换集后必须重新走完下载）
  let bt2 = null
  for (let i = 0; i < 100; i++) {
    try {
      const p = await request('magnet.play', { id: magnetId })
      const got = await httpReq(p.playUrl)
      if (got.status === 200 && sha256(got.body) === e02Hash) {
        bt2 = { url: p.playUrl, ...got }
        break
      }
    } catch {
      /* 还没下完 */
    }
    await sleep(300)
  }
  check('换集后可播且字节为第二集', !!bt2 && bt2.body.length === e02.length, bt2 ? `${bt2.body.length}B` : '未就绪')
  check('换集后 content-type 随扩展名变化',
    (bt2?.headers['content-type'] ?? '') === 'video/x-matroska',
    bt2?.headers['content-type'] ?? '')

  const base32 = base32OfHex(infoHash)
  const dupB32 = await request('magnet.add', { url: `magnet:?xt=urn:btih:${base32}`, initialPeers: [seed.peer] })
  check('base32 磁力归一后复用同任务', dupB32.duplicated === true && dupB32.task?.id === magnetId)
  const dupBare = await request('magnet.add', {
    url: `magnet:xt=urn:btih:${infoHash}&dn=verify`,
    initialPeers: [seed.peer]
  })
  check('无问号 magnet 形态归一后复用同任务', dupBare.duplicated === true && dupBare.task?.id === magnetId)

  err = await expectError(() => request('magnet.play', { id: 'nope' }))
  check('play 不存在任务报错', /磁力任务不存在/.test(err), err)
  err = await expectError(() => request('magnet.remove', {}))
  check('remove 缺 id 报参数错误', /id required/.test(err), err)
  const rmIdem = await request('magnet.remove', { id: 'nope' })
  check('remove 不存在的任务保持幂等', rmIdem.removed === true)

  const rm1 = await request('magnet.remove', { id: magnetId, deleteFiles: true })
  check('删除磁力任务', rm1.removed === true)
  check('删除后列表为空', (await request('magnet.list')).tasks.length === 0)
  const afterRm = await httpReq(btUrl)
  check('删除后 /bt 归档 404', afterRm.status === 404, `status=${afterRm.status}`)

  // 显式选片：onlyFile 指向 sample.mp4（跳过自动正片）
  const readd = await request('magnet.add', {
    url: seed.magnet,
    initialPeers: [seed.peer],
    onlyFile: idxSample
  })
  check('删除后重新添加不复用旧任务', readd.duplicated !== true && readd.task?.id !== magnetId)
  const onlyId = readd.task?.id
  let onlyTask = null
  for (let i = 0; i < 150; i++) {
    const l = await request('magnet.list')
    onlyTask = l.tasks.find((t) => t.id === onlyId)
    if (onlyTask && ['done', 'error'].includes(onlyTask.status)) break
    await sleep(300)
  }
  check('onlyFile 显式选片完成', onlyTask?.status === 'done' && onlyTask.fileName === 'sample.mp4',
    `${onlyTask?.status}/${onlyTask?.fileName}`)
  if (onlyTask?.status === 'done') {
    const pOnly = await request('magnet.play', { id: onlyId })
    const got = await httpReq(pOnly.playUrl)
    check('onlyFile 播放内容与样片一致',
      got.status === 200 && got.body.length === sample.length && sha256(got.body) === sampleHash,
      `${got.status} ${got.body.length}B`)
    check('onlyFile 播放地址下标指向样片', pOnly.playUrl.endsWith(`/${idxSample}`), pOnly.playUrl.split('/').pop())
  }
  await request('magnet.remove', { id: onlyId, deleteFiles: true })

  // 清理：接口与账号已在各段删除，这里只确认预设回归
  const finalServices = await request('parse.service.list')
  check('解析接口清理后只剩预设', finalServices.services.every((s) => s.builtin),
    `${finalServices.services.length} 个`)
}

main()
  .catch((e) => {
    check('执行未抛异常', false, e.message)
  })
  .finally(async () => {
    try {
      socket?.destroy()
    } catch {}
    try {
      core?.kill()
    } catch {}
    try {
      seeder?.proc?.kill()
    } catch {}
    try {
      parseOrigin?.close()
    } catch {}
    try {
      gateway?.close()
    } catch {}
    await sleep(400)
    try {
      fs.rmSync(workspace, { recursive: true, force: true })
    } catch {}
    const passed = results.filter((r) => r.ok).length
    console.log(`\n${passed === results.length ? GREEN : RED}边界校验：${passed}/${results.length}${RESET}\n`)
    const failed = results.filter((r) => !r.ok)
    if (failed.length) console.log(failed.map((f) => ` - ${f.name}`).join('\n'))
    process.exit(passed === results.length ? 0 : 1)
  })
