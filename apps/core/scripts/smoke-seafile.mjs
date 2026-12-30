/**
 * Seafile 网盘适配器无头冒烟测试（全本地，不依赖真实 Seafile 服务）
 *
 * 用一个本地假 Seafile 服务模拟 Seafile Server Web API：
 *  - POST /api2/auth-token/                     账号密码换 token
 *  - GET  /api2/account/info/                   校验 token（模拟 Seafile 11+ 仅接受 Bearer）
 *  - GET  /api2/repos/                          资料库列表（含一个加密库，应被过滤）
 *  - GET  /api2/repos/{repo}/dir/?p=            目录列举（秒级 mtime / 文件大小 / 目录）
 *  - GET  /api2/repos/{repo}/file/?p=&reuse=1   返回 JSON 字符串直链（可作废模拟 403）
 *  - GET  /seafhttp/files/{sig}/{name}          支持 Range 的文件服务
 *
 * 运行：node apps/core/scripts/smoke-seafile.mjs（需先 pnpm core:build）
 */
import { spawn } from 'node:child_process'
import http from 'node:http'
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

const USER = 'demo@example.com'
const PASS = 'secret-pass'
const TOKEN = 'sf-token-1'
const REPO = '11111111-1111-1111-1111-111111111111'
const ENC_REPO = '22222222-2222-2222-2222-222222222222'

/** 1MiB 确定性内容 */
const FILE = Buffer.alloc(1024 * 1024)
for (let i = 0; i < FILE.length; i++) FILE[i] = (i * 37 + 11) & 0xff

function startSeafileMock() {
  const state = {
    seq: 1,
    sig: 'sig-1',
    loginHits: 0,
    resolveHits: 0,
    infoHits: 0,
    fileHits: 0,
    lastResolvePath: '',
    lastReuse: '',
    lastAuth: '',
    expire() {
      state.seq++
      state.sig = `sig-${state.seq}`
    }
  }

  const DIRS = {
    '/': [
      { type: 'dir', id: 'd1', name: '电影', mtime: 1_700_000_100 },
      { type: 'file', id: 'o1', name: '预告片.mp4', size: FILE.length, mtime: 1_700_000_200 },
      { type: 'file', id: 'o2', name: '说明.txt', size: 128, mtime: 1_700_000_300 }
    ],
    '/电影': [
      { type: 'file', id: 'o3', name: '第01集.mp4', size: FILE.length, mtime: 1_700_000_400 },
      { type: 'file', id: 'o4', name: '花絮.mkv', size: FILE.length, mtime: 1_700_000_500 }
    ],
    '/测试': [
      { type: 'file', id: 'o5', name: '多进程.mp4', size: FILE.length, mtime: 1_700_000_600 }
    ]
  }

  function sendJson(res, code, obj) {
    const body = JSON.stringify(obj)
    res.writeHead(code, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body) })
    res.end(body)
  }

  const server = http.createServer((req, res) => {
    const u = new URL(req.url ?? '/', 'http://127.0.0.1')
    const auth = String(req.headers['authorization'] ?? '')
    state.lastAuth = auth

    // ---- 账号密码登录 ----
    if (u.pathname === '/api2/auth-token/' && req.method === 'POST') {
      state.loginHits++
      let raw = ''
      req.on('data', (c) => (raw += c))
      req.on('end', () => {
        const form = new URLSearchParams(raw)
        if (form.get('username') === USER && form.get('password') === PASS) {
          return sendJson(res, 200, { token: TOKEN })
        }
        return sendJson(res, 400, { non_field_errors: ['Unable to log in with provided credentials.'] })
      })
      return
    }

    // ---- 账号信息（模拟 Seafile 11+：只接受 Bearer） ----
    if (u.pathname === '/api2/account/info/') {
      state.infoHits++
      if (auth !== `Bearer ${TOKEN}`) return sendJson(res, 401, { detail: 'Authentication credentials were not provided.' })
      return sendJson(res, 200, { email: USER, name: 'demo', usage: 0, total: 0 })
    }

    // ---- 资料库列表 ----
    if (u.pathname === '/api2/repos/') {
      if (auth !== `Bearer ${TOKEN}`) return sendJson(res, 401, { detail: 'Invalid token' })
      return sendJson(res, 200, [
        {
          type: 'mine',
          repo_id: REPO,
          repo_name: '电影库',
          size: FILE.length * 3,
          last_modified: '2026-12-01T10:20:30+08:00',
          encrypted: false,
          permission: 'rw'
        },
        {
          type: 'mine',
          repo_id: ENC_REPO,
          repo_name: '加密库',
          size: 10,
          last_modified: '2026-12-01T10:20:30+08:00',
          encrypted: true,
          permission: 'rw'
        }
      ])
    }

    // ---- 目录列表 ----
    const dirMatch = /^\/api2\/repos\/([^/]+)\/dir\/$/.exec(u.pathname)
    if (dirMatch) {
      if (auth !== `Bearer ${TOKEN}`) return sendJson(res, 401, { detail: 'Invalid token' })
      if (dirMatch[1] !== REPO) return sendJson(res, 404, { detail: 'Library not found.' })
      const p = u.searchParams.get('p') || '/'
      if (!(p in DIRS)) return sendJson(res, 404, { detail: 'Folder not found.' })
      return sendJson(res, 200, DIRS[p])
    }

    // ---- 文件下载链接（JSON 字符串） ----
    const fileMatch = /^\/api2\/repos\/([^/]+)\/file\/$/.exec(u.pathname)
    if (fileMatch) {
      if (auth !== `Bearer ${TOKEN}`) return sendJson(res, 401, { detail: 'Invalid token' })
      if (fileMatch[1] !== REPO) return sendJson(res, 404, { detail: 'Library not found.' })
      const p = u.searchParams.get('p') || ''
      state.resolveHits++
      state.lastResolvePath = p
      state.lastReuse = u.searchParams.get('reuse') || ''
      if (!p.endsWith('.mp4') && !p.endsWith('.mkv')) return sendJson(res, 404, { detail: 'File not found.' })
      const base = `http://127.0.0.1:${server.address().port}`
      const name = encodeURIComponent(p.split('/').pop() || 'file.mp4')
      return sendJson(res, 200, `${base}/seafhttp/files/${state.sig}/${name}`)
    }

    // ---- 文件服务（Range） ----
    const fsMatch = /^\/seafhttp\/files\/([^/]+)\/[^/]+$/.exec(u.pathname)
    if (fsMatch) {
      if (fsMatch[1] !== state.sig) return sendJson(res, 403, { detail: 'Access to the file is denied.' })
      state.fileHits++
      const range = req.headers.range
      if (range) {
        const m = /bytes=(\d+)-(\d*)/.exec(range)
        const start = Number(m?.[1] ?? 0)
        const end = m?.[2] ? Math.min(Number(m[2]), FILE.length - 1) : FILE.length - 1
        const chunk = FILE.subarray(start, end + 1)
        res.writeHead(206, {
          'Content-Type': 'video/mp4',
          'Content-Length': chunk.length,
          'Content-Range': `bytes ${start}-${end}/${FILE.length}`,
          'Accept-Ranges': 'bytes'
        })
        return res.end(chunk)
      }
      res.writeHead(200, {
        'Content-Type': 'video/mp4',
        'Content-Length': FILE.length,
        'Accept-Ranges': 'bytes'
      })
      return res.end(FILE)
    }

    sendJson(res, 404, { detail: 'not found' })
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

function startCore(envOverride = {}) {
  const bin = binCandidates.find((p) => existsSync(p))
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

let rpcToken = ''
function connectRpc(port) {
  const socket = net.connect(port, '127.0.0.1')
  socket.write('PF_AUTH ' + rpcToken + '\n')
  let buf = ''
  let nextId = 1
  const pending = new Map()
  const notifications = []
  socket.setEncoding('utf8')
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
      }, 120000)
      pending.set(id, { resolve, reject, timer })
      socket.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    })
  return { socket, request, notifications }
}

async function httpGet(url, headers = {}) {
  const resp = await fetch(url, { headers })
  const buf = Buffer.from(await resp.arrayBuffer())
  return { status: resp.status, headers: resp.headers, buf }
}

let proc = null
let mock = null

try {
  mock = startSeafileMock()
  const base = await mock.start()
  console.log(`${DIM}假 Seafile: ${base}${RESET}`)

  const started = startCore({
    LOCALAPPDATA: path.join(process.env.TEMP ?? '.', `pf-smoke-seafile-${process.pid}`)
  })
  proc = started.proc
  const { core: corePort, proxy: proxyPort } = await started.portsReady
  const { request, notifications } = connectRpc(corePort)
  await request('core.hello')

  // ============ A 能力表 ============
  console.log(`\n${DIM}—— A 适配器能力 ——${RESET}`)
  const prov = await request('netdisk.providers')
  const sfProv = prov.providers.find((p) => p.kind === 'seafile')
  check('暴露 seafile 适配器', !!sfProv, prov.providers.map((p) => p.kind).join(','))
  check(
    '授权方式包含 password + token，且不支持分享',
    sfProv?.authModes.includes('password') &&
      sfProv?.authModes.includes('token') &&
      sfProv?.supportsShare === false,
    JSON.stringify(sfProv?.authModes)
  )

  // ============ B 账号鉴权（账号密码 / API Token） ============
  console.log(`\n${DIM}—— B 账号鉴权 ——${RESET}`)
  let badPwdErr = ''
  try {
    await request('netdisk.account.add', { provider: 'seafile', baseUrl: base, username: USER, password: 'wrong' })
  } catch (e) {
    badPwdErr = e.message
  }
  check('错误密码不入库并报错', /登录失败|授权校验失败/.test(badPwdErr), badPwdErr)

  let missingErr = ''
  try {
    await request('netdisk.account.add', { provider: 'seafile', baseUrl: base })
  } catch (e) {
    missingErr = e.message
  }
  check('缺账号密码/Token 报参数错误', /username \+ password|accessToken/.test(missingErr), missingErr)

  const added = await request('netdisk.account.add', {
    provider: 'seafile',
    baseUrl: base,
    username: USER,
    password: PASS,
    name: '家里 Seafile'
  })
  const accId = added.account.id
  check('账号密码登录成功并入库', added.account.name === '家里 Seafile' && added.account.provider === 'seafile')
  check('账号出参不含凭据', added.account.cred === undefined && added.account.password === undefined)
  // 前面错误密码用例已触发 1 次登录请求，这里应为第 2 次成功登录
  check('登录后自动探测 Bearer 鉴权并完成校验', mock.state.loginHits === 2 && mock.state.infoHits >= 1, `login=${mock.state.loginHits} info=${mock.state.infoHits}`)

  // 直接粘贴 API Token 添加第二个账号
  const tokenAcc = await request('netdisk.account.add', {
    provider: 'seafile',
    baseUrl: base,
    accessToken: TOKEN,
    name: 'Token 账号'
  })
  check('API Token 直接添加成功', tokenAcc.account.provider === 'seafile' && tokenAcc.probe.ok === true)

  // ============ C 仓库 / 目录分页 ============
  console.log(`\n${DIM}—— C 仓库与目录分页 ——${RESET}`)
  const roots = await request('netdisk.list', { accountId: accId })
  check('根目录列出资料库（过滤加密库）', roots.items.length === 1 && roots.items[0].name === '电影库', `items=${roots.items.length}`)
  check(
    '资料库 id = {repo_id}|/ 且归类为目录',
    roots.items[0].id === `${REPO}|/` && roots.items[0].isDir === true && roots.items[0].kind === 'dir'
  )
  check('仓库修改时间 ISO → 毫秒', typeof roots.items[0].modifiedAt === 'number' && roots.items[0].modifiedAt > 1e12)

  const p1 = await request('netdisk.list', { accountId: accId, dirId: `${REPO}|/`, pageSize: 2 })
  check('目录首页 2 项且有 nextCursor', p1.items.length === 2 && p1.nextCursor === '2', `cursor=${p1.nextCursor}`)
  const p2 = await request('netdisk.list', { accountId: accId, dirId: `${REPO}|/`, pageSize: 2, cursor: p1.nextCursor })
  check('目录第二页 1 项到底', p2.items.length === 1 && !p2.nextCursor)
  check(
    '条目归类（目录/视频/其他）',
    p1.items[0].isDir === true &&
      p1.items[0].kind === 'dir' &&
      p1.items[1].kind === 'video' &&
      p2.items[0].kind === 'other'
  )
  check('文件 id 含仓库与绝对路径', p1.items[1].id === `${REPO}|/预告片.mp4`, p1.items[1].id)
  check('目录项 mtime 秒 → 毫秒', p1.items[0].modifiedAt === 1_700_000_100_000)

  const sub = await request('netdisk.list', { accountId: accId, dirId: `${REPO}|/电影` })
  check('中文子目录列举 2 项视频', sub.items.length === 2 && sub.items.every((i) => i.kind === 'video'))
  check('中文文件 id 编码正确', sub.items[0].id === `${REPO}|/电影/第01集.mp4`, sub.items[0].id)

  // ============ D 播放地址 + shim 透传 ============
  console.log(`\n${DIM}—— D 播放地址与 shim 透传 ——${RESET}`)
  const ep = sub.items[0]
  const play = await request('netdisk.resolve', { accountId: accId, fileId: ep.id })
  check('shim 地址形态正确（/nd/…/v.mp4）', play.url.includes(`:${proxyPort}/nd/`) && play.url.endsWith('/v.mp4'))
  check('直链有效期回带（55 分钟级）', play.expiresInSecs > 3000, `${play.expiresInSecs}s`)
  check('直链主机（诊断字段）', play.host === `127.0.0.1:${new URL(base).port}`, play.host)
  check('直链解析携带 reuse=1 与中文路径', mock.state.lastReuse === '1' && mock.state.lastResolvePath === '/电影/第01集.mp4', `${mock.state.lastReuse} ${mock.state.lastResolvePath}`)

  const full = await httpGet(play.url)
  check('无 Range → 200 且字节一致', full.status === 200 && full.buf.equals(FILE), `${full.buf.length}B`)
  const ranged = await httpGet(play.url, { Range: 'bytes=100-199' })
  check(
    '带 Range → 206 精确区间 + Content-Range',
    ranged.status === 206 &&
      ranged.buf.length === 100 &&
      ranged.headers.get('content-range') === `bytes 100-199/${FILE.length}` &&
      ranged.buf.equals(FILE.subarray(100, 200))
  )

  // ============ E 直链缓存 ============
  console.log(`\n${DIM}—— E 直链缓存 ——${RESET}`)
  const hitsBefore = mock.state.resolveHits
  await httpGet(play.url, { Range: 'bytes=0-99' })
  await httpGet(play.url, { Range: 'bytes=200-299' })
  check('重复播放不重复换链', mock.state.resolveHits === hitsBefore, `${hitsBefore} → ${mock.state.resolveHits}`)

  // ============ F 直链过期 / 403 自动换链 ============
  console.log(`\n${DIM}—— F 直链作废后自动换链 ——${RESET}`)
  mock.state.expire()
  const stale = await httpGet(play.url, { Range: 'bytes=0-63' })
  check(
    '直链作废后 shim 仍可播（206 + 正确字节）',
    stale.status === 206 && stale.buf.length === 64 && stale.buf.equals(FILE.subarray(0, 64)),
    `${stale.status} ${stale.buf.length}B`
  )
  check('换链确实发生（resolve 计数 +1）', mock.state.resolveHits === hitsBefore + 1, `${mock.state.resolveHits}`)

  // ============ G 加入任务（复用 MP4 分块管线） ============
  console.log(`\n${DIM}—— G 加入任务 ——${RESET}`)
  const taskRes = await request('netdisk.play', {
    accountId: accId,
    fileId: `${REPO}|/预告片.mp4`,
    name: '预告片.mp4',
    cacheMode: 'stream'
  })
  const task = taskRes.task
  check('任务协议判定为 mp4', task.protocol === 'mp4', task.protocol)
  check('playUrl 指向本地虚拟文件', (task.playUrl ?? '').includes('/file/'), task.playUrl)
  let segTotal = 0
  for (let i = 0; i < 60; i++) {
    const list = await request('task.list')
    const t = list.tasks.find((x) => x.id === task.id)
    segTotal = t?.segTotal ?? 0
    if ((t?.segDone ?? 0) >= segTotal && segTotal > 0) break
    await new Promise((r) => setTimeout(r, 200))
  }
  check('分片清单已生成', segTotal >= 1, `segTotal=${segTotal}`)
  const viaFile = await httpGet(task.playUrl, { Range: 'bytes=0-1023' })
  check(
    '/file Range 回包字节与源一致',
    viaFile.status === 206 && viaFile.buf.length === 1024 && viaFile.buf.equals(FILE.subarray(0, 1024))
  )

  // ============ G2 P69 Seafile 预缓存模式（precache 全量落盘 + 播放零回源） ============
  console.log(`\n${DIM}—— G2 预缓存模式（precache） ——${RESET}`)
  const preRes = await request('netdisk.play', {
    accountId: accId,
    fileId: `${REPO}|/电影/第01集.mp4`,
    name: '第01集.mp4',
    cacheMode: 'precache'
  })
  const preTask = preRes.task
  check(
    'precache 任务创建成功（缓存档回传）',
    preTask.cacheMode === 'precache' && preTask.protocol === 'mp4',
    `mode=${preTask.cacheMode} protocol=${preTask.protocol}`
  )
  let preDone = 0
  let preTotal = 0
  for (let i = 0; i < 80; i++) {
    const list = await request('task.list')
    const t = list.tasks.find((x) => x.id === preTask.id)
    preDone = t?.segDone ?? 0
    preTotal = t?.segTotal ?? 0
    if (preTotal > 0 && preDone >= preTotal) break
    await new Promise((r) => setTimeout(r, 200))
  }
  check(
    'precache 全部分片落盘',
    preTotal >= 2 && preDone === preTotal,
    `segDone=${preDone}/${preTotal}`
  )
  const fileHitsBefore = mock.state.fileHits
  const preVia = await httpGet(preTask.playUrl, { Range: 'bytes=0-65535' })
  check(
    'precache 后 /file 播放字节一致且零源站回源',
    preVia.status === 206 &&
      preVia.buf.length === 65536 &&
      preVia.buf.equals(FILE.subarray(0, 65536)) &&
      mock.state.fileHits === fileHitsBefore,
    `origin fileHits ${fileHitsBefore} → ${mock.state.fileHits}`
  )

  // ============ G3 P70 Seafile 多进程下载（processes=2 + precache） ============
  console.log(`\n${DIM}—— G3 多进程下载 ——${RESET}`)
  const dl = await request('config.set_download', { connections: 2, prefetchSlots: 1, processes: 2 })
  check('config.set_download processes=2', dl?.processes === 2, JSON.stringify(dl))
  const mpRes = await request('netdisk.play', {
    accountId: accId,
    fileId: `${REPO}|/测试/多进程.mp4`,
    name: '多进程.mp4',
    cacheMode: 'precache'
  })
  const mpTask = mpRes.task
  let mpDone = 0
  let mpTotal = 0
  for (let i = 0; i < 100; i++) {
    const list = await request('task.list')
    const t = list.tasks.find((x) => x.id === mpTask.id)
    mpDone = t?.segDone ?? 0
    mpTotal = t?.segTotal ?? 0
    if (mpTotal > 0 && mpDone >= mpTotal) break
    await new Promise((r) => setTimeout(r, 200))
  }
  check('多进程 Seafile 任务全部分片落盘', mpTotal >= 2 && mpDone === mpTotal, `segDone=${mpDone}/${mpTotal}`)
  const enabled = notifications.some(
    (n) => n.method === 'core.log' && String(n.params?.message ?? '').includes('MP4 多进程下载已启用')
  )
  check('日志确认多进程子进程池启动', enabled)
  const mpHitsBefore = mock.state.fileHits
  const mpVia = await httpGet(mpTask.playUrl, { Range: 'bytes=0-65535' })
  check(
    '多进程完成后 /file 播放字节一致且零源站回源',
    mpVia.status === 206 &&
      mpVia.buf.length === 65536 &&
      mpVia.buf.equals(FILE.subarray(0, 65536)) &&
      mock.state.fileHits === mpHitsBefore,
    `origin fileHits ${mpHitsBefore} → ${mock.state.fileHits}`
  )

  // ============ H 账号续期 ============
  console.log(`\n${DIM}—— H 账号续期 ——${RESET}`)
  const loginBefore = mock.state.loginHits
  const refreshed = await request('netdisk.account.refresh', { id: accId })
  check('续期重新登录并复位状态', mock.state.loginHits === loginBefore + 1 && refreshed.account.status === 'ok')

  // ============ I 清理 ============
  console.log(`\n${DIM}—— I 清理 ——${RESET}`)
  await request('netdisk.account.remove', { id: accId })
  await request('netdisk.account.remove', { id: tokenAcc.account.id })
  const after = await request('netdisk.account.list')
  check('删除账号后列表清空', after.accounts.length === 0)
} catch (e) {
  check('未捕获异常', false, e.stack || e.message)
} finally {
  if (mock) mock.close()
  if (proc) proc.kill()
  const passed = results.filter((r) => r.ok).length
  const total = results.length
  console.log(`\n${passed === total ? GREEN : RED}Seafile 网盘冒烟：${passed}/${total}${RESET}\n`)
  process.exit(passed === total ? 0 : 1)
}
