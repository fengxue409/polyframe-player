/**
 * P50：应用内版本检查 + 自动升级。
 *
 * 设计要点：
 * - 不用 electron-updater：它对 portable 形态支持差，也没法按「多代理通道」逐个降级。
 * - 更新源 = GitHub Releases。国内直连 github 经常不通，所以所有请求（元数据 + 安装包）
 *   都走「通道列表」：直连优先，失败后逐个尝试 gh-proxy 系镜像前缀（prefix + 完整 URL），
 *   成功的通道记进配置，下次优先用。
 * - 下载用 HTTP Range 断点续传：.part 半成品留在本地，失败重试不从头拉。
 * - SHA256 校验：优先使用 GitHub 直连返回的摘要，其他通道使用发布包附带的校验文件。
 * - 双形态（`win.target: nsis + portable`）分开处理：
 *   · 安装版：更新助手等本进程退出后在原目录执行 NSIS 静默升级，并拉起新版。
 *   · 便携版：利用 Windows「运行中的 exe 仍可重命名」的特性自替换：
 *     当前 exe → .pfold，新 exe 挪到原位。用户确认重启后载入新版。
 * - 版本回退：历史 Release 列表里挑旧版下载安装（同一套流程）；便携版另有「还原上一版」。
 */

import { createHash } from 'node:crypto'
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync
} from 'node:fs'
import fs from 'node:fs'
import path from 'node:path'
import { spawn } from 'node:child_process'
import { app, type BrowserWindow } from 'electron'
import { write as diag } from './diag'
import { installAfterExit, portableExecutable, portableUpdateErrorPath, swapPortableAfterExit } from './portable'

// ---------- 类型 ----------

export type UpdateForm = 'installer' | 'portable' | 'dev'
export type UpdatePhase =
  | 'idle' // 未检查
  | 'checking' // 检查中
  | 'uptodate' // 已是最新
  | 'available' // 有新版
  | 'downloading' // 下载中
  | 'downloaded' // 包就绪，可一键升级
  | 'applying' // 应用中（即将退出）
  | 'restart-required'
  | 'error' // 出错（error 字段有原因）

export interface UpdateConfig {
  /** 是否自动检查（启动时 + 定期） */
  enabled: boolean
  /** 发现新版后自动下载升级包 */
  autoDownload: boolean
  /** 定期检查间隔（小时） */
  intervalHours: number
  /** GitHub 仓库，owner/name */
  repo: string
  /** 用户自定义代理通道前缀（以 / 结尾） */
  extraChannels: string[]
  /** 被禁用的内置通道 id */
  disabledChannels: string[]
  /** 最近一次成功的通道 id（记忆，避免每次都把坏通道试一遍） */
  lastGoodChannel: string
}

export interface UpdateProgress {
  received: number
  total: number
  /** 字节/秒 */
  speed: number
}

export interface ReleaseInfo {
  tag: string
  name: string
  notes: string
  publishedAt: string
  url: string
}

export interface UpdateState {
  phase: UpdatePhase
  form: UpdateForm
  currentVersion: string
  config: UpdateConfig
  /** 检查到的最新版本（含已是最新时也带回，供 UI 展示） */
  latest: ReleaseInfo | null
  /** 历史版本（回退用，最近一次「查看历史版本」的结果缓存） */
  history: ReleaseInfo[]
  progress: UpdateProgress | null
  /** 已就绪的升级包信息 */
  pkg: UpdatePackage | null
  /** 便携版 .pfold 备份是否可还原 */
  backupAvailable: boolean
  replaceOnExit: boolean
  /** 本次会话实际使用的通道 */
  channel: string
  error: string
}

interface ReleaseAsset {
  name: string
  size: number
  browser_download_url: string
  digest?: string | null
}

interface PickedAsset {
  asset: ReleaseAsset
  sha: ReleaseAsset | null
  official: { repo: string; digest: string } | null
}

interface UpdatePackage {
  path: string
  tag: string
  name: string
  shaVerified: boolean
  sha256: string | null
  verifiedRepo: string | null
}

interface GithubRelease {
  tag_name?: string
  name?: string
  body?: string
  published_at?: string
  html_url?: string
  prerelease?: boolean
  draft?: boolean
  assets?: ReleaseAsset[]
}

// ---------- 常量 ----------

/** 更新包缓存目录：放在内核数据根下，两种形态都指向同一处，且升级/换形态都不丢 */
export function updatesDir(): string {
  const root = process.env.LOCALAPPDATA || app.getPath('userData')
  return path.join(root, 'PolyFrame', 'updates')
}

/** 便携版自替换产生的上一代备份后缀 */
const OLD_SUFFIX = '.pfold'
const STAGE_SUFFIX = '.pfnew'
/** 更新源配置（userData 下，UI 偏好域） */
const CONFIG_FILE = 'update-config.json'

const DEFAULT_PROXIES: { id: string; prefix: string }[] = [
  { id: 'gh-proxy.com', prefix: 'https://gh-proxy.com/' },
  { id: 'ghfast.top', prefix: 'https://ghfast.top/' },
  { id: 'ghproxy.net', prefix: 'https://ghproxy.net/' },
  { id: 'gh.llkk.cc', prefix: 'https://gh.llkk.cc/' }
]

/** 未显式配置仓库时的缺省值；已指向真实发布仓库（P53 发布批） */
const DEFAULT_REPO = 'fengxue409/polyframe-player'

const DEFAULT_CONFIG: UpdateConfig = {
  enabled: true,
  autoDownload: true,
  intervalHours: 6,
  repo: process.env.PF_UPDATE_REPO || DEFAULT_REPO,
  extraChannels: [],
  disabledChannels: [],
  lastGoodChannel: ''
}

const METADATA_TIMEOUT_MS = 15_000
const SHA_TIMEOUT_MS = 15_000
/** 下载空闲超时：45s 没有任何字节进来就断（断点续传可重试） */
const DOWNLOAD_IDLE_TIMEOUT_MS = 45_000

// ---------- 工具 ----------

export function detectForm(): UpdateForm {
  if (portableExecutable()) return 'portable'
  if (app.isPackaged) return 'installer'
  return 'dev'
}

/** 宽松 semver 比较：返回 >0 表示 a 更新。支持 v 前缀与 -prerelease */
export function compareVersion(a: string, b: string): number {
  const parse = (v: string): { nums: number[]; pre: string } => {
    const s = String(v ?? '').trim().replace(/^v/i, '')
    const m = s.match(/^(\d+(?:\.\d+)*)(?:-([0-9A-Za-z.-]+))?/)
    if (!m) return { nums: [0, 0, 0], pre: '' }
    const nums = m[1].split('.').map((n) => Number.parseInt(n, 10) || 0)
    while (nums.length < 3) nums.push(0)
    return { nums, pre: m[2] ?? '' }
  }
  const pa = parse(a)
  const pb = parse(b)
  for (let i = 0; i < 3; i++) {
    if (pa.nums[i] !== pb.nums[i]) return pa.nums[i] - pb.nums[i]
  }
  // 无预发布号 > 有预发布号
  if (pa.pre && pb.pre) return pa.pre < pb.pre ? -1 : pa.pre > pb.pre ? 1 : 0
  if (pa.pre) return -1
  if (pb.pre) return 1
  return 0
}

function sanitizeTag(tag: string): string {
  return String(tag ?? '').replace(/[\\/:*?"<>|\s]+/g, '_').slice(0, 64) || 'latest'
}

function sha256File(file: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const hash = createHash('sha256')
    const stream = fs.createReadStream(file)
    stream.on('data', (d) => hash.update(d))
    stream.on('error', reject)
    stream.on('end', () => resolve(hash.digest('hex')))
  })
}

// ---------- Updater ----------

export class Updater {
  private config: UpdateConfig = { ...DEFAULT_CONFIG }
  private state: UpdateState = {
    phase: 'idle',
    form: 'dev',
    currentVersion: app.getVersion(),
    config: { ...DEFAULT_CONFIG },
    latest: null,
    history: [],
    progress: null,
    pkg: null,
    backupAvailable: false,
    replaceOnExit: false,
    channel: '',
    error: ''
  }
  private broadcast: ((st: UpdateState) => void) | null = null
  private checkTimer: NodeJS.Timeout | null = null
  private checking = false
  private downloading = false
  private applyRequested = false
  private deferredRestart: string | null = null

  bindBroadcast(fn: (st: UpdateState) => void): void {
    this.broadcast = fn
  }

  /** app ready 后调用：载配置并调度自动检查 */
  init(): void {
    this.state.form = detectForm()
    this.config = this.loadConfig()
    this.state.config = { ...this.config }
    this.state.backupAvailable = this.hasPortableBackup()
    const target = portableExecutable() ?? (this.state.form === 'installer' ? process.execPath : null)
    if (target) {
      const failure = portableUpdateErrorPath(target)
      try {
        const message = readFileSync(failure, 'utf8').trim().slice(0, 500)
        rmSync(failure, { force: true })
        this.setPhase('error', `替换绿色版失败：${message}`)
      } catch { /* 上次没有待报告的替换错误 */ }
    }
    this.scheduleAutoCheck(10_000, 'startup')
    diag('update', `init form=${this.state.form} v${this.state.currentVersion} repo=${this.config.repo}`)
  }

  dispose(): void {
    if (this.checkTimer) clearTimeout(this.checkTimer)
    this.checkTimer = null
  }

  getState(): UpdateState {
    return this.state
  }

  // ----- 配置 -----

  private configPath(): string {
    return path.join(app.getPath('userData'), CONFIG_FILE)
  }

  private loadConfig(): UpdateConfig {
    try {
      const raw = JSON.parse(readFileSync(this.configPath(), 'utf8')) as Partial<UpdateConfig>
      return {
        ...DEFAULT_CONFIG,
        ...raw,
        intervalHours: Math.min(72, Math.max(1, Number(raw.intervalHours) || DEFAULT_CONFIG.intervalHours)),
        extraChannels: Array.isArray(raw.extraChannels) ? raw.extraChannels.filter((s) => typeof s === 'string') : [],
        disabledChannels: Array.isArray(raw.disabledChannels) ? raw.disabledChannels.filter((s) => typeof s === 'string') : []
      }
    } catch {
      return { ...DEFAULT_CONFIG }
    }
  }

  private saveConfig(): void {
    try {
      mkdirSync(path.dirname(this.configPath()), { recursive: true })
      writeFileSync(this.configPath(), JSON.stringify(this.config, null, 2), 'utf8')
    } catch (err) {
      diag('update', `saveConfig failed: ${(err as Error).message}`)
    }
  }

  async setConfig(patch: Partial<UpdateConfig>): Promise<UpdateState> {
    const { enabled, intervalHours } = this.config
    this.config = {
      ...this.config,
      ...patch,
      intervalHours: Math.min(72, Math.max(1, Number(patch.intervalHours ?? this.config.intervalHours) || 6)),
      extraChannels: Array.isArray(patch.extraChannels)
        ? patch.extraChannels.filter((s) => typeof s === 'string')
        : this.config.extraChannels,
      disabledChannels: Array.isArray(patch.disabledChannels)
        ? patch.disabledChannels.filter((s) => typeof s === 'string')
        : this.config.disabledChannels
    }
    this.state.config = { ...this.config }
    this.saveConfig()
    if (this.config.enabled !== enabled || this.config.intervalHours !== intervalHours) {
      this.scheduleAutoCheck()
    }
    if (this.config.enabled && !enabled) void this.check('config-enabled')
    this.emit()
    return this.state
  }

  // ----- 通道 -----

  /** 本次会话的通道列表：记忆的优先，其后直连、内置镜像、自定义 */
  private channels(preferDirect = false): { id: string; prefix: string }[] {
    const list = [{ id: 'direct', prefix: '' }, ...DEFAULT_PROXIES]
    const extra = this.config.extraChannels
      .map((s) => s.trim())
      .filter(Boolean)
      .map((prefix, i) => ({ id: `custom-${i + 1}`, prefix: prefix.endsWith('/') ? prefix : `${prefix}/` }))
    const all = [...list, ...extra].filter((c) => !this.config.disabledChannels.includes(c.id))
    const good = (preferDirect ? all.find((c) => c.id === 'direct') : undefined)
      ?? all.find((c) => c.id === this.config.lastGoodChannel)
    return good ? [good, ...all.filter((c) => c !== good)] : all
  }

  /** 通道可用性探测（UI 手动触发）：逐个 GET 元数据 URL 计时 */
  async testChannels(): Promise<{ id: string; prefix: string; ok: boolean; ms: number; error?: string }[]> {
    const url = `https://api.github.com/repos/${this.config.repo}/releases/latest`
    const out: { id: string; prefix: string; ok: boolean; ms: number; error?: string }[] = []
    for (const c of this.channels()) {
      const t0 = Date.now()
      try {
        const res = await fetch(c.prefix + url, {
          signal: AbortSignal.timeout(8_000),
          headers: { 'User-Agent': 'PolyFrame-Player', Accept: 'application/vnd.github+json' }
        })
        out.push({ id: c.id, prefix: c.prefix, ok: res.ok, ms: Date.now() - t0, error: res.ok ? undefined : `HTTP ${res.status}` })
      } catch (err) {
        out.push({ id: c.id, prefix: c.prefix, ok: false, ms: Date.now() - t0, error: (err as Error).message })
      }
    }
    return out
  }

  /**
   * 逐通道请求，成功的通道 id 记忆进配置。全部失败抛最后一个错误。
   */
  private async fetchViaChannels(
    url: string,
    timeoutMs: number,
    headers: Record<string, string> = {},
    /** 外部信号（下载用空闲超时控制）；给了它就不内部设 timeout */
    externalSignal?: AbortSignal,
    preferDirect = false
  ): Promise<{ res: Response; channelId: string }> {
    let lastErr: Error | null = null
    for (const c of this.channels(preferDirect)) {
      try {
        const res = await fetch(c.prefix + url, {
          signal: externalSignal ?? AbortSignal.timeout(timeoutMs),
          headers: { 'User-Agent': 'PolyFrame-Player', ...headers }
        })
        if (!res.ok) {
          lastErr = new Error(`HTTP ${res.status} via ${c.id}`)
          diag('update', `fetch ${url} -> ${res.status} via ${c.id}`)
          continue
        }
        if (c.id !== this.config.lastGoodChannel) {
          this.config.lastGoodChannel = c.id
          this.state.config = { ...this.config }
          this.saveConfig()
        }
        return { res, channelId: c.id }
      } catch (err) {
        lastErr = err as Error
        diag('update', `fetch ${url} failed via ${c.id}: ${(err as Error).message}`)
      }
    }
    throw lastErr ?? new Error('所有更新通道均不可用')
  }

  // ----- 检查 -----

  private async fetchRelease(tag?: string): Promise<{ release: GithubRelease; channelId: string; officialRepo: string | null }> {
    const releasePath = tag ? `tags/${encodeURIComponent(tag)}` : 'latest'
    const repo = this.config.repo
    if (!/^[\w.-]+\/[\w.-]+$/.test(repo)) throw new Error('更新源未配置（需要 owner/repo）')
    const url = `https://api.github.com/repos/${repo}/releases/${releasePath}`
    const { res, channelId } = await this.fetchViaChannels(url, METADATA_TIMEOUT_MS, {
      Accept: 'application/vnd.github+json'
    }, undefined, this.state.form === 'portable')
    const release = (await res.json()) as GithubRelease
    if (!release.tag_name) throw new Error('元数据缺少 tag_name')
    if (tag && release.tag_name !== tag) throw new Error(`更新源返回的版本与 ${tag} 不一致`)
    const officialRepo = channelId === 'direct' && res.url.startsWith('https://api.github.com/') ? repo : null
    return { release, channelId, officialRepo }
  }

  private pickAsset(release: GithubRelease, officialRepo: string | null): PickedAsset | null {
    const assets = (release.assets ?? []).filter((a) => a && typeof a.name === 'string'
      && /^[\w .()+-]+$/.test(a.name) && a.browser_download_url?.startsWith('https://')
      && Number.isSafeInteger(a.size) && a.size > 0)
    const exe = assets.filter((a) => a.name.toLowerCase().endsWith('.exe'))
    const version = release.tag_name?.replace(/^v/i, '')
    const expected = `polyframe.player.${version}.exe`.toLowerCase()
    const portable = exe.find((a) => a.name.replaceAll(' ', '.').toLowerCase() === expected)
    const target =
      this.state.form === 'portable'
        ? portable ?? exe.find((a) => !/setup/i.test(a.name))
        : exe.find((a) => /setup/i.test(a.name))
    if (!target) return null
    const sha = assets.find((a) => a.name === `${target.name}.sha256`) ?? null
    const digest = target.digest?.match(/^sha256:([\da-f]{64})$/i)?.[1].toLowerCase()
    const official = officialRepo && digest && (this.state.form !== 'portable' || target === portable)
      && !release.draft && !release.prerelease ? { repo: officialRepo, digest } : null
    return { asset: target, sha, official }
  }

  private toReleaseInfo(r: GithubRelease): ReleaseInfo {
    return {
      tag: r.tag_name ?? '',
      name: r.name ?? r.tag_name ?? '',
      notes: (r.body ?? '').slice(0, 4000),
      publishedAt: r.published_at ?? '',
      url: r.html_url ?? ''
    }
  }

  async check(reason = 'manual'): Promise<UpdateState> {
    if (this.updateBusy() || this.state.phase === 'restart-required') return this.state
    this.checking = true
    this.state.pkg = null
    this.setPhase('checking')
    diag('update', `check (${reason}) repo=${this.config.repo}`)
    try {
      const { release, channelId, officialRepo } = await this.fetchRelease()
      this.state.channel = channelId
      const info = this.toReleaseInfo(release)
      this.state.latest = info
      if (compareVersion(info.tag, this.state.currentVersion) <= 0) {
        this.state.error = ''
        this.setPhase('uptodate')
        diag('update', `uptodate (latest ${info.tag})`)
      } else {
        const picked = this.pickAsset(release, officialRepo)
        if (!picked) {
          this.setPhase('error', `Release ${info.tag} 未提供${this.state.form === 'portable' ? '便携版' : '安装版'}安装包`)
        } else {
          diag('update', `new version ${info.tag} asset=${picked.asset.name} (${Math.round(picked.asset.size / 1048576)}MB)`)
          // 已缓存过同版本包则直接标记就绪
          const cached = this.findCachedPkg(info.tag, picked.asset)
          if (cached) {
            await this.finishDownload(await this.verifyPackage(info.tag, picked, cached))
          } else {
            this.setPhase('available')
            if (this.config.autoDownload) {
              this.checking = false
              void this.download('auto')
              return this.state
            }
          }
        }
      }
    } catch (err) {
      this.setPhase('error', `检查更新失败：${(err as Error).message}`)
    } finally {
      this.checking = false
    }
    return this.state
  }

  /** 之前下载完成的同版本包是否还在缓存目录 */
  private findCachedPkg(tag: string, asset: ReleaseAsset): string | null {
    const file = path.join(updatesDir(), `${sanitizeTag(tag)}-${asset.name}`)
    try {
      const stat = statSync(file)
      return stat.isFile() && stat.size === asset.size ? file : null
    } catch {
      return null
    }
  }

  private async verifyPackage(tag: string, { asset, sha, official }: PickedAsset, file: string): Promise<UpdatePackage> {
    let expected = official?.digest ?? null
    if (!expected && sha) {
      const { res } = await this.fetchViaChannels(sha.browser_download_url, SHA_TIMEOUT_MS)
      expected = (await res.text()).match(/\b[0-9a-fA-F]{64}\b/)?.[0]?.toLowerCase() ?? null
      if (!expected) throw new Error('SHA256 校验文件格式无效')
    }
    if (expected) {
      const actual = await sha256File(file)
      if (actual !== expected) {
        rmSync(file, { force: true })
        throw new Error(`SHA256 校验不匹配（期望 ${expected.slice(0, 12)}…，实际 ${actual.slice(0, 12)}…）`)
      }
    }
    return { path: file, tag, name: asset.name, shaVerified: !!expected, sha256: expected, verifiedRepo: official?.repo ?? null }
  }

  private async downloadRelease(tag: string, picked: PickedAsset): Promise<NonNullable<UpdateState['pkg']>> {
    const { asset } = picked
    const cached = this.findCachedPkg(tag, asset)
    if (cached) return this.verifyPackage(tag, picked, cached)
    const file = path.join(updatesDir(), `${sanitizeTag(tag)}-${asset.name}`)
    this.state.progress = { received: 0, total: asset.size, speed: 0 }
    await this.downloadWithResume(asset.browser_download_url, file, asset.size)
    return this.verifyPackage(tag, picked, file)
  }

  // ----- 下载（断点续传） -----

  async download(reason = 'manual'): Promise<UpdateState> {
    if (this.updateBusy() || this.state.phase === 'restart-required') return this.state
    const latest = this.state.latest
    if (!latest) {
      // 没检查过就点下载：先查再下
      const st = await this.check('download-prefetch')
      if (st.phase !== 'available' && st.phase !== 'downloading') return this.state
      return this.download(reason)
    }
    if (compareVersion(latest.tag, this.state.currentVersion) <= 0) return this.state
    this.downloading = true
    this.state.pkg = null
    this.state.progress = { received: 0, total: 0, speed: 0 }
    this.setPhase('downloading')
    diag('update', `download (${reason}) version=${latest.tag}`)
    try {
      const { release, officialRepo } = await this.fetchRelease(latest.tag)
      const picked = this.pickAsset(release, officialRepo)
      if (!picked) throw new Error('Release 资产里找不到对应安装包')
      await this.finishDownload(await this.downloadRelease(latest.tag, picked))
    } catch (err) {
      this.state.progress = null
      this.setPhase('error', `下载失败：${(err as Error).message}（保留断点，可重试）`)
    } finally {
      this.downloading = false
    }
    return this.state
  }

  /**
   * Range 断点续传下载。206 从断点追加；200 说明服务器不支持续传，从头来。
   * 45s 无字节即断，保留 .part 下次继续。
   */
  private async downloadWithResume(url: string, file: string, totalSize: number): Promise<void> {
    if (!Number.isSafeInteger(totalSize) || totalSize <= 0) throw new Error('更新包大小无效')
    mkdirSync(path.dirname(file), { recursive: true })
    const part = `${file}.part`
    let received = 0
    try {
      received = statSync(part).size
      if (received > totalSize) received = 0
    } catch {
      received = 0
    }
    for (let attempt = 1; attempt <= 5 && received < totalSize; attempt++) {
      const headers: Record<string, string> = {}
      if (received > 0) headers.Range = `bytes=${received}-`
      // 空闲超时：45s 没有任何字节就 abort（区别于总时长超时，大包慢网也能下完）
      const ac = new AbortController()
      let idleTimer: NodeJS.Timeout | null = setTimeout(() => ac.abort(new Error('下载超时（45s 无数据）')), DOWNLOAD_IDLE_TIMEOUT_MS)
      let res: Response
      try {
        const r = await this.fetchViaChannels(url, 0, headers, ac.signal)
        res = r.res
      } catch (err) {
        if (idleTimer) clearTimeout(idleTimer)
        throw new Error(`连接失败（第 ${attempt} 次）：${(err as Error).message}`)
      }
      if (res.status === 200) received = 0 // 不支持续传，重头下
      if (res.status !== 200 && res.status !== 206) {
        if (idleTimer) clearTimeout(idleTimer)
        throw new Error(`HTTP ${res.status}`)
      }
      if (res.body === null) {
        if (idleTimer) clearTimeout(idleTimer)
        throw new Error('响应无内容')
      }
      if (res.status === 206) {
        const range = res.headers.get('content-range')?.match(/^bytes (\d+)-(\d+)\/(\d+)$/i)
        if (!range || Number(range[1]) !== received || Number(range[2]) >= totalSize || Number(range[3]) !== totalSize) {
          if (idleTimer) clearTimeout(idleTimer)
          await res.body.cancel()
          if (received === 0) throw new Error('下载响应的分片范围无效')
          received = 0
          continue
        }
      }

      let fd: number | undefined
      let lastEmit = 0
      let lastBytes = received
      let lastTime = Date.now()
      try {
        const target = openSync(part, received > 0 ? 'a' : 'w')
        fd = target
        const reader = res.body.getReader()
        await new Promise<void>((resolve, reject) => {
          const armIdle = (): void => {
            if (idleTimer) clearTimeout(idleTimer)
            idleTimer = setTimeout(() => {
              void reader.cancel().catch(() => {})
              reject(new Error('下载超时（45s 无数据）'))
            }, DOWNLOAD_IDLE_TIMEOUT_MS)
          }
          armIdle()
          const pump = (): void => {
            reader
              .read()
              .then(({ done, value }) => {
                if (done) {
                  resolve()
                  return
                }
                const buf = Buffer.from(value)
                try {
                  fs.writeSync(target, buf)
                } catch (err) {
                  reject(err as Error)
                  return
                }
                received += buf.length
                const now = Date.now()
                if (now - lastEmit > 400) {
                  const dt = (now - lastTime) / 1000
                  this.state.progress = {
                    received,
                    total: totalSize || received,
                    speed: dt > 0.2 ? Math.round((received - lastBytes) / dt) : this.state.progress?.speed ?? 0
                  }
                  lastEmit = now
                  lastBytes = received
                  lastTime = now
                  this.emit()
                }
                armIdle()
                pump()
              })
              .catch(reject)
          }
          pump()
        })
      } finally {
        if (idleTimer) clearTimeout(idleTimer)
        ac.abort()
        if (fd !== undefined) closeSync(fd)
      }
      received = statSync(part).size
      if (received > totalSize) {
        rmSync(part, { force: true })
        throw new Error('下载大小超过发布包大小')
      }
      if (received < totalSize) {
        diag('update', `download attempt ${attempt} incomplete: ${received}/${totalSize}，继续断点重试`)
      }
    }
    if (received === totalSize) {
      fs.renameSync(part, file)
      return
    }
    throw new Error('多次重试后仍未下载完整（断点已保留）')
  }

  // ----- 应用升级 -----

  private updateBusy(): boolean {
    return this.checking || this.downloading || this.applyRequested
  }

  private canAutoReplace(pkg: UpdatePackage): boolean {
    return this.state.form === 'portable' && this.config.enabled && this.config.autoDownload
      && pkg.verifiedRepo === this.config.repo && /^v?\d+\.\d+\.\d+$/i.test(pkg.tag)
      && compareVersion(pkg.tag, this.state.currentVersion) > 0
  }

  private async finishDownload(pkg: UpdatePackage): Promise<void> {
    this.state.pkg = pkg
    this.state.progress = null
    diag('update', `downloaded ${pkg.path} shaVerified=${pkg.shaVerified}`)
    if (this.canAutoReplace(pkg)) await this.applyPackage(pkg, true)
    else this.setPhase('downloaded')
  }

  /** 应用已下载的包，或确认重启已经替换的绿色版。 */
  async install(): Promise<UpdateState> {
    if (this.updateBusy()) return this.state
    if (this.state.phase === 'restart-required') {
      this.restartPortable()
      return this.state
    }
    const pkg = this.state.pkg
    if (!pkg || !existsSync(pkg.path)) {
      this.setPhase('error', '升级包不存在，请重新下载')
      return this.state
    }
    if (this.state.form === 'dev') {
      this.setPhase('error', '开发模式下不支持升级')
      return this.state
    }
    await this.applyPackage(pkg)
    return this.state
  }

  private async applyPackage(pkg: UpdatePackage, automatic = false): Promise<void> {
    this.applyRequested = true
    this.setPhase('applying')
    diag('update', `install form=${this.state.form} pkg=${pkg.path}`)
    try {
      if (this.state.form === 'portable') {
        const target = portableExecutable()
        if (!target) throw new Error('找不到绿色版程序路径')
        const replaced = await this.replacePortableFile(target, pkg.path, pkg.sha256,
          automatic ? () => this.canAutoReplace(pkg) : undefined)
        if (!replaced) {
          this.setPhase('downloaded')
          return
        }
        if (compareVersion(pkg.tag, this.state.currentVersion) < 0) this.pauseAutoDownloadAfterRollback()
        this.state.backupAvailable = this.hasPortableBackup()
        this.setPhase('restart-required')
      } else {
        const digest = pkg.sha256 ?? await sha256File(pkg.path)
        await installAfterExit(process.execPath, pkg.path, digest, updatesDir())
        app.quit()
      }
    } catch (err) {
      this.setPhase('error', `升级失败：${(err as Error).message}`)
    } finally {
      if (this.state.form === 'portable' || this.state.phase === 'error') this.applyRequested = false
    }
  }

  private async replacePortableFile(
    target: string,
    source: string,
    sha256: string | null,
    shouldReplace?: () => boolean
  ): Promise<boolean> {
    const staged = `${target}${STAGE_SUFFIX}`
    const backup = `${target}${OLD_SUFFIX}`
    let keepStage = false
    try {
      await fs.promises.copyFile(source, staged)
      if (sha256 && await sha256File(staged) !== sha256) throw new Error('待替换的程序 SHA256 校验不匹配')
      if (shouldReplace && !shouldReplace()) return false
      try {
        fs.renameSync(target, backup)
      } catch (error) {
        const code = (error as NodeJS.ErrnoException).code
        if (code !== 'EBUSY' && code !== 'EPERM' && code !== 'EACCES') throw error
        this.deferredRestart = await swapPortableAfterExit(target, sha256 ?? await sha256File(staged), updatesDir())
        this.state.replaceOnExit = true
        keepStage = true
        diag('update', `绿色版执行文件被占用，将在退出后替换：${target}`)
        return true
      }
      try {
        fs.renameSync(staged, target)
      } catch (error) {
        try {
          fs.renameSync(backup, target)
        } catch {
          throw new Error(`替换失败，旧版保存在 ${backup}（${(error as Error).message}）`)
        }
        throw error
      }
      diag('update', `绿色版程序已替换，等待重启：${target}`)
      return true
    } finally {
      if (!keepStage) {
        try { rmSync(staged, { force: true }) } catch { /* 可能由系统暂时占用 */ }
      }
    }
  }

  private restartPortable(): void {
    const cwd = process.cwd()
    try {
      const target = portableExecutable()
      if (!target || !existsSync(target)) throw new Error('找不到替换后的程序')
      if (this.deferredRestart) {
        writeFileSync(this.deferredRestart, '', 'utf8')
      } else {
        // NSIS 便携版从临时解包目录运行。重启器需要稳定的工作目录。
        process.chdir(path.dirname(target))
        app.relaunch({ execPath: target })
      }
      this.applyRequested = true
      app.quit()
    } catch (error) {
      process.chdir(cwd)
      this.applyRequested = false
      this.setPhase('restart-required', `重启失败：${(error as Error).message}`)
    }
  }

  private pauseAutoDownloadAfterRollback(): void {
    this.config.autoDownload = false
    this.saveConfig()
  }

  /** 还原备份后暂停自动下载，避免重启时重新装回刚回退的版本。 */
  async restoreBackup(): Promise<UpdateState> {
    if (this.updateBusy() || this.state.phase === 'restart-required') return this.state
    const target = portableExecutable()
    if (!target || !this.hasPortableBackup()) {
      this.setPhase('error', '没有可还原的备份')
      return this.state
    }
    this.applyRequested = true
    this.state.pkg = null
    this.setPhase('applying')
    try {
      await this.replacePortableFile(target, `${target}${OLD_SUFFIX}`, null)
      this.pauseAutoDownloadAfterRollback()
      this.setPhase('restart-required')
    } catch (error) {
      this.setPhase('error', `还原失败：${(error as Error).message}`)
    } finally {
      this.applyRequested = false
    }
    return this.state
  }

  private hasPortableBackup(): boolean {
    const target = portableExecutable()
    return !!target && existsSync(`${target}${OLD_SUFFIX}`)
  }

  // ----- 历史版本（回退） -----

  async listHistory(): Promise<ReleaseInfo[]> {
    const url = `https://api.github.com/repos/${this.config.repo}/releases?per_page=15`
    const { res } = await this.fetchViaChannels(url, METADATA_TIMEOUT_MS, {
      Accept: 'application/vnd.github+json'
    })
    const list = (await res.json()) as GithubRelease[]
    this.state.history = list
      .filter((r) => !r.draft && Array.isArray(r.assets) && r.assets.some((a) => a.name.toLowerCase().endsWith('.exe')))
      .map((r) => this.toReleaseInfo(r))
      .slice(0, 10)
    this.emit()
    return this.state.history
  }

  /** 回退：下载并安装指定历史版本（同一套下载/校验/安装流程） */
  async installVersion(tag: string): Promise<UpdateState> {
    if (this.updateBusy() || this.state.phase === 'restart-required') return this.state
    if (!tag) {
      this.setPhase('error', '缺少要安装的版本号')
      return this.state
    }
    this.downloading = true
    this.state.pkg = null
    this.state.progress = { received: 0, total: 0, speed: 0 }
    this.setPhase('downloading')
    try {
      const { release, officialRepo } = await this.fetchRelease(tag)
      const picked = this.pickAsset(release, officialRepo)
      if (!picked) throw new Error(`${tag} 未提供对应形态的安装包`)
      this.state.pkg = await this.downloadRelease(tag, picked)
      this.state.progress = null
      await this.applyPackage(this.state.pkg)
      return this.state
    } catch (err) {
      this.state.progress = null
      this.setPhase('error', `回退到 ${tag} 失败：${(err as Error).message}`)
      return this.state
    } finally {
      this.downloading = false
    }
  }

  /** 打开升级包缓存目录（排障用） */
  openUpdatesDir(): void {
    spawn('explorer.exe', [updatesDir()], { detached: true, stdio: 'ignore' }).unref()
  }

  // ----- 调度与状态 -----

  private scheduleAutoCheck(delayMs = this.config.intervalHours * 3600_000, reason = 'interval'): void {
    this.dispose()
    if (!this.config.enabled) return
    if (this.state.form === 'dev') return
    this.checkTimer = setTimeout(() => {
      this.scheduleAutoCheck()
      void this.check(reason)
    }, delayMs)
  }

  private setPhase(phase: UpdatePhase, error = ''): void {
    this.state.phase = phase
    if (error) this.state.error = error
    else if (phase !== 'error') this.state.error = ''
    this.emit()
  }

  private emit(): void {
    this.state.config = { ...this.config }
    if (this.broadcast) this.broadcast(this.state)
  }

  /** 测试用：覆盖广播目标 */
  setBroadcastForTest(fn: ((st: UpdateState) => void) | null): void {
    this.broadcast = fn
  }
}

export const updater = new Updater()

/** 主窗口广播（index.ts 里接上 mainWindow） */
export function bindUpdaterBroadcast(getWindows: () => BrowserWindow[]): void {
  updater.bindBroadcast((st) => {
    for (const w of getWindows()) {
      if (!w.isDestroyed()) w.webContents.send('pf:update-state', st)
    }
  })
}
