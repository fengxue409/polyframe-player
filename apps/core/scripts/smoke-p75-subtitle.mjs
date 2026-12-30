/**
 * P75 冒烟测试：字幕自动搜索下载
 *  用 PF_OPENSUBTITLES_API 指向本地假站，验证全链路：
 *   config.get/set → search（候选解析）→ download（gzip 解压 + 编码归一落盘）
 *   → list（列出已下载）→ remove（删除 + 路径穿越防护）
 *
 * 运行：node apps/core/scripts/smoke-p75-subtitle.mjs（需先 pnpm core:build）
 */
import { spawn } from 'node:child_process'
import http from 'node:http'
import { existsSync, readFileSync } from 'node:fs'
import net from 'node:net'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import zlib from 'node:zlib'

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

// 字幕文件正文（UTF-8，.srt）
const SRT_TEXT = `1\n00:00:01,000 --> 00:00:04,000\n你好，世界\n\n2\n00:00:05,000 --> 00:00:08,000\n第二句字幕\n`

/** OpenSubtitles 假站：search / download / 文件直链（gzip） */
function startFakeSubtitleApi() {
  const state = { hits: {}, apiKey: '' }
  const server = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://x')
    const pathname = url.pathname
    state.hits[pathname] = (state.hits[pathname] ?? 0) + 1
    state.apiKey = req.headers['api-key'] ?? ''

    if (pathname === '/subtitles' && req.method === 'GET') {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(
        JSON.stringify({
          total_pages: 1,
          total_count: 1,
          page: 1,
          data: [
            {
              id: '12345',
              type: 'subtitle',
              attributes: {
                subtitle_id: '12345',
                language: 'zh-cn',
                download_count: 150,
                release: 'The.Movie.2024.1080p.WEB-DL',
                files: [
                  { file_id: 1001, cd_number: 1, file_name: 'The.Movie.2024.1080p.WEB-DL.zh.srt' }
                ]
              }
            }
          ]
        })
      )
      return
    }
    if (pathname === '/download' && req.method === 'POST') {
      let body = ''
      req.on('data', (c) => (body += c))
      req.on('end', () => {
        const parsed = JSON.parse(body || '{}')
        if (parsed.file_id !== 1001) {
          res.writeHead(404, { 'content-type': 'application/json' })
          res.end(JSON.stringify({ message: 'not found' }))
          return
        }
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(
          JSON.stringify({
            link: `${originBase()}/file/sub1`,
            file_name: 'The.Movie.2024.1080p.WEB-DL.zh.srt',
            requests: 1,
            remaining: 19
          })
        )
      })
      return
    }
    if (pathname === '/file/sub1' && req.method === 'GET') {
      // gzip 压缩的字幕正文，验证客户端自动解压
      const gz = zlib.gzipSync(Buffer.from(SRT_TEXT, 'utf8'))
      res.writeHead(200, { 'content-type': 'application/octet-stream', 'content-encoding': 'gzip' })
      res.end(gz)
      return
    }
    res.writeHead(404)
    res.end('not found')
  })
  const originBase = () => `http://127.0.0.1:${server.address().port}`
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () =>
      resolve({ server, state, base: originBase() })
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

const tmpRoot = path.join(process.env.TEMP ?? '.', `pf-smoke-p75-${process.pid}`)
let proc = null
let fake = null

try {
  const bin = binCandidates.find((p) => existsSync(p))
  console.log(`${DIM}启动内核: ${bin}${RESET}`)
  // 先起假站拿 base，再传给内核（PF_OPENSUBTITLES_API 覆盖接口根地址）
  fake = await startFakeSubtitleApi()
  const started = startCore({ LOCALAPPDATA: tmpRoot, PF_OPENSUBTITLES_API: fake.base })
  proc = started.proc
  const port = await started.portReady
  const { request } = await connectRpc(port, started.token())

  console.log(`\n${DIM}—— 字幕链路：config → search → download → list → remove ——${RESET}`)

  // 1. config.get：初始为空
  const cfg0 = await request('subtitle.config.get')
  check('config.get 初始 key 为空', cfg0?.key === '', `key="${cfg0?.key}"`)

  // 2. config.set
  const cfg1 = await request('subtitle.config.set', { key: ' test-key-123 ' })
  check('config.set 保存并回传（trim）', cfg1?.key === 'test-key-123')

  // 3. 未配置 key 时 search 报错（先验证一次降级，再配置正确 key）
  //    这里 key 已配置，跳过「无 key」分支，直接走 search
  const search = await request('subtitle.search', { name: 'The Movie', year: '2024' })
  check(
    'search 返回候选（fileId / language / fileName）',
    Array.isArray(search?.items) && search.items.length === 1 && search.items[0].fileId === 1001 && search.items[0].language === 'zh-cn',
    JSON.stringify(search?.items?.[0])
  )
  check('search 命中假站且带 Api-Key 头', fake.state.apiKey === 'test-key-123', `api-key="${fake.state.apiKey}"`)

  // 4. download：gzip 解压 + 编码归一落盘 + 剩余配额
  const dl = await request('subtitle.download', { fileId: 1001 })
  check(
    'download 返回 path + fileName + remaining=19',
    !!dl?.path && !!dl?.fileName && dl?.remaining === 19,
    `fileName=${dl?.fileName} remaining=${dl?.remaining}`
  )
  const content = dl?.path ? readFileSync(dl.path, 'utf8') : ''
  check(
    '落盘内容为 UTF-8 且含字幕正文（gzip 已解压）',
    content.includes('你好，世界') && content.includes('第二句字幕'),
    content.slice(0, 40).replace(/\n/g, '\\n')
  )
  check('落盘文件名可读（含 stem + hash 前缀 + .srt）', /The\.Movie\..*\.srt$/.test(dl?.fileName ?? ''), dl?.fileName)

  // 5. list：能列出已下载字幕
  const list = await request('subtitle.list')
  check(
    'list 包含刚下载的字幕',
    Array.isArray(list?.files) && list.files.some((f) => f.path === dl?.path),
    `${list?.files?.length ?? 0} 个文件`
  )

  // 6. remove：删除 + 路径穿越防护
  const rm = await request('subtitle.remove', { path: dl.path })
  check('remove 删除成功', rm?.removed === true)
  const rm2 = await request('subtitle.remove', { path: 'C:/Windows/System32/notepad.exe' }).catch((e) => e)
  check('remove 拒绝字幕目录外的路径', rm2 instanceof Error, rm2?.message)
} catch (e) {
  console.log(`${RED}冒烟中断：${e.message}${RESET}`)
  results.push({ name: '整体流程', ok: false })
} finally {
  try {
    if (proc) proc.kill('SIGKILL')
  } catch {}
  try {
    if (fake?.server) fake.server.close()
  } catch {}
}

const failed = results.filter((r) => !r.ok).length
console.log(`\n${failed === 0 ? GREEN : RED}结果：${results.length - failed}/${results.length} 通过${RESET}`)
process.exit(failed === 0 ? 0 : 1)
