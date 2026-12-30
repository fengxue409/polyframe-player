/**
 * P70 冒烟测试：DASH(MPD) 完整支持
 *  A. 多轨 MPD（SegmentTemplate@duration + 独立音轨）：
 *     task 协议=dash → /m3u8/... 输出 HLS master（audio rendition + video variant）
 *     → 分轨 playlist（EXT-X-MAP 走 /segraw 透传 + /seg 分片）
 *     → 视频 seq 0..N-1 / 音频 seq N..N+M-1（全局唯一）
 *     → precache 全量落盘（视频 + 音频），/seg 缓存命中零回源
 *     → 音频分片请求不污染视频播放头（不触发 seek 重排日志）
 *  B. SegmentTimeline + $Time$ 单轨 MPD：直接输出 media playlist，字节与服务端一致
 *  C. 镜像对齐：多轨数量不一致的镜像被剔除（由引擎单测覆盖，此处置信任务创建成功）
 *
 * 运行：node apps/core/scripts/smoke-p70-dash.mjs（需先 pnpm core:build）
 */
import { spawn, execSync } from 'node:child_process'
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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const SEG_COUNT = 6
const vInit = Buffer.from('V-INIT-'.padEnd(512, 'v'))
const aInit = Buffer.from('A-INIT-'.padEnd(384, 'a'))
const vSeg = (n) => Buffer.from(`V-SEG-${n}-`.padEnd(1024 + n, String(n % 10)))
const aSeg = (n) => Buffer.from(`A-SEG-${n}-`.padEnd(700 + n, String(n % 10)))
const tSeg = (t) => Buffer.from(`T-SEG-${t}-`.padEnd(900, 't'))

function multiTrackMpd() {
  return `<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT${SEG_COUNT * 2}S" minBufferTime="PT2S" profiles="urn:mpeg:dash:profile:isoff-live:2011">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video" segmentAlignment="true">
      <SegmentTemplate timescale="1000" duration="2000" startNumber="1" initialization="v/init.mp4" media="v/$Number$.m4s"/>
      <Representation id="v360" bandwidth="400000" width="640" height="360" codecs="avc1.4d401e"/>
      <Representation id="v720" bandwidth="1200000" width="1280" height="720" codecs="avc1.4d401f"/>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4" contentType="audio">
      <SegmentTemplate timescale="1000" duration="2000" startNumber="1" initialization="a/init.mp4" media="a/$Number$.m4s"/>
      <Representation id="a1" bandwidth="128000" codecs="mp4a.40.2"/>
    </AdaptationSet>
  </Period>
</MPD>`
}

function timelineMpd() {
  return `<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT5S">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="v" bandwidth="900000" width="1280" height="720" codecs="avc1.4d401f">
        <SegmentTemplate timescale="1000" initialization="t/init.mp4" media="t/seg_$Time$.m4s">
          <SegmentTimeline>
            <S t="0" d="2000" r="1"/>
            <S d="1000" r="0"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>`
}

/** DASH origin：按路径返回清单 / init / 分片，并记录每个路径命中次数 */
function startDashOrigin() {
  const files = new Map()
  files.set('/manifest.mpd', { body: Buffer.from(multiTrackMpd()), type: 'application/dash+xml' })
  files.set('/v/init.mp4', { body: vInit, type: 'video/mp4' })
  files.set('/a/init.mp4', { body: aInit, type: 'audio/mp4' })
  for (let i = 1; i <= SEG_COUNT; i++) {
    files.set(`/v/${i}.m4s`, { body: vSeg(i), type: 'video/iso.segment' })
    files.set(`/a/${i}.m4s`, { body: aSeg(i), type: 'audio/iso.segment' })
  }
  files.set('/timeline/manifest.mpd', { body: Buffer.from(timelineMpd()), type: 'application/dash+xml' })
  files.set('/timeline/t/init.mp4', { body: Buffer.from('T-INIT-'.padEnd(256, 'i')), type: 'video/mp4' })
  for (const t of [0, 2000, 4000]) {
    files.set(`/timeline/t/seg_${t}.m4s`, { body: tSeg(t), type: 'video/iso.segment' })
  }
  const state = { hits: {} }
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url, 'http://x').pathname
    const file = files.get(pathname)
    state.hits[pathname] = (state.hits[pathname] ?? 0) + 1
    if (!file) {
      res.writeHead(404)
      res.end('not found')
      return
    }
    res.writeHead(200, { 'content-type': file.type, 'content-length': file.body.length })
    res.end(file.body)
  })
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () =>
      resolve({ server, state, base: `http://127.0.0.1:${server.address().port}` })
    )
  })
}

function httpGet(url, headers = {}) {
  return new Promise((resolve, reject) => {
    const req = http.get(url, { headers, timeout: 30000 }, (res) => {
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () =>
        resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) })
      )
      res.on('error', () => {})
    })
    req.on('timeout', () => req.destroy(new Error('http 超时')))
    req.on('error', reject)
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

const tmpRoot = path.join(process.env.TEMP ?? '.', `pf-smoke-p70-${process.pid}`)
let proc = null
let origin = null
const seekLogCount = (notifications) =>
  notifications.filter((n) => n.method === 'core.log' && String(n.params?.message ?? '').includes('检测到 seek')).length

try {
  const bin = binCandidates.find((p) => existsSync(p))
  console.log(`${DIM}启动内核: ${bin}${RESET}`)
  const started = startCore({ LOCALAPPDATA: tmpRoot })
  proc = started.proc
  const port = await started.portReady
  const { request, notifications } = await connectRpc(port, started.token())
  origin = await startDashOrigin()

  // ================= A 轮：多轨 MPD → HLS 归一化 =================
  console.log(`\n${DIM}—— A 轮：多轨 DASH → HLS 归一化 + precache ——${RESET}`)
  const created = await request('task.create', {
    url: `${origin.base}/manifest.mpd`,
    title: 'P70-multitrack',
    cacheMode: 'precache'
  })
  const task = created?.task
  check('task.create DASH 任务（protocol=dash + playUrl=/m3u8/）', task?.protocol === 'dash' && task?.playUrl?.includes('/m3u8/'), `${task?.protocol}`)
  const base = new URL(task.playUrl)
  const proxyBase = base.origin

  const master = await httpGet(task.playUrl)
  const masterText = master.body.toString('utf8')
  check(
    'master playlist：audio rendition + 最高码率 variant（1280x720 / CODECS / AUDIO 组）',
    master.status === 200 &&
      String(master.headers['content-type']).includes('mpegurl') &&
      masterText.includes('#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud"') &&
      masterText.includes(`URI="/m3u8/${task.token ?? base.pathname.split('/')[2]}/${task.id}/track/1.m3u8"`) &&
      masterText.includes('#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=1280x720,CODECS="avc1.4d401f",AUDIO="aud"') &&
      masterText.includes(`/m3u8/${base.pathname.split('/')[2]}/${task.id}/track/0.m3u8`),
    masterText.split('\n').slice(0, 4).join(' | ').slice(0, 160)
  )

  const videoPl = await httpGet(new URL(`/m3u8/${base.pathname.split('/')[2]}/${task.id}/track/0.m3u8`, proxyBase))
  const videoText = videoPl.body.toString('utf8')
  const audioPl = await httpGet(new URL(`/m3u8/${base.pathname.split('/')[2]}/${task.id}/track/1.m3u8`, proxyBase))
  const audioText = audioPl.body.toString('utf8')
  const mapOf = (text) => (text.match(/#EXT-X-MAP:URI="([^"]+)"/) ?? [])[1] ?? ''
  const segsOf = (text) => [...text.matchAll(/^\/seg\/[^/]+\/[^/]+\/(\d+)\.m4s$/gm)].map((m) => Number(m[1]))
  const vSegs = segsOf(videoText)
  const aSegs = segsOf(audioText)
  check(
    '分轨 playlist：video seq 0..5 / audio seq 6..11（全局唯一）',
    vSegs.join(',') === '0,1,2,3,4,5' && aSegs.join(',') === '6,7,8,9,10,11',
    `video=[${vSegs}] audio=[${aSegs}]`
  )
  check(
    'EXT-X-MAP 指向 /segraw 透传且为 fMP4 版本 7',
    videoText.includes('#EXT-X-VERSION:7') &&
      audioText.includes('#EXT-X-VERSION:7') &&
      mapOf(videoText).startsWith('/segraw/') &&
      mapOf(audioText).startsWith('/segraw/') &&
      videoText.includes('#EXT-X-ENDLIST') &&
      audioText.includes('#EXT-X-ENDLIST')
  )

  // 初始化段（透传）字节校验
  const mapBytes = await Promise.all([
    httpGet(new URL(mapOf(videoText), proxyBase)),
    httpGet(new URL(mapOf(audioText), proxyBase))
  ])
  check(
    '视频/音频 init 段经代理透传字节一致',
    mapBytes[0].status === 200 &&
      mapBytes[0].body.equals(vInit) &&
      mapBytes[1].status === 200 &&
      mapBytes[1].body.equals(aInit)
  )

  // 等 precache 全部落盘（视频 + 音频）
  let row = null
  for (let i = 0; i < 150; i++) {
    const list = await request('task.list')
    row = list?.tasks?.find((t) => t.id === task.id)
    if (row && row.segTotal > 0 && row.segDone >= row.segTotal && row.status === 'ready') break
    await sleep(120)
  }
  check(
    'precache 全量落盘：segTotal=12（视频 6 + 音频 6）且 status=ready',
    row?.segTotal === 12 && row?.segDone === 12 && row?.status === 'ready',
    `segDone=${row?.segDone}/${row?.segTotal} status=${row?.status}`
  )
  const vHits = Array.from({ length: SEG_COUNT }, (_, i) => origin.state.hits[`/v/${i + 1}.m4s`] ?? 0)
  const aHits = Array.from({ length: SEG_COUNT }, (_, i) => origin.state.hits[`/a/${i + 1}.m4s`] ?? 0)
  check(
    '视频与音频分片均只回源一次（多轨纳入同一调度/单飞/落盘）',
    vHits.every((n) => n === 1) && aHits.every((n) => n === 1),
    `v=${vHits} a=${aHits}`
  )

  // 缓存命中：/seg 读盘零回源 + 字节一致
  const beforeHits = JSON.stringify(origin.state.hits)
  const seg0 = await httpGet(new URL(`/seg/${base.pathname.split('/')[2]}/${task.id}/0.m4s`, proxyBase))
  const seg6 = await httpGet(new URL(`/seg/${base.pathname.split('/')[2]}/${task.id}/6.m4s`, proxyBase))
  const seg11 = await httpGet(new URL(`/seg/${base.pathname.split('/')[2]}/${task.id}/11.m4s`, proxyBase))
  check(
    '/seg 视频(0)/音频(6,11) 缓存命中字节正确且零回源',
    seg0.status === 200 &&
      seg0.body.equals(vSeg(1)) &&
      seg6.body.equals(aSeg(1)) &&
      seg11.body.equals(aSeg(6)) &&
      JSON.stringify(origin.state.hits) === beforeHits
  )

  // 播放头：视频 seq 0 → 4 触发 seek；随后请求音频 seq 11（差 7）不得再触发 seek
  await hostSeg(proxyBase, base, task.id, 0)
  await hostSeg(proxyBase, base, task.id, 4)
  await sleep(120)
  const seekAfterVideo = seekLogCount(notifications)
  await hostSeg(proxyBase, base, task.id, 11)
  await sleep(120)
  const seekAfterAudio = seekLogCount(notifications)
  check(
    '音频分片请求不污染视频播放头（不触发 seek 重排）',
    seekAfterVideo >= 1 && seekAfterAudio === seekAfterVideo,
    `seek 日志 ${seekAfterVideo} → ${seekAfterAudio}`
  )

  // ================= B 轮：SegmentTimeline + $Time$（单轨） =================
  console.log(`\n${DIM}—— B 轮：SegmentTimeline + $Time$ 单轨 MPD ——${RESET}`)
  const createdB = await request('task.create', {
    url: `${origin.base}/timeline/manifest.mpd`,
    title: 'P70-timeline',
    cacheMode: 'online'
  })
  const taskB = createdB?.task
  const plB = await httpGet(taskB.playUrl)
  const plBtext = plB.body.toString('utf8')
  check(
    '单轨 DASH 直接输出 media playlist（无 master 包裹）',
    taskB?.protocol === 'dash' &&
      plBtext.startsWith('#EXTM3U') &&
      !plBtext.includes('#EXT-X-STREAM-INF') &&
      plBtext.includes('#EXT-X-TARGETDURATION:2') &&
      segsOf(plBtext).join(',') === '0,1,2',
    segsOf(plBtext).join(',')
  )
  const bBase = new URL(taskB.playUrl)
  const bMap = await httpGet(new URL(mapOf(plBtext), bBase.origin))
  const bSeg0 = await httpGet(new URL(`/seg/${bBase.pathname.split('/')[2]}/${taskB.id}/0.m4s`, bBase.origin))
  const bSeg2 = await httpGet(new URL(`/seg/${bBase.pathname.split('/')[2]}/${taskB.id}/2.m4s`, bBase.origin))
  check(
    'Timeline 展开正确：$Time$ 0/2000/4000 对应分片字节一致（online 实时回源）',
    plBtext.includes('seg_0') === false &&
      bMap.status === 200 &&
      bMap.body.toString('binary').startsWith('T-INIT-') &&
      bSeg0.body.equals(tSeg(0)) &&
      bSeg2.body.equals(tSeg(4000))
  )

  // ================= C 轮：P71 站点提取配置 RPC =================
  console.log(`\n${DIM}—— C 轮：P71 站点提取（yt-dlp）配置 RPC ——${RESET}`)
  const ex0 = await request('config.get_extract')
  check(
    'config.get_extract 返回开关与可用性字段',
    typeof ex0?.ytdlpEnabled === 'boolean' && typeof ex0?.ytdlpAvailable === 'boolean' && typeof ex0?.ytdlpPath === 'string',
    JSON.stringify(ex0)
  )
  const ex1 = await request('config.set_extract', { ytdlpEnabled: false })
  const ex2 = await request('config.get_extract')
  const ex3 = await request('config.set_extract', { ytdlpEnabled: true })
  check('config.set_extract 关闭/恢复即时生效', ex1?.ytdlpEnabled === false && ex2?.ytdlpEnabled === false && ex3?.ytdlpEnabled === true)
} catch (e) {
  check('P70 冒烟执行', false, String(e?.stack ?? e).slice(0, 400))
} finally {
  try {
    origin?.server.close()
    proc?.kill()
    if (proc?.pid) execSync(`taskkill /PID ${proc.pid} /T /F 2>nul`)
  } catch {}
}

async function hostSeg(proxyBase, base, taskId, seq) {
  const token = base.pathname.split('/')[2]
  return httpGet(new URL(`/seg/${token}/${taskId}/${seq}.m4s`, proxyBase))
}

await sleep(500)
const failed = results.filter((x) => !x.ok).length
console.log(`\n${failed === 0 ? GREEN + '全部通过' : RED + `${failed}/${results.length} 项失败`}${RESET}（${results.length} 项）`)
process.exit(failed === 0 ? 0 : 1)
