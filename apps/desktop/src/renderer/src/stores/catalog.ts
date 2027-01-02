/**
 * P7 影视发现与片源聚合（Pinia）
 *
 * 职责：CMS 源站管理、聚合搜索、详情拉取、收藏合并与手动补充片源；
 * 播放复用 player store（task.create → playTask 跨页起播）。
 * 海报统一走 core /pic 透传（防盗链 Referer + 浏览器 UA）。
 */
import { defineStore } from 'pinia'
import {
  RpcMethod,
  type CatalogCard,
  type CatalogDetail,
  type CatalogEpisode,
  type CatalogEpisodeGroup,
  type CatalogSource,
  type CatalogSourcePreset,
  type CatalogStats,
  type CacheSummary,
  type Favorite,
  type FavoriteAutoscanStatus,
  type FavoriteRefreshItem,
  type FavoriteSource,
  type PlayHistoryItem,
  type PreparedTaskPlayback,
  type SavedSeriesOrigin,
  type SeriesPrefetchStatus,
  type SourceProbeResult,
  type Task,
  type TmdbInfo,
  type WatchProgress
} from '@polyframe/shared'
import { usePlayerStore } from './player'

/** 单次 RPC 导入/测速的批大小（服务端并发 12，单批一轮探测 ≤ 4s，避免 RPC 超时） */
const PROBE_BATCH = 12

/** 播放源检测结果有效期（同一片源 12 小时内不重复探测；与本地持久化缓存共用） */
const SOURCE_PROBE_TTL = 12 * 60 * 60 * 1000

/** 播放源检测缓存项（catalog.source.probe 结果 + 本机探测时间） */
export interface SourceProbeInfo extends SourceProbeResult {
  at: number
}

function sourceProbeKey(s: { api: string; vodId: string }): string {
  return `${s.api}|${s.vodId}`
}

/* ==========================================================================
   播放页片源列表 / 探测结果本地缓存（localStorage）
   --------------------------------------------------------------------------
   播放页每次起播都会重查一遍站内搜索并逐个探测片源（站点多时要几十秒）。
   把「片名|年份 → 聚合片源列表」与「api|vodId → 可播性/最高分辨率」落盘：
     · 列表在 TTL 内直接复用，不再发起 catalog.search；
     · 探测结果同步复用，不再出现长时间「检测片源…」；
     · 过期列表先渲染再后台静默刷新；用户手动「刷新」走 force 绕过缓存。
   ========================================================================== */
const PLAY_SOURCES_CACHE_KEY = 'pf.play.sources.v1'
const PLAY_SOURCES_CACHE_TTL = 24 * 60 * 60 * 1000
const PLAY_SOURCES_CACHE_MAX = 80

const SOURCE_PROBES_CACHE_KEY = 'pf.play.probes.v1'
const SOURCE_PROBES_CACHE_MAX = 600

interface PlaySourcesCacheEntry {
  at: number
  sources: PlaySourceRef[]
}

function readPlaySourcesCache(
  key: string
): { sources: PlaySourceRef[]; at: number; expired: boolean } | null {
  try {
    const raw = localStorage.getItem(PLAY_SOURCES_CACHE_KEY)
    if (!raw) return null
    const data = JSON.parse(raw) as Record<string, PlaySourcesCacheEntry>
    const entry = data?.[key]
    if (!entry || !Array.isArray(entry.sources) || !entry.sources.length) return null
    const at = Number(entry.at) || 0
    // 旧缓存里可能还是「（无插播广告）」标注，读取时统一精简为「（无广）」
    const sources = entry.sources.map((s) =>
      s?.siteName?.includes('无插播广告')
        ? { ...s, siteName: s.siteName.replace(/（无插播广告）/g, '（无广）') }
        : s
    )
    return { sources, at, expired: Date.now() - at > PLAY_SOURCES_CACHE_TTL }
  } catch {
    return null
  }
}

function writePlaySourcesCache(key: string, sources: PlaySourceRef[]): void {
  if (!key || !sources.length) return
  try {
    const raw = localStorage.getItem(PLAY_SOURCES_CACHE_KEY)
    const data = (raw ? JSON.parse(raw) : {}) as Record<string, PlaySourcesCacheEntry>
    const now = Date.now()
    const next: Record<string, PlaySourcesCacheEntry> = {}
    const others = Object.entries(data ?? {})
      .filter(
        ([k, v]) =>
          k !== key &&
          !!v &&
          Array.isArray(v.sources) &&
          now - (Number(v.at) || 0) <= PLAY_SOURCES_CACHE_TTL
      )
      .sort((a, b) => (Number(b[1].at) || 0) - (Number(a[1].at) || 0))
      .slice(0, PLAY_SOURCES_CACHE_MAX - 1)
    for (const [k, v] of others) next[k] = v
    next[key] = { at: now, sources }
    localStorage.setItem(PLAY_SOURCES_CACHE_KEY, JSON.stringify(next))
  } catch {
    // 配额满/隐私模式：缓存是纯优化，写失败不影响功能
  }
}

function readSourceProbesCache(): Record<string, SourceProbeInfo> {
  try {
    const raw = localStorage.getItem(SOURCE_PROBES_CACHE_KEY)
    if (!raw) return {}
    const data = JSON.parse(raw) as Record<string, SourceProbeInfo>
    if (!data || typeof data !== 'object') return {}
    const now = Date.now()
    const out: Record<string, SourceProbeInfo> = {}
    for (const [key, value] of Object.entries(data)) {
      if (!value || typeof value !== 'object' || typeof value.at !== 'number') continue
      if (now - value.at > SOURCE_PROBE_TTL) continue
      out[key] = value
    }
    return out
  } catch {
    return {}
  }
}

function writeSourceProbesCache(probes: Record<string, SourceProbeInfo>): void {
  try {
    const now = Date.now()
    const entries = Object.entries(probes)
      .filter(([, value]) => value && now - value.at <= SOURCE_PROBE_TTL)
      .sort((a, b) => b[1].at - a[1].at)
      .slice(0, SOURCE_PROBES_CACHE_MAX)
    localStorage.setItem(SOURCE_PROBES_CACHE_KEY, JSON.stringify(Object.fromEntries(entries)))
  } catch {
    // 同上：纯优化缓存
  }
}

/** 分辨率展示：统一用高度 + P（如 1080P、960P、608P；无高度时退回原画） */
export function formatSourceResolution(p: {
  maxHeight?: number | null
  width?: number | null
  height?: number | null
  resolution?: string | null
}): string {
  const h = p.height ?? p.maxHeight ?? 0
  if (h > 0) return `${h}P`
  if (p.resolution) {
    const m = /x(\d+)/i.exec(p.resolution)
    if (m) return `${m[1]}P`
    return p.resolution
  }
  return '原画'
}

/**
 * 翻页追加去重（P43）。内核每页现算聚合表，跨页没有记忆：站内更新流抖动、
 * 翻页时合并同一作品的片源，保留已有卡片的位置与封面。
 */
export function mergeCards(base: CatalogCard[], extra: CatalogCard[]): CatalogCard[] {
  if (!extra.length) return base
  const positions = new Map(base.map((c, index) => [c.key, index]))
  const out = base.slice()
  for (const c of extra) {
    const index = positions.get(c.key)
    if (index === undefined) {
      positions.set(c.key, out.length)
      out.push(c)
      continue
    }
    const previous = out[index]
    const refs = new Set(previous.entries.map((entry) => JSON.stringify([entry.api, entry.vodId])))
    const entries = previous.entries.slice()
    for (const entry of c.entries) {
      const key = JSON.stringify([entry.api, entry.vodId])
      if (refs.has(key)) continue
      refs.add(key)
      entries.push(entry)
    }
    out[index] = {
      ...previous,
      entries: orderSourcesAdFreeFirst(entries),
      sourceCount: new Set(entries.map((entry) => entry.api)).size,
      poster: previous.poster || c.poster,
      remarks: previous.remarks || c.remarks
    }
  }
  return out
}

// ---- P27 起播预算：宁可早点告诉用户「这个源不行」，也别让转圈转一分钟 ----

/** 单站详情（拉剧集列表）最长等待 */
const BOOT_DETAIL_MS = 9_000
/** 限制同时试播的站点数，单个慢站不会耗尽其余站点的等待时间。 */
const BOOT_SOURCE_CONCURRENCY = 4
/** 建任务 + 起播最长等待 */
const BOOT_TASK_MS = 12_000
/** 一次点击的总预算（超过就带着已收集的原因报错，用户可以重试/换片） */
const BOOT_BUDGET_MS = 26_000

/** 起播阶段（首页覆盖层按它显示人话） */
export interface BootState {
  /** 卡片 key（首页据此给对应卡片盖覆盖层） */
  key: string
  title: string
  phase: 'detail' | 'task' | 'start'
  /** 当前尝试第几个片源（1-based） */
  attempt: number
  attempts: number
  startedAt: number
}

interface BootCandidate {
  task: Task
  title: string
  episodes: CatalogEpisode[]
  episodeIndex: number
  context: Partial<PlayContext>
}

interface HistoryPlayback {
  item: PlayHistoryItem
  groups: CatalogEpisodeGroup[]
  position: number
}

function normalizedLabel(value: string): string {
  return value.normalize('NFKC').replace(/\s+/g, '').toLowerCase()
}

function episodeNumber(name: string): number | undefined {
  const match = normalizedLabel(name).match(/^(?:第|ep?|episode)?(\d{1,4})(?:集|话|期|回)?$/)
  return match ? Number(match[1]) : undefined
}

function episodeIndexFor(episodes: CatalogEpisode[], url: string, episodeName: string): number {
  const byUrl = episodes.findIndex((episode) => episode.url === url)
  if (byUrl >= 0) return byUrl
  const name = normalizedLabel(episodeName || '')
  if (!name) return -1
  const byName = episodes.findIndex((episode) => normalizedLabel(episode.name || '') === name)
  if (byName >= 0) return byName
  const number = episodeNumber(name)
  return number === undefined
    ? -1
    : episodes.findIndex((episode) => episodeNumber(episode.name || '') === number)
}

export function parseHistoryGroups(raw: string): CatalogEpisodeGroup[] {
  try {
    const groups: unknown = JSON.parse(raw || '[]')
    if (!Array.isArray(groups)) return []
    return groups.filter(
      (group): group is CatalogEpisodeGroup =>
        !!group && Array.isArray(group.episodes) && group.episodes.length > 0
    )
  } catch {
    return []
  }
}

/** 源站显示名带「（无广）」标注即视为无广源（兼容旧标注「无插播广告」） */
export function isAdFreeSource(siteName?: string | null): boolean {
  return !!siteName && (siteName.includes('无广') || siteName.includes('无插播广告'))
}

/**
 * 视频源优先使用无广源：稳定排序，无广源排前、其余保持原顺序；
 * pinned 指定的当前源固定排第一（播放页切换列表用，不能因为重排把当前源挤走）。
 */
export function orderSourcesAdFreeFirst<T extends { siteName?: string | null }>(
  list: T[],
  pinned?: T
): T[] {
  const rest = pinned ? list.filter((item) => item !== pinned) : list
  const adFree = rest.filter((item) => isAdFreeSource(item.siteName))
  const others = rest.filter((item) => !isAdFreeSource(item.siteName))
  return pinned ? [pinned, ...adFree, ...others] : [...adFree, ...others]
}

function cardSources(card: CatalogCard): PlaySourceRef[] {
  const list = (card.entries ?? []).map(({ siteName, api, vodId, sourceId }) => ({
    siteName,
    api,
    vodId,
    sourceId
  }))
  return orderSourcesAdFreeFirst(list)
}

/* ==========================================================================
   首页数据本地缓存（stale-while-revalidate）
   --------------------------------------------------------------------------
   首页「全部影片」是并发 fan-out 到各采集站，冷启动一次要几百毫秒到数秒。
   把**默认条件的第一页**落 localStorage：
     · TTL 内直接吃缓存，完全不联网（用户看到的就是「打开即有」）；
     · 过期了仍然先渲染缓存（不出骨架屏），再后台静默拉一次覆盖；
     · 任何生效中的筛选/搜索都不进缓存，避免串味。
   ========================================================================== */
const HOME_CACHE_KEY = 'pf.home.cards.v1'
/** 缓存有效期 30 分钟：超过后先出旧数据，再由调用方静默刷新 */
const HOME_CACHE_TTL_MS = 30 * 60 * 1000

interface HomeCardsCache {
  at: number
  cards: CatalogCard[]
  hasMore: boolean
  page: number
  failures: string[]
  stats?: CatalogStats | null
}

export function readHomeCache(): (HomeCardsCache & { expired: boolean }) | null {
  try {
    const raw = localStorage.getItem(HOME_CACHE_KEY)
    if (!raw) return null
    const data = JSON.parse(raw) as HomeCardsCache
    if (!Array.isArray(data.cards) || !data.cards.length) return null
    return { ...data, expired: Date.now() - (data.at || 0) > HOME_CACHE_TTL_MS }
  } catch {
    return null
  }
}

export function writeHomeCache(snapshot: Omit<HomeCardsCache, 'at'>): void {
  try {
    localStorage.setItem(HOME_CACHE_KEY, JSON.stringify({ at: Date.now(), ...snapshot }))
  } catch {
    // 配额满/隐私模式：缓存是纯优化，写失败不影响功能
  }
}

/** 与内核 history_key 同构：同源（api + vodId）视为同一部片的历史 */
function historyKeyForSource(src: PlaySourceRef): string {
  const api = (src.api ?? '').trim().toLowerCase().replace(/\/+$/, '')
  const vodId = (src.vodId ?? '').trim()
  return api && vodId ? `vod|${api}|${vodId}` : ''
}

// ---- 系列（季）：把片名拆成「基础片名 + 季号」，供侧栏自动聚合同系列其它季 ----

/** 片名尾部的画质/音轨标记（与内核 cms::variant_tag 同口径）：拆季前先剥掉 */
const VARIANT_TAIL_RE =
  /[（(【\[]\s*(?:国语版?|粤语版?|普通话版?|国粤双语|中字|双语|繁中|简中|高清|超清|蓝光|hdr|hd|fhd|uhd|4k|8k|2160p|1080p|720p|480p|bluray|web-?dl|hdtv)\s*[）)】\]]$/i

/** 同上，但不带括号、只用空格分隔的写法（如「某剧 第二季 4K」） */
const VARIANT_WORD_RE =
  /(?:^|[\s·:—_-])(?:国语版?|粤语版?|普通话版?|国粤双语|中字|双语|繁中|简中|高清|超清|蓝光|hdr|hd|fhd|uhd|4k|8k|2160p|1080p|720p|480p|bluray|web-?dl|hdtv)$/i

function stripVariantTail(text: string): string {
  for (;;) {
    if (VARIANT_TAIL_RE.test(text)) text = text.replace(VARIANT_TAIL_RE, '').trim()
    else if (VARIANT_WORD_RE.test(text)) text = text.replace(VARIANT_WORD_RE, '').trim()
    else return text
  }
}

/** 季标记：第二季 / 第2季 / 第2部 / Season 2 / S02 */
const SEASON_TAIL_RE = /(.*?)(?:第\s*([一二三四五六七八九十百零两0-9]{1,3})\s*[季部]|season\s*([0-9]{1,2})|s\s*([0-9]{1,2}))$/i

const CN_DIGIT = '零一二三四五六七八九'

/** 季号（阿拉伯数字或中文数字）；识别不出来返回 0 */
function seasonNumber(raw: string): number {
  const text = raw.trim().replace(/两/g, '二')
  if (/^\d+$/.test(text)) return Number(text)
  if (text.includes('十')) {
    const [tens, ones] = text.split('十')
    const t = tens ? CN_DIGIT.indexOf(tens) : 1
    const o = ones ? CN_DIGIT.indexOf(ones) : 0
    return t >= 0 && o >= 0 ? t * 10 + o : 0
  }
  const n = CN_DIGIT.indexOf(text)
  return n > 0 ? n : 0
}

/** 片名归一：与内核 normalize_name 的去重口径一致（全半角/大小写/标点空白都不算差异） */
export function titleKey(name: string): string {
  return name.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
}

/**
 * 拆出「基础片名 + 季号」；没有季标记返回 null。
 * 例：`凡人修仙传 第二季（国语版）` → base=凡人修仙传 season=2 label=第2季
 */
export function parseSeason(name: string): { base: string; season: number; label: string } | null {
  const text = stripVariantTail(name.normalize('NFKC').trim())
  const m = text.match(SEASON_TAIL_RE)
  if (!m) return null
  const season = seasonNumber((m[2] ?? m[3] ?? m[4] ?? '').trim())
  if (!season || season > 99) return null
  const base = m[1].trim()
  return base ? { base, season, label: `第${season}季` } : null
}

function preferredGroupFirst(groups: CatalogEpisodeGroup[], preferred: number): number[] {
  const indexes = groups.map((_, index) => index)
  return groups[preferred] ? [preferred, ...indexes.filter((index) => index !== preferred)] : indexes
}

/** 用户主动取消（与「失败」区分：取消不该弹错误提示） */
export class BootCancelled extends Error {
  constructor() {
    super('已取消起播')
    this.name = 'BootCancelled'
  }
}

/**
 * 给 Promise 套一个硬超时。
 * 内核的 fetch_text 单次可以挂 30s 以上（多站聚合 × 重试），
 * 不设上限时 UI 只能无限等待；这里到点就放弃这次尝试，换下一个片源。
 */
function withTimeout<T>(p: Promise<T>, ms: number, label: string): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const budget = Math.max(600, ms)
    const timer = window.setTimeout(() => {
      reject(new Error(`${label}超时（${Math.round(budget / 1000)}s 无响应）`))
    }, budget)
    p.then(
      (v) => {
        window.clearTimeout(timer)
        resolve(v)
      },
      (e: unknown) => {
        window.clearTimeout(timer)
        reject(e instanceof Error ? e : new Error(String(e)))
      }
    )
  })
}

function bootFailure(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error)
  const status = message.match(/\bHTTP\s+(\d{3})\b/)?.[1]
  if (status === '404' || status === '410') return `播放地址失效（HTTP ${status}）`
  if (status === '403') return '源站拒绝访问（HTTP 403）'
  if (status) return `源站返回 HTTP ${status}`
  if (message.includes('超时')) return '连接超时'
  if (message.includes('请求失败')) return '连接源站失败'
  return message.replace(/https?:\/\/\S+/g, '').trim().slice(0, 96) || '线路不可用'
}

/** P9 分类浏览大类（与服务端 category_matches 关键词一致） */
export const CATEGORIES = ['电影', '剧集', '动漫', '综艺'] as const

/**
 * P20 播放上下文：起播方（详情弹层 / 收藏 / 继续观看）带过来的影片信息，
 * 播放页侧栏据此展示标题、简介、剧集与来源。
 *
 * 为什么不让播放页自己回源查：采集站详情要按 api+vodId 重新拉一遍（P19 虽有缓存，
 * 但收藏/网盘/直链场景根本没有 api），起播方手里现成有，传一次最省事也最可靠。
 */
export interface PlayContext {
  title: string
  /** 当前集名（随选集更新） */
  subtitle?: string
  poster?: string
  content?: string
  year?: string
  typeName?: string
  remarks?: string
  area?: string
  actor?: string
  director?: string
  /** 来源站名 / 收藏来源描述 */
  siteName?: string
  /** 采集站 api + vodId（有则侧栏可回源换线路；收藏/直链为空） */
  api?: string
  vodId?: string
  /** 全部线路分组（侧栏「线路」切换用；无则空数组） */
  groups: CatalogEpisodeGroup[]
  /** 当前队列所属分组下标 */
  groupIndex: number
  /** P22 同一部片的其它站条目（侧栏「片源」下拉跨站换源用） */
  sources: PlaySourceRef[]
  /** 当前片源在 sources 中的下标 */
  sourceIndex: number
  favoriteId?: string
  /** 续播换源后仍更新用户点击的那条历史。 */
  historyKey?: string
  resumedFromUrl?: string
  /** P75 TMDB 评分/海报/简介补充（详情弹层起播时带过来，供侧栏兜底） */
  tmdb?: TmdbInfo
  /** 起播时刻（列表排序/调试用） */
  startedAt: number
}

/** P22 播放页可切换的片源（聚合卡片里的单站条目） */
export interface PlaySourceRef {
  siteName: string
  api: string
  vodId: string
  sourceId?: string
}

/** 同系列的一季（侧栏「系列」胶囊；sources = 该季在各站的条目，当前所在站排第一） */
export interface PlaySeasonRef {
  season: number
  /** 显示名：第1季 / 第2季 */
  label: string
  /** 站点原始片名（tooltip） */
  name: string
  year?: string
  sources: PlaySourceRef[]
}

/** P11 地区筛选项（value 为多候选关键词，用 | 连接，与服务端 area_matches 一致） */
export const AREAS: ReadonlyArray<{ label: string; value: string }> = [
  { label: '大陆', value: '大陆|内地' },
  { label: '香港', value: '香港|港' },
  { label: '台湾', value: '台湾|台' },
  { label: '美国', value: '美国|美' },
  { label: '韩国', value: '韩国|韩' },
  { label: '日本', value: '日本|日' },
  { label: '英国', value: '英国|英' },
  { label: '泰国', value: '泰国' }
]

export const useCatalogStore = defineStore('catalog', {
  state: () => ({
    sources: [] as CatalogSource[],
    sourcesLoading: false,
    // ---- 预设库 / 批量导入 ----
    presetsLoading: false,
    presetVersion: 0,
    presetTotal: 0,
    presetInstalled: 0,
    /** 本机缺失的预设行（`名称$URL`，供同步时按批提交） */
    presetMissing: [] as string[],
    /** 最近一次导入的人类可读摘要 */
    lastImportSummary: '',
    // ---- 搜索 ----
    query: '',
    lastQuery: '',
    searching: false,
    searchSeq: 0,
    cards: [] as CatalogCard[],
    /** 搜索失败/无结果的站名列表（源站健康提示） */
    searchFailures: [] as string[],
    /** P19 上次搜索的缓存摘要（来自缓存/回退旧数据的源站数） */
    searchCache: null as CacheSummary | null,
    // ---- 详情弹层 ----
    detail: null as CatalogDetail | null,
    detailLoading: false,
    /** 换源软加载：详情头部（海报/简介）保持不动，仅下方片源/剧集区刷新 */
    detailSwitching: false,
    detailError: '',
    /** 聚合卡片快照（详情弹层里做「换源」用；离开弹层清空） */
    detailCard: null as CatalogCard | null,
    /** 详情弹层片源列表的自动检测进行中（可播性 + 最高分辨率） */
    detailProbing: false,
    detailProbeSeq: 0,
    /** 正在播放的集（防重复点击） */
    playingKey: '',
    /**
     * 起播序号：用户连点多个视频时，只有最后一次点击的结果有效。
     * task.create 在源站慢时要几秒到几十秒，期间每次点击都会建一个任务并启动预取，
     * 十几个并发任务会把 CDN 打满 → 后面几次创建反而超时（表现为「点几个就播不了」）。
     */
    playSeq: 0,
    /**
     * P27 起播进度（首页卡片覆盖层用）：有值 = 正在为这次点击找线路/建任务。
     * phase 分档是为了让用户知道「卡在哪一步」，而不是一个转圈转 40 秒。
     */
    boot: null as BootState | null,
    /** 取消序号：用户点「取消」后自增，正在跑的起播循环看到它就不再往下试 */
    bootSeq: 0,
    // ---- 收藏 ----
    favorites: [] as Favorite[],
    /** 弹层中的收藏片源列表 */
    favoriteSources: [] as FavoriteSource[],
    activeFavoriteId: '',
    sourcesLoadingFor: '' as string,
    /**
     * P33 全部收藏的片源快照（favoriteId → sources）。
     * 媒体库要把任务归到「视频」，必须知道每个收藏的剧集 URL 与各站封面。
     */
    sourcesByFav: {} as Record<string, FavoriteSource[]>,
    sourcesLoadingAll: false,
    manualUrls: '',
    // ---- P9 分类浏览 / 更新流（吸收 GYING） ----
    catCards: [] as CatalogCard[],
    catFailures: [] as string[],
    /** P19 上次分类/更新流的缓存摘要 */
    catCache: null as CacheSummary | null,
    catCategory: '' as '' | (typeof CATEGORIES)[number],
    catYear: '',
    /** P11 地区筛选（服务端 vod_area 包含匹配；空 = 全部） */
    catArea: '',
    /** P11 排序：time = 更新时间降序（默认）；hot = 收录站数降序（热门榜） */
    catSort: 'time' as 'time' | 'hot',
    /** >0 = 最近 N 小时更新流（苹果CMS h 参数）；0 = 全量翻页 */
    catHours: 0,
    catPage: 0,
    catHasMore: false,
    catLoading: false,
    /** P43 请求序号：并发时只认最后一次，避免慢回来的旧请求覆盖新条件 */
    catSeq: 0,
    // ---- P9 剧集连播队列 ----
    queue: [] as CatalogEpisode[],
    queueIndex: -1,
    queueTitle: '',
    /** 队列来源收藏 id（非空 = 进度随集推进） */
    queueFavoriteId: '',
    /** P20 播放页侧栏的影片上下文（手动直链播放时为 null） */
    playCtx: null as PlayContext | null,
    /**
     * 播放源自动补全（侧栏「片源」下拉）：上次成功同步的 `片名|年份` 与进行中标记。
     * 没有它时，播放页只拿得到「起播时那一张聚合卡片」的片源快照 ——
     * 换集/收藏/历史起播就只有 1 个片源，下拉永远是灰的。
     */
    playSourcesFor: '',
    playSourcesLoading: false,
    playSourcesSeq: 0,
    /**
     * 播放源自动检测：`api|vodId` → 可播性 + 最高支持分辨率。
     * 播放时自动探测，不可用的源从 `playCtx.sources` 剔除；同时供下拉显示分辨率。
     */
    sourceProbes: readSourceProbesCache() as Record<string, SourceProbeInfo>,
    sourceProbing: false,
    sourceProbeSeq: 0,
    /** 当前片被自动剔除的不可用片源数（侧栏提示用） */
    playSourcesRemoved: 0,
    /** 侧栏「系列」：同系列各季（按片名自动搜索聚合） */
    playSeasons: [] as PlaySeasonRef[],
    playSeasonsLoading: false,
    playSeasonsSeq: 0,
    /** 已聚合的系列键（titleKey(基础片名)；空 = 尚未加载） */
    playSeasonsFor: '',
    /** P46 当前剧集的预缓存窗口状态（起播后由内核回传，侧栏展示 + 5s 刷新） */
    prefetch: null as SeriesPrefetchStatus | null,
    // ---- P9 观看进度 / 继续观看 ----
    nowPlaying: null as { favoriteId: string; episodeName: string; episodeUrl: string } | null,
    continueWatching: [] as WatchProgress[],
    /** 续播定位（秒；0 = 不 seek），PlayerView 在 canplay 后消费 */
    pendingSeek: 0,
    // ---- P9 追更 ----
    refreshing: false,
    /** 每收藏新增集数徽章（打开片源弹层时清除） */
    favUpdates: {} as Record<string, number>,
    // ---- P11 追更后台巡检状态 ----
    autoscan: null as FavoriteAutoscanStatus | null,
    // ---- P15 源站健康巡检 ----
    /** 最近一次全量测速发现的失效站（启用中的）id；一键停用后清空 */
    deadIds: [] as string[],
    deadNames: [] as string[],
    disablingDead: false,
    // ---- P11 TMDB 评分增强 ----
    tmdbKey: '',
    /** 详情弹层评分缓存（name|year → info），避免重复请求 */
    tmdbCache: {} as Record<string, TmdbInfo>
  }),

  getters: {
    enabledCount: (s) => s.sources.filter((x) => x.enabled).length,
    /** 连播：下一集（无则空串） */
    nextEpisode: (s) => (s.queueIndex >= 0 ? (s.queue[s.queueIndex + 1] ?? null) : null),
    /** 连播：上一集（首集/无队列时 null） */
    prevEpisode: (s) => (s.queueIndex > 0 ? (s.queue[s.queueIndex - 1] ?? null) : null),
    /** 当前集（无则 null） */
    currentEpisode: (s) => (s.queueIndex >= 0 ? (s.queue[s.queueIndex] ?? null) : null),
    /** P20 侧栏线路分组（空数组 = 单线路/无剧集信息） */
    playGroups: (s) => s.playCtx?.groups ?? [],
    /**
     * 侧栏「系列」胶囊：只给与当前片同系列的季。
     * 换片瞬间上一次的聚合结果还留在 state 里，键对不上就不展示（避免出现别的剧的季）。
     */
    seasonList: (s) => {
      const title = s.playCtx?.title ?? ''
      const base = parseSeason(title)?.base ?? title
      return s.playSeasonsFor && s.playSeasonsFor === titleKey(base) ? s.playSeasons : []
    },
    /** 继续观看：已看过一段（>15s）且未接近片尾（<30s）才提示续播定位 */
    continueItems: (s) =>
      s.continueWatching.filter((w) => w.durationSec > 0 && w.positionSec > 15)
  },

  actions: {
    rpc(method: string, params?: unknown): Promise<unknown> {
      return usePlayerStore().rpc(method, params)
    },

    /** 海报经 core /pic 透传（token 未就绪时回退直连） */
    posterUrl(u?: string | null): string {
      if (!u) return ''
      const p = usePlayerStore()
      if (p.proxyPort && p.proxyToken) {
        return `http://127.0.0.1:${p.proxyPort}/pic/${p.proxyToken}?u=${encodeURIComponent(u)}`
      }
      return u
    },

    // ---------- P9 分类浏览 / 更新流（吸收 GYING） ----------

    /** 拉分类/更新流（reset=true 第一页，否则加载下一页追加） */
    async loadCategory(reset = true) {
      // P43：改成「最后一次请求生效」，不再「加载中就直接丢弃」。
      // 旧写法 `if (catLoading) return` 会把「加载过程中改筛选条件」的那次请求静默吞掉，
      // 界面停在上一条件的结果上 —— 用户看到的就是「这个条件只有这么点片子」。
      const seq = ++this.catSeq
      const pg = reset ? 1 : this.catPage + 1
      this.catLoading = true
      try {
        const r = (await this.rpc(RpcMethod.CatalogCategory, {
          pg,
          hours: this.catHours > 0 ? this.catHours : undefined,
          category: this.catCategory || undefined,
          year: this.catYear || undefined,
          area: this.catArea || undefined,
          sort: this.catSort
        })) as { cards: CatalogCard[]; failures: string[]; page: number; hasMore: boolean; cache?: CacheSummary }
        if (seq !== this.catSeq) return
        this.catPage = r.page
        this.catHasMore = r.hasMore
        this.catFailures = r.failures
        this.catCache = r.cache ?? null
        // P43：追加时按聚合键去重 —— 翻页重叠（站内排序抖动、忽略 pg 的站）会让同一条重复出现
        this.catCards = reset ? r.cards : mergeCards(this.catCards, r.cards)
      } finally {
        if (seq === this.catSeq) this.catLoading = false
      }
    },

    /** 改筛选条件（大类/年份/地区/排序/更新流）并回到第一页 */
    setCategoryFilter(patch: { category?: string; year?: string; area?: string; sort?: 'time' | 'hot'; hours?: number }) {
      if (patch.category !== undefined) this.catCategory = patch.category as typeof this.catCategory
      if (patch.year !== undefined) this.catYear = patch.year
      if (patch.area !== undefined) this.catArea = patch.area
      if (patch.sort !== undefined) this.catSort = patch.sort
      if (patch.hours !== undefined) this.catHours = patch.hours
      return this.loadCategory(true)
    },

    // ---------- P9 剧集连播队列 ----------

    setPlaybackQueue(
      episodes: CatalogEpisode[],
      index: number,
      title: string,
      favoriteId = '',
      ctx?: Partial<PlayContext>
    ) {
      const ep = episodes[index]
      if (!ep) return
      // 新上下文：片源列表要重新补齐（同一部片换了起播站点时 key 不变，必须清掉去重标记）
      this.playSourcesFor = ''
      this.sourceProbeSeq += 1
      this.sourceProbing = false
      this.playSourcesRemoved = 0
      this.queue = episodes.map((e) => ({ name: e.name, url: e.url }))
      this.queueIndex = index
      this.queueTitle = title
      this.queueFavoriteId = favoriteId
      this.playCtx = {
        groups: [],
        groupIndex: 0,
        sources: [],
        sourceIndex: 0,
        startedAt: Date.now(),
        ...ctx,
        title: ctx?.title || title,
        // 当前集名以实际起播的集为准（ctx 里的 subtitle 是上一个入口的残留）
        subtitle: ep.name
      }
      this.nowPlaying = favoriteId
        ? { favoriteId, episodeName: ep.name, episodeUrl: ep.url }
        : null
    },

    /** 入队起播：同组剧集整组进队，收藏入口继续追踪观看进度。 */
    async playFromQueue(
      episodes: CatalogEpisode[],
      index: number,
      title: string,
      favoriteId = '',
      ctx?: Partial<PlayContext>
    ) {
      const ep = episodes[index]
      if (!ep) return
      this.setPlaybackQueue(episodes, index, title, favoriteId, ctx)
      await this.playEpisode(ep.url, `${title} · ${ep.name}`)
      if (favoriteId && !usePlayerStore().privateMode) {
        await this.rpc(RpcMethod.CatalogFavoriteTouch, { id: favoriteId }).catch(() => {})
        await this.refreshFavorites().catch(() => {})
      }
    },

    /**
     * 切到队列第 index 集并起播（侧栏/详情弹层选集入口）。
     * 同集且正在播放时直接返回 —— 避免重复建任务导致播放中断。
     */
    async playAt(index: number, force = false): Promise<boolean> {
      const ep = this.queue[index]
      if (!ep) return false
      if (!force && index === this.queueIndex && usePlayerStore().playing) return false
      const prev = this.queueIndex
      this.queueIndex = index
      if (this.playCtx) this.playCtx.subtitle = ep.name
      if (this.queueFavoriteId) {
        this.nowPlaying = {
          favoriteId: this.queueFavoriteId,
          episodeName: ep.name,
          episodeUrl: ep.url
        }
      }
      try {
        await this.playEpisode(ep.url, `${this.queueTitle} · ${ep.name}`)
      } catch (e) {
        this.queueIndex = prev
        throw e
      }
      if (this.queueFavoriteId && !usePlayerStore().privateMode) {
        await this.rpc(RpcMethod.CatalogFavoriteTouch, { id: this.queueFavoriteId }).catch(() => {})
      }
      return true
    },

    /** 播下一集（ended 事件 / 「下一集」按钮）；返回是否还有下一集 */
    async playNext(): Promise<boolean> {
      if (this.queueIndex + 1 >= this.queue.length) return false
      return this.playAt(this.queueIndex + 1, true)
    },

    /**
     * 侧栏切线路（同一部片的另一个播放源分组）。
     * 按集名对齐：换线路尽量停在同集，找不到同名集再回到第一集。
     */
    async switchPlayGroup(gi: number): Promise<boolean> {
      const g = this.playCtx?.groups[gi]
      if (!g?.episodes.length) return false
      const curName = this.queue[this.queueIndex]?.name
      const idx = curName ? g.episodes.findIndex((e) => e.name === curName) : -1
      this.queue = g.episodes.map((e) => ({ name: e.name, url: e.url }))
      if (this.playCtx) this.playCtx.groupIndex = gi
      this.queueIndex = -1
      return this.playAt(idx >= 0 ? idx : 0, true)
    },

    /**
     * 从采集站详情构造播放上下文（详情弹层起播用；群组需与 groups 下标一致）。
     * sources 缺省时取聚合卡片快照（详情弹层场景），用于播放页跨站换源下拉。
     */
    contextFromDetail(
      detail: CatalogDetail,
      groupIndex = 0,
      sources?: PlaySourceRef[]
    ): Partial<PlayContext> {
      const groups = detail.groups
        .filter((g) => g.episodes.length)
        .map((g) => ({
          from: g.from,
          episodes: g.episodes.map((e) => ({ name: e.name, url: e.url }))
        }))
      const list: PlaySourceRef[] =
        sources ??
        (this.detailCard?.entries ?? []).map((e) => ({
          siteName: e.siteName,
          api: e.api,
          vodId: e.vodId,
          sourceId: e.sourceId
        }))
      const si = list.findIndex((s) => sameApi(s.api, detail.api) && s.vodId === detail.vodId)
      return {
        title: detail.name,
        poster: detail.poster,
        content: detail.content,
        year: detail.year,
        typeName: detail.typeName,
        remarks: detail.remarks,
        actor: detail.actor,
        director: detail.director,
        tmdb: detail.tmdb,
        // 源站名以聚合条目为准：内核反查不到源站时会退回 host:port，界面上很难看
        siteName: (si >= 0 ? list[si]?.siteName : '') || detail.siteName,
        api: detail.api,
        vodId: detail.vodId,
        groups,
        groupIndex: Math.max(0, Math.min(groupIndex, groups.length - 1)),
        sources: list,
        sourceIndex: si >= 0 ? si : 0
      }
    },

    /** 从收藏构造播放上下文（收藏列表只存影片级信息，线路由片源决定） */
    favoriteContext(favoriteId: string, siteName = '', groups: CatalogEpisodeGroup[] = []): Partial<PlayContext> {
      const fav = this.favorites.find((f) => f.id === favoriteId)
      return {
        title: fav?.name ?? '',
        poster: fav?.poster,
        content: fav?.content,
        year: fav?.year,
        typeName: fav?.typeName,
        remarks: fav?.remarks,
        siteName: siteName || (fav ? '收藏' : ''),
        groups,
        groupIndex: 0,
        favoriteId
      }
    },

    /** 清空队列与侧栏上下文（手动直链播放时调用） */
    clearQueue() {
      this.queue = []
      this.queueIndex = -1
      this.queueTitle = ''
      this.queueFavoriteId = ''
      this.nowPlaying = null
      this.playCtx = null
      this.playSourcesFor = ''
      this.playSeasons = []
      this.playSeasonsFor = ''
      this.sourceProbeSeq += 1
      this.sourceProbing = false
      this.playSourcesRemoved = 0
      this.pendingSeek = 0
      this.prefetch = null
    },

    /**
     * 直链/解析起播：只带一个标题，不假装有剧集信息。
     * 与「从未播放」的空态区分开 —— 正在放东西时侧栏不该提示「去发现页选集」。
     */
    setLooseContext(title: string, siteName = '直链播放') {
      const t = title.trim() || '直链播放'
      this.queue = []
      this.queueIndex = -1
      this.prefetch = null
      this.queueTitle = t
      this.queueFavoriteId = ''
      this.nowPlaying = null
      this.playSourcesFor = ''
      this.playSeasons = []
      this.playSeasonsFor = ''
      this.sourceProbeSeq += 1
      this.sourceProbing = false
      this.playSourcesRemoved = 0
      this.playCtx = {
        title: t,
        groups: [],
        groupIndex: 0,
        sources: [],
        sourceIndex: 0,
        startedAt: Date.now(),
        siteName
      }
    },

    // ---------- P9 观看进度 / 继续观看 ----------

    /** 播放进度上报（PlayerView timeupdate 节流调用；无收藏上下文时忽略） */
    async reportProgress(position: number, duration: number) {
      if (usePlayerStore().privateMode) return
      const ctx = this.nowPlaying
      if (!ctx || !Number.isFinite(duration) || duration <= 0) return
      await this.rpc(RpcMethod.CatalogFavoriteProgressSet, {
        favoriteId: ctx.favoriteId,
        episodeName: ctx.episodeName,
        episodeUrl: ctx.episodeUrl,
        position: Math.floor(position),
        duration: Math.floor(duration)
      }).catch(() => {})
    },

    async refreshContinueWatching() {
      const r = (await this.rpc(RpcMethod.CatalogProgressList, { limit: 20 })) as {
        items: WatchProgress[]
      }
      this.continueWatching = r.items
    },

    /** 续播：重建队列到记录的那一集并 seek 到记录位置 */
    async resumeProgress(item: WatchProgress) {
      // 续播定位：看过 >15s 且距片尾 >30s 才跳，否则从头播
      const nearEnd = item.durationSec > 0 && item.positionSec > item.durationSec - 30
      this.pendingSeek = item.positionSec > 15 && !nearEnd ? item.positionSec : 0
      const fav = this.favorites.find((f) => f.id === item.favoriteId)
      await this.playFromQueue(
        [{ name: item.episodeName, url: item.episodeUrl }],
        0,
        item.favoriteName,
        item.favoriteId,
        {
          title: item.favoriteName,
          poster: item.poster ?? fav?.poster,
          content: fav?.content,
          year: item.year ?? fav?.year,
          typeName: fav?.typeName,
          remarks: fav?.remarks,
          siteName: fav ? '收藏' : '',
          groups: [],
          groupIndex: 0,
          favoriteId: item.favoriteId
        }
      )
      await this.refreshContinueWatching().catch(() => {})
    },

    // ---------- P9 追更 ----------

    /** 检查收藏更新：回拉片源详情对比集数；id 缺省 = 全部收藏 */
    async refreshFavoriteUpdates(id?: string): Promise<FavoriteRefreshItem[]> {
      this.refreshing = true
      try {
        const r = (await this.rpc(RpcMethod.CatalogFavoriteRefresh, id ? { id } : {})) as {
          checked: number
          updated: FavoriteRefreshItem[]
        }
        for (const u of r.updated) {
          this.favUpdates[u.favoriteId] = (this.favUpdates[u.favoriteId] ?? 0) + u.added
        }
        if (!id) await this.refreshFavorites()
        return r.updated
      } finally {
        this.refreshing = false
      }
    },

    // ---------- P11 追更后台巡检 ----------

    /** 拉取后台巡检状态（run=true 时同步触发一轮） */
    async loadAutoScan(run = false) {
      const r = (await this.rpc(RpcMethod.CatalogFavoriteAutoscan, run ? { run: true } : {})) as FavoriteAutoscanStatus
      this.autoscan = r
      return r
    },

    /** 修改后台巡检间隔（小时；0 = 关闭，1–72） */
    async setAutoScanInterval(hours: number) {
      const r = (await this.rpc(RpcMethod.CatalogFavoriteAutoscan, { intervalHours: hours })) as FavoriteAutoscanStatus
      this.autoscan = r
      return r
    },

    // ---------- P11 TMDB 评分增强 ----------

    async loadTmdbKey() {
      const r = (await this.rpc(RpcMethod.CatalogTmdbGet)) as { key: string }
      this.tmdbKey = r.key
      return r.key
    },

    async saveTmdbKey(key: string) {
      const r = (await this.rpc(RpcMethod.CatalogTmdbSet, { key: key.trim() })) as { key: string }
      this.tmdbKey = r.key
    },

    /** 详情评分查询（带缓存；无 Key / 失败静默返回 null） */
    async lookupTmdb(name: string, year?: string): Promise<TmdbInfo | null> {
      const cacheKey = `${name}|${year ?? ''}`
      const hit = this.tmdbCache[cacheKey]
      if (hit) return hit.found ? hit : null
      try {
        const r = (await this.rpc(RpcMethod.CatalogTmdbLookup, { name, year: year || undefined })) as TmdbInfo
        this.tmdbCache[cacheKey] = r
        return r.found ? r : null
      } catch {
        return null
      }
    },

    // ---------- 源站管理 ----------

    async refreshSources() {
      this.sourcesLoading = true
      try {
        const r = (await this.rpc(RpcMethod.CatalogSourceList)) as { sources: CatalogSource[] }
        this.sources = r.sources
      } finally {
        this.sourcesLoading = false
      }
    },

    async addSource(name: string, api: string) {
      await this.rpc(RpcMethod.CatalogSourceAdd, { name, api })
      await this.refreshSources()
    },

    async updateSource(id: string, patch: { name?: string; enabled?: boolean }) {
      const r = (await this.rpc(RpcMethod.CatalogSourceUpdate, { id, ...patch })) as {
        source: CatalogSource
      }
      const i = this.sources.findIndex((s) => s.id === id)
      if (i >= 0) this.sources.splice(i, 1, r.source)
    },

    async removeSource(id: string) {
      await this.rpc(RpcMethod.CatalogSourceRemove, { id })
      this.sources = this.sources.filter((s) => s.id !== id)
    },

    /** 测速：返回延迟（失败抛错，调用方 toast） */
    async testSource(id: string): Promise<number> {
      const r = (await this.rpc(RpcMethod.CatalogSourceTest, { id })) as {
        probe: { ok: boolean; latencyMs?: number | null; error?: string }
      }
      if (!r.probe.ok) throw new Error(r.probe.error ?? '探测失败')
      await this.refreshSources()
      return r.probe.latencyMs ?? 0
    },

    // ---------- P8 预设库 / 批量导入 / 全量测速 ----------

    async loadPresetStat() {
      this.presetsLoading = true
      try {
        const r = (await this.rpc(RpcMethod.CatalogSourcePresets)) as {
          version: number
          total: number
          installed: number
          presets: CatalogSourcePreset[]
        }
        this.presetVersion = r.version
        this.presetTotal = r.total
        this.presetInstalled = r.installed
        this.presetMissing = r.presets.filter((p) => !p.installed).map((p) => `${p.name}$${p.api}`)
      } finally {
        this.presetsLoading = false
      }
    },

    /** 同步预设库：只补本机缺失项（按批探测入库，已存在的同 API 自动跳过） */
    async syncPresets(): Promise<{ added: number; failed: number }> {
      await this.loadPresetStat()
      const lines = this.presetMissing
      if (!lines.length) return { added: 0, failed: 0 }
      let added = 0
      let failed = 0
      for (let i = 0; i < lines.length; i += PROBE_BATCH) {
        const text = lines.slice(i, i + PROBE_BATCH).join('\n')
        const r = (await this.rpc(RpcMethod.CatalogSourceImport, {
          text,
          probe: true,
          builtin: true,
          enabled: true
        })) as { importedCount: number; failedCount: number }
        added += r.importedCount
        failed += r.failedCount
      }
      await Promise.all([this.refreshSources(), this.loadPresetStat()])
      return { added, failed }
    },

    /**
     * 批量导入：粘贴文本或订阅 URL。
     * 文本先按行切批（大清单不会被单次 RPC 拖超时），服务端逐条探测后入库。
     */
    async importSources(input: { text?: string; url?: string }): Promise<{
      importedCount: number
      skipped: number
      failedCount: number
      adultDropped: number
      failed: string[]
    }> {
      const sum = { importedCount: 0, skipped: 0, failedCount: 0, adultDropped: 0, failed: [] as string[] }
      if (input.url?.trim()) {
        const r = (await this.rpc(RpcMethod.CatalogSourceImport, {
          text: input.text ?? '',
          url: input.url.trim(),
          probe: true
        })) as {
          importedCount: number
          skipped: number
          failedCount: number
          adultDropped: number
          failed: Array<{ name: string; error: string }>
        }
        sum.importedCount += r.importedCount
        sum.skipped += r.skipped
        sum.failedCount += r.failedCount
        sum.adultDropped += r.adultDropped
        sum.failed.push(...r.failed.map((f) => `${f.name}（${f.error}）`))
      } else {
        const lines = (input.text ?? '')
          .split(/\r?\n/)
          .map((l) => l.trim())
          .filter((l) => l && !l.startsWith('#') && !l.startsWith('//'))
        if (!lines.length) return sum
        // 纯 JSON / Base58 订阅内容不切行，直接整段交给服务端解析
        const isJson = /^[[{]/.test(lines.join('').slice(0, 1))
        const batches = isJson ? [lines.join('\n')] : chunkLines(lines, PROBE_BATCH)
        for (const text of batches) {
          const r = (await this.rpc(RpcMethod.CatalogSourceImport, { text, probe: true })) as {
            importedCount: number
            skipped: number
            failedCount: number
            adultDropped: number
            failed: Array<{ name: string; error: string }>
          }
          sum.importedCount += r.importedCount
          sum.skipped += r.skipped
          sum.failedCount += r.failedCount
          sum.adultDropped += r.adultDropped
          sum.failed.push(...r.failed.map((f) => `${f.name}（${f.error}）`))
        }
      }
      await this.refreshSources()
      return sum
    },

    /** 全量测速：按批调用（每批 12 个并发），回写延迟后刷新列表。
     *  同时记录失效站（P15 一键停用入口）：deadIds 只含「当前启用中」的失效站。 */
    async probeAllSources(): Promise<{ ok: number; fail: number; dead: string[] }> {
      const ids = this.sources.map((s) => s.id)
      const enabledIds = new Set(this.sources.filter((s) => s.enabled).map((s) => s.id))
      const out = { ok: 0, fail: 0, dead: [] as string[] }
      const deadIds: string[] = []
      for (let i = 0; i < ids.length; i += PROBE_BATCH) {
        const r = (await this.rpc(RpcMethod.CatalogSourceProbeAll, {
          ids: ids.slice(i, i + PROBE_BATCH)
        })) as {
          ok: number
          fail: number
          results: Array<{ id: string; name: string; ok: boolean; error?: string | null }>
        }
        out.ok += r.ok
        out.fail += r.fail
        for (const x of r.results.filter((y) => !y.ok)) {
          out.dead.push(x.name)
          if (enabledIds.has(x.id)) deadIds.push(x.id)
        }
      }
      this.deadIds = deadIds
      this.deadNames = [...out.dead]
      await this.refreshSources()
      return out
    },

    /** P15 一键停用失效站（吸收 GYING 域名容灾原则：失效站留着只会拖慢聚合搜索）。
     *  只停用不删除，便于后续复查恢复。返回停用数量。 */
    async disableDeadSources(): Promise<number> {
      if (!this.deadIds.length) return 0
      this.disablingDead = true
      let n = 0
      try {
        for (const id of this.deadIds) {
          try {
            await this.updateSource(id, { enabled: false })
            n++
          } catch {
            /* 单个失败不阻断其余 */
          }
        }
        this.deadIds = []
        await this.refreshSources()
        return n
      } finally {
        this.disablingDead = false
      }
    },

    /** 忽略本次巡检结果（不停用） */
    dismissDead() {
      this.deadIds = []
      this.deadNames = []
    },

    // ---------- 搜索 / 详情 ----------

    async search(q?: string) {
      const kw = (q ?? this.query).trim()
      if (!kw) return
      const seq = ++this.searchSeq
      this.searching = true
      this.lastQuery = kw
      try {
        const r = (await this.rpc(RpcMethod.CatalogSearch, { q: kw, similar: true })) as {
          cards: CatalogCard[]
          failures: string[]
          cache?: CacheSummary
        }
        if (seq !== this.searchSeq) return
        this.cards = r.cards
        this.searchFailures = r.failures
        this.searchCache = r.cache ?? null
      } catch (error) {
        if (seq === this.searchSeq) throw error
      } finally {
        if (seq === this.searchSeq) this.searching = false
      }
    },

    /**
     * 拉单站详情（弹层；sourceId 用于回显站名；配置了 TMDB Key 时附带评分）。
     * soft=true（换源）：不整体重载——已有详情保持展示，只刷新片源/剧集区。
     */
    async loadDetail(api: string, vodId: string, sourceId?: string, soft = false) {
      if (soft) {
        this.detailSwitching = true
      } else {
        this.detailLoading = true
      }
      this.detailError = ''
      try {
        const r = (await this.rpc(RpcMethod.CatalogDetail, { api, vodId, sourceId })) as {
          detail: CatalogDetail
        }
        this.detail = r.detail
        // P11 TMDB 评分增强：拿到详情后异步补评分（不阻塞弹层）
        if (r.detail.name) {
          void this.lookupTmdb(r.detail.name, r.detail.year).then((info) => {
            if (info && this.detail && this.detail.name === r.detail.name) {
              this.detail = { ...this.detail, tmdb: info }
            }
          })
        }
      } catch (e) {
        this.detailError = (e as Error).message
      } finally {
        this.detailLoading = false
        this.detailSwitching = false
      }
    },

    /**
     * 打开聚合卡片详情：记住卡片（用于换源 chips），默认拉第一个站。
     * 对照 LibreTV「跨源同名聚合：展开即可比较和选择各来源」。
     */
    async openCardDetail(card: CatalogCard) {
      // Vue reactive Proxy 过不了 IPC，先深拷贝
      this.detailCard = JSON.parse(JSON.stringify(card)) as CatalogCard
      // 视频源优先使用无广源：详情默认打开无广源，片源 chips 也把无广源排前
      if (this.detailCard?.entries?.length) {
        this.detailCard.entries = orderSourcesAdFreeFirst(this.detailCard.entries)
      }
      const e = this.detailCard?.entries?.[0]
      if (!e) return
      // 详情弹层「片源」列表自动检测：可播性 + 最高支持分辨率（不可用的 chips 不展示）
      void this.probeDetailSources()
      await this.loadDetail(e.api, e.vodId, e.sourceId)
    },

    /**
     * 详情弹层片源列表自动检测：逐条探测可播性与最高支持分辨率。
     * 结果写入共享的 `sourceProbes`（与播放页同一份缓存，10 分钟有效）。
     */
    async probeDetailSources(force = false): Promise<void> {
      const entries = this.detailCard?.entries ?? []
      if (!entries.length) return
      const now = Date.now()
      if (force) {
        for (const e of entries) delete this.sourceProbes[sourceProbeKey(e)]
        writeSourceProbesCache(this.sourceProbes)
      }
      const pending = entries.filter((e) => {
        const p = this.sourceProbes[sourceProbeKey(e)]
        return !p || now - p.at > SOURCE_PROBE_TTL
      })
      if (!pending.length) return
      const seq = ++this.detailProbeSeq
      this.detailProbing = true
      try {
        const r = (await withTimeout(
          this.rpc(RpcMethod.CatalogSourceProbe, {
            sources: pending.map((e) => ({
              api: e.api,
              vodId: e.vodId,
              sourceId: e.sourceId,
              siteName: e.siteName
            })),
            episodeName: ''
          }),
          180_000,
          '检测片源'
        )) as { results: SourceProbeResult[] }
        if (seq !== this.detailProbeSeq) return
        const next = { ...this.sourceProbes }
        for (const res of r.results ?? []) {
          next[sourceProbeKey(res)] = { ...res, at: Date.now() }
        }
        this.sourceProbes = next
        writeSourceProbesCache(next)
      } catch {
        // 检测失败保留原列表，下次打开/刷新再试
      } finally {
        if (seq === this.detailProbeSeq) this.detailProbing = false
      }
    },

    /** 换源：同一部片切到另一站的详情（软加载，剧集/清晰度随之变化） */
    async switchDetailSource(entry: { api: string; vodId: string; sourceId?: string }) {
      if (!entry?.api || !entry.vodId) return
      await this.loadDetail(entry.api, entry.vodId, entry.sourceId, true)
    },

    closeDetail() {
      this.detail = null
      this.detailError = ''
      this.detailCard = null
      this.detailSwitching = false
      this.detailProbeSeq += 1
      this.detailProbing = false
    },

    // ---------- 播放 ----------

    /**
     * 静默拉详情（不写 detail / 不弹层）：点卡片直接起播、播放页换源都要用。
     * 普通查询使用详情缓存，历史续播可以要求本次回源。
     */
    async fetchDetail(api: string, vodId: string, sourceId?: string, refresh = false): Promise<CatalogDetail> {
      const request = this.rpc(RpcMethod.CatalogDetail, { api, vodId, sourceId, refresh })
      const r = (await (refresh ? withTimeout(request, BOOT_DETAIL_MS, '刷新剧集') : request)) as {
        detail: CatalogDetail
      }
      if (!r?.detail) throw new Error('详情为空')
      return r.detail
    },

    restoreSavedTaskContext({ task, series, history: savedHistory }: PreparedTaskPlayback): SavedSeriesOrigin | undefined {
      this.pendingSeek = 0
      const savedSource = series?.origin?.source
      const history = !savedSource || (savedHistory?.api && sameApi(savedHistory.api, savedSource.api)
        && savedHistory.vodId === savedSource.vodId) ? savedHistory : null
      if (!series && !history) {
        this.setLooseContext(task.title || '', '本地任务')
        return
      }

      const historyGroups = history ? parseHistoryGroups(history.groups) : []
      const historyGroupIndex = preferredGroupFirst(historyGroups, history?.groupIndex ?? 0)
        .find((index) => historyGroups[index].episodes.some((episode) => episode.url === task.url))
      const source = savedSource ?? (history?.api && history.vodId
        ? { api: history.api, vodId: history.vodId, siteName: history.siteName ?? '' }
        : undefined)
      const origin = source ? {
        ...series?.origin,
        source,
        line: series?.origin?.line ?? (historyGroupIndex === undefined ? undefined : historyGroups[historyGroupIndex].from),
        groupIndex: series?.origin?.groupIndex ?? historyGroupIndex
      } : undefined
      const savedEpisodes = series?.episodes ?? []
      let groupIndex = historyGroupIndex ?? 0
      let groups = historyGroupIndex === undefined ? [{
        from: origin?.line ?? '原始线路',
        episodes: savedEpisodes.map((ep) => ({ name: ep.name || `第${ep.index + 1}集`, url: ep.url }))
      }] : historyGroups
      let episodes = groups[groupIndex].episodes
      let index = episodes.findIndex((episode) => episode.url === task.url)
      if (index < 0) {
        index = savedEpisodes.findIndex((episode) => episode.index === series?.index)
        if (index >= 0) {
          episodes[index].url = task.url
        } else {
          groupIndex = 0
          index = 0
          episodes = [{ name: history?.episodeName || task.title || '当前集', url: task.url }]
          groups = [{ from: origin?.line ?? '原始线路', episodes }]
        }
      }
      const title = series?.title || history?.title || task.title || '本地任务'
      this.prefetch = null
      this.setPlaybackQueue(episodes, index, title, '', {
        poster: history?.poster,
        ...origin?.metadata,
        title,
        api: source?.api,
        vodId: source?.vodId,
        siteName: source?.siteName || '本地任务',
        groups,
        groupIndex,
        sources: source ? [source] : []
      })
      return origin
    },

    async loadSavedTaskDetail(task: Task, origin: SavedSeriesOrigin | undefined): Promise<void> {
      const player = usePlayerStore()
      const playback = player.playSeq
      const selection = this.playSeq
      const initial = this.playCtx
      const isCurrent = () => player.playSeq === playback && player.sourceTaskId === task.id
        && this.playSeq === selection && this.playCtx === initial
      void this.refreshPrefetchStatus(task.id, true)
      if (!origin || !initial) return
      const { source } = origin
      try {
        const detail = await withTimeout(this.fetchDetail(source.api, source.vodId, source.sourceId), BOOT_DETAIL_MS, '读取剧集详情')
        if (!isCurrent()) return
        const context = this.contextFromDetail({
          ...detail,
          poster: detail.poster ?? initial.poster,
          content: detail.content ?? initial.content,
          year: detail.year ?? initial.year,
          typeName: detail.typeName ?? initial.typeName,
          remarks: detail.remarks ?? initial.remarks,
          actor: detail.actor ?? initial.actor,
          director: detail.director ?? initial.director
        }, 0, [source])
        const groups = context.groups ?? []
        const preferred = groups[origin.groupIndex ?? -1]?.from === origin.line
          ? origin.groupIndex ?? -1
          : groups.findIndex((group) => group.from === origin.line)
        const exact = preferredGroupFirst(groups, preferred)
          .find((index) => groups[index].episodes.some((ep) => ep.url === task.url))
        const groupIndex = exact ?? (preferred >= 0 ? preferred : groups.length === 1 ? 0 : -1)
        const group = groups[groupIndex]
        const index = group ? episodeIndexFor(group.episodes, task.url, initial.subtitle ?? '') : -1
        if (index < 0) {
          this.playCtx = { ...initial, ...context, groups: initial.groups, groupIndex: initial.groupIndex }
          return
        }
        // The selected episode keeps the saved task URL while other episodes use the refreshed line.
        const episodes = group.episodes.map((episode, i) => i === index ? { ...episode, url: task.url } : episode)
        groups[groupIndex] = { ...group, episodes }
        this.setPlaybackQueue(episodes, index, detail.name, '', {
          ...initial, ...context, groups, groupIndex
        })
        await this.syncSeriesPrefetch(task.id)
      } catch {
        // Playback and the saved lineup remain usable while the source is unavailable.
      }
    },

    /** 点卡片直接起播：限制并行试播数，首个成功的线路接管播放。 */
    async playCard(card: CatalogCard, uiKey?: string): Promise<void> {
      if (this.boot) return
      const sources = cardSources(card)
      if (!sources.length) throw new Error('该片没有可用片源')
      // 打开即续播：同一片源看过就回到那一集与进度，不再固定从第一集开始
      const resume = await this.lookupHistoryResume(sources)
      await this.playCatalogSources(card.name, uiKey || card.key, sources, resume)
    },

    /**
     * 按「同源同片」找播放历史：key 与内核 history.record 同构（vod|api|vodId）。
     * 逐源试（卡片可能聚合多站），命中即返回；读失败当没有，绝不阻断正常起播。
     * 定位口径与「继续观看」一致：看过 >15s 且距片尾 >30s 才跳，否则从头。
     */
    async lookupHistoryResume(sources: PlaySourceRef[]): Promise<HistoryPlayback | undefined> {
      for (const src of sources) {
        const key = historyKeyForSource(src)
        if (!key) continue
        try {
          const r = (await this.rpc(RpcMethod.CatalogHistoryGet, { key })) as {
            item?: PlayHistoryItem | null
          }
          const item = r.item
          if (!item?.episodeUrl) continue
          const nearEnd = item.durationSec > 0 && item.positionSec > item.durationSec - 30
          const position = item.positionSec > 15 && !nearEnd ? item.positionSec : 0
          return { item, groups: parseHistoryGroups(item.groups), position }
        } catch {
          // 单源读历史失败：继续看下一个源
        }
      }
      return undefined
    },

    async resumeHistory(item: PlayHistoryItem, groups: CatalogEpisodeGroup[], position: number): Promise<void> {
      if (this.boot?.key === item.key) return
      const source = item.api && item.vodId && /^https?:\/\//i.test(item.api)
        ? { api: item.api, vodId: item.vodId, siteName: item.siteName || '历史片源' }
        : undefined
      this.cancelBoot()
      try {
        await this.playCatalogSources(item.title, item.key, source ? [source] : [], { item, groups, position })
      } catch (error) {
        if (!(error instanceof BootCancelled)) throw error
      }
    },

    async playCatalogSources(
      title: string,
      uiKey: string,
      initialSources: PlaySourceRef[],
      resume?: HistoryPlayback
    ): Promise<void> {
      const player = usePlayerStore()
      if (player.mode !== 'desktop') throw new Error('浏览器调试模式不支持')
      const playerSeq = player.playSeq
      const playIntent = ++this.playSeq
      const seq = ++this.bootSeq
      const failures: string[] = []
      const resumeFailures: string[] = []
      const triedUrls = new Set<string>()
      const deadline = Date.now() + BOOT_BUDGET_MS
      let sources = orderSourcesAdFreeFirst(initialSources)
      let order: number[] = []
      let cursor = 0
      let attempted = 0
      let accepting = true
      let selectCandidate: (candidate: BootCandidate) => void
      const firstPlayable = new Promise<BootCandidate>((resolve) => { selectCandidate = resolve })
      const stillCurrent = () => seq === this.bootSeq && playIntent === this.playSeq && playerSeq === player.playSeq
      const canTry = (until: number) => accepting && stillCurrent() && until - Date.now() >= 600
      const discard = (task: Task | undefined, reused: boolean): void => {
        // 只清理本次试播额外创建的任务，其他播放操作已接管时交给任务管理。
        if (task?.id && !reused && this.playSeq === playIntent && player.sourceTaskId !== task.id) {
          void this.rpc(RpcMethod.TaskDelete, { taskId: task.id }).catch(() => {})
        }
      }
      this.playingKey = uiKey
      this.boot = {
        key: uiKey,
        title,
        phase: 'detail',
        attempt: 1,
        attempts: sources.length,
        startedAt: Date.now()
      }
      const tryGroups = async (context: Partial<PlayContext>, groupOrder: number[], until: number): Promise<string> => {
        const groups = context.groups ?? []
        const lineFailures = new Set<string>()
        for (const groupIndex of groupOrder) {
          if (!canTry(until)) break
          const group = groups[groupIndex]
          const episodeIndex = resume ? episodeIndexFor(group.episodes, resume.item.episodeUrl, resume.item.episodeName) : 0
          const episode = group.episodes[episodeIndex]
          if (!episode?.url || triedUrls.has(episode.url)) continue
          triedUrls.add(episode.url)
          this.patchBoot({ phase: 'task' })
          const reused = player.tasks.some((task) => task.url === episode.url)
          const request = this.rpc(RpcMethod.TaskCreate, {
            url: episode.url,
            title: episode.name ? `${title} · ${episode.name}` : title,
            cacheMode: player.newTaskCacheMode
          }) as Promise<{ task?: Task }>
          try {
            const { task } = await withTimeout(request, Math.min(BOOT_TASK_MS, until - Date.now()), '创建播放任务')
            if (!task?.id) throw new Error('任务创建失败')
            if (!accepting || !stillCurrent() || Date.now() >= until) {
              discard(task, reused)
              return ''
            }
            accepting = false
            selectCandidate({
              task,
              title: context.title || title,
              episodes: group.episodes,
              episodeIndex,
              context: { ...context, groupIndex }
            })
            return ''
          } catch (error) {
            // RPC 超过前端预算后仍可能成功，迟到的任务也需要清理。
            void request.then(({ task }) => discard(task, reused), () => {})
            lineFailures.add(bootFailure(error))
          }
        }
        if (lineFailures.size) return [...lineFailures].join('、')
        return resume ? '未找到可用的同一集' : '没有新的可用地址'
      }
      const trySources = async (until: number): Promise<void> => {
        while (canTry(until) && cursor < order.length) {
          const index = order[cursor++]
          const source = sources[index]
          attempted += 1
          this.patchBoot({ attempt: attempted })
          let detail: CatalogDetail
          try {
            detail = await withTimeout(
              this.fetchDetail(source.api, source.vodId, source.sourceId),
              Math.min(BOOT_DETAIL_MS, until - Date.now()),
              '片源详情'
            )
          } catch (error) {
            failures[index] = `${source.siteName}：${bootFailure(error)}`
            continue
          }
          const context = this.contextFromDetail(detail, 0, sources)
          const groups = context.groups ?? []
          if (!groups.length) {
            failures[index] = `${source.siteName}：没有可播放剧集`
            continue
          }
          const reason = await tryGroups({ ...context, sourceIndex: index }, groups.map((_, i) => i), until)
          if (accepting && stillCurrent()) {
            failures[index] = `${source.siteName}：${reason}`
          }
        }
      }
      /** 视频源优先使用无广源：先整波尝试无广源，全部不可用再回退其它源 */
      const runWaves = async (): Promise<void> => {
        const all = sources.map((_, i) => i)
        const adFree = all.filter((i) => isAdFreeSource(sources[i].siteName))
        const others = all.filter((i) => !isAdFreeSource(sources[i].siteName))
        const waves = adFree.length && others.length ? [adFree, others] : [all]
        cursor = 0
        attempted = 0
        for (let w = 0; w < waves.length; w++) {
          if (!canTry(deadline)) break
          order = waves[w]
          cursor = 0
          // 无广源波次给 14 秒上限：超时未完成的仍可胜出，但不阻塞回退其它源
          const waveUntil =
            w === 0 && waves.length > 1 ? Math.min(deadline, Date.now() + 14_000) : deadline
          await Promise.all(
            Array.from({ length: Math.min(BOOT_SOURCE_CONCURRENCY, order.length) }, () =>
              trySources(waveUntil)
            )
          )
          if (!accepting || !stillCurrent()) break
        }
      }

      try {
        const findCandidate = async (): Promise<void> => {
          if (resume) {
            const { item, groups } = resume
            const original = initialSources[0]
            // 为换源保留时间，原站的详情和旧地址共用这一段预算。
            const originalDeadline = Date.now() + (original || groups.length ? 9_000 : BOOT_TASK_MS)
            const savedGroup = groups[item.groupIndex]?.from
            const originalContext: Partial<PlayContext> = {
              title, poster: item.poster, siteName: item.siteName || '历史记录',
              api: item.api, vodId: item.vodId, sources
            }
            let updated: Partial<PlayContext> | undefined
            if (original) {
              const detail = await withTimeout(
                this.fetchDetail(original.api, original.vodId, original.sourceId, true),
                5_000,
                '刷新剧集'
              ).catch(() => null)
              if (detail && stillCurrent()) {
                updated = { ...this.contextFromDetail(detail, 0, sources), siteName: original.siteName }
                const freshGroups = updated.groups ?? []
                const preferred = freshGroups.findIndex((g) => g.from === savedGroup)
                const reason = await tryGroups(updated, preferredGroupFirst(freshGroups, preferred), originalDeadline)
                if (reason) resumeFailures.push(`${original.siteName}：${reason}`)
              }
            }
            if (!accepting || !stillCurrent()) return
            const currentGroups = updated?.groups?.length ? updated.groups : groups
            const fallbackGroups = currentGroups.slice()
            if (item.episodeUrl && !fallbackGroups.some((g) => g.episodes.some((e) => e.url === item.episodeUrl))) {
              fallbackGroups.push({ from: '历史记录', episodes: [{ name: item.episodeName, url: item.episodeUrl }] })
            }
            const reason = await tryGroups(
              { ...(updated ?? originalContext), groups: fallbackGroups },
              preferredGroupFirst(fallbackGroups, fallbackGroups.findIndex((g) => g.from === savedGroup)),
              originalDeadline
            )
            if (!accepting || !stillCurrent()) return
            if (reason && (!resumeFailures.length || reason !== '未找到可用的同一集')) {
              resumeFailures.push(`${originalContext.siteName}：${reason}`)
            }
            // 直链、网盘和本地任务的标题无需发送到采集站。
            if ((!original && !groups.length) || !canTry(deadline)) return
            this.patchBoot({ phase: 'detail' })
            try {
              sources = await this.findHistorySources(item.title, original, updated?.year, deadline)
            } catch (error) {
              resumeFailures.push(`查找备用片源：${bootFailure(error)}`)
              return
            }
            if (!stillCurrent()) return
            this.patchBoot({ attempt: 1, attempts: sources.length })
          }
          await runWaves()
        }
        const candidate = await Promise.race([firstPlayable, findCandidate().then(() => null)])
        if (!stillCurrent()) throw new BootCancelled()
        if (candidate) {
          this.patchBoot({ phase: 'start' })
          // task.create 返回完整任务。直接提交胜出的任务，避免再等待整个任务列表。
          const { task } = candidate
          const index = player.tasks.findIndex((row) => row.id === task.id)
          if (index < 0) player.tasks.unshift(task)
          else if (player.tasks[index].status === 'probing') player.tasks[index] = task
          this.pendingSeek = resume?.position ?? 0
          if (resume && !initialSources.length && !resume.groups.length) {
            this.setLooseContext(title, candidate.context.siteName)
          } else {
            this.setPlaybackQueue(candidate.episodes, candidate.episodeIndex, candidate.title, '', {
              ...candidate.context,
              ...(resume && { historyKey: resume.item.key, resumedFromUrl: resume.item.episodeUrl })
            })
          }
          player.playTask(task)
          void this.syncSeriesPrefetch(String(task.id))
          return
        }
        const reasons = [...new Set([...resumeFailures, ...failures.filter(Boolean)])]
        const summary = reasons.slice(0, 4).join('；')
        const more = reasons.length > 4 ? `；另有 ${reasons.length - 4} 个片源不可用` : ''
        const remaining = attempted < sources.length ? `；${sources.length - attempted} 个片源未能在等待时间内检查` : ''
        const label = resume ? '原集暂时无法播放' : `起播失败（已尝试 ${attempted}/${sources.length} 个片源）`
        throw new Error(`${label}${summary ? `：${summary}` : ''}${more}${remaining}`)
      } finally {
        accepting = false
        // 期间用户又点了别的片（bootSeq 已变）：新的一次起播自己管状态，别在这里清
        if (seq === this.bootSeq) {
          this.boot = null
          this.playingKey = ''
        }
      }
    },

    async findHistorySources(
      title: string,
      original: PlaySourceRef | undefined,
      year: string | undefined,
      deadline: number
    ): Promise<PlaySourceRef[]> {
      const { cards } = await withTimeout(
        this.rpc(RpcMethod.CatalogSearch, { q: title }) as Promise<{ cards: CatalogCard[] }>,
        Math.min(BOOT_DETAIL_MS, deadline - Date.now()),
        '搜索备用片源'
      )
      const sameSource = (source: PlaySourceRef) =>
        !!original && sameApi(source.api, original.api) && source.vodId === original.vodId
      const titleKey = normalizedLabel(title)
      const exact = cards.filter((card) => normalizedLabel(card.name) === titleKey)
      const knownYear = year || exact.find((card) => cardSources(card).some(sameSource))?.year
      const years = new Set(exact.map((card) => card.year).filter(Boolean))
      if (!knownYear && years.size > 1) throw new Error('找到同名影片，无法确认原剧集')
      return orderSourcesAdFreeFirst(
        exact
          .filter((card) => !knownYear || !card.year || card.year === knownYear)
          .flatMap(cardSources)
          .filter((source) => !sameSource(source))
      )
    },

    /** 起播阶段推进（只改自己那一份状态，避免覆盖新一次起播） */
    patchBoot(patch: Partial<BootState>): void {
      if (this.boot) this.boot = { ...this.boot, ...patch }
    },

    /** 用户主动取消：后续片源不再尝试，正在飞的那次请求结果丢弃 */
    cancelBoot(): void {
      if (!this.boot) return
      this.bootSeq += 1
      // 同时作废在飞的 task.create 结果：取消之后不该再偷偷跳进播放页
      this.playSeq += 1
      this.boot = null
      this.playingKey = ''
    },

    /**
     * P22 播放页跨站换源：拉目标站详情 → 重建线路与队列 → 按集名对齐后续播。
     * 找不到同名集就落到第 1 集（不同站集数常不一致，这是唯一不会"点了没反应"的选择）。
     */
    async switchPlaySource(index: number): Promise<boolean> {
      const ctx = this.playCtx
      const src = ctx?.sources[index]
      if (!ctx || !src) return false
      if (index === ctx.sourceIndex) return false
      const curName = this.queue[this.queueIndex]?.name
      const d = await this.fetchDetail(src.api, src.vodId, src.sourceId)
      const next = this.contextFromDetail(d, 0, ctx.sources)
      const groups = (next.groups ?? []).filter((g) => g.episodes.length)
      if (!groups.length) throw new Error(`${src.siteName} 没有可播放剧集`)
      // 优先落在「含同集名」的线路，避免换源后线路也跳走
      const hitGi = groups.findIndex((g) => g.episodes.some((e) => e.name === curName))
      const gi = hitGi >= 0 ? hitGi : 0
      const g = groups[gi]
      const idx = curName ? g.episodes.findIndex((e) => e.name === curName) : -1
      this.playCtx = {
        ...ctx,
        ...next,
        groups,
        groupIndex: gi,
        sources: ctx.sources,
        sourceIndex: index,
        title: d.name || ctx.title,
        siteName: src.siteName || d.siteName,
        startedAt: Date.now()
      }
      this.queueTitle = d.name || this.queueTitle
      this.queue = g.episodes.map((e) => ({ name: e.name, url: e.url }))
      this.queueIndex = -1
      return this.playAt(idx >= 0 ? idx : 0, true)
    },

    /**
     * 播放页「播放源」自动补全：按片名（+年份）回查全部启用采集站，
     * 把同一部片在各站的条目合并进 `playCtx.sources`，供侧栏下拉手动换源。
     *
     * 为什么要在播放后补一次：起播方手里只有「点进来时那一张聚合卡片」的片源快照，
     * 收藏/历史/网盘/本地任务起播时甚至只有 1 个片源，下拉永远是灰的；
     * 片源列表本身也会随后续搜索/站点增减变化，所以这里按 `片名|年份` 去重后自动刷新。
     *
     * 只改 `sources` / `sourceIndex`，**不碰队列与当前线路** —— 正在播的画面不受影响。
     */
    /** 把片源列表并进当前上下文：当前源排第一、保留已有源、按 api|vodId 去重 */
    mergePlaySources(extras: PlaySourceRef[]): void {
      const ctx = this.playCtx
      if (!ctx) return
      const merged: PlaySourceRef[] = []
      const seen = new Set<string>()
      const currentSource = ctx.sources[ctx.sourceIndex ?? 0]
      const push = (source: PlaySourceRef | undefined): void => {
        if (!source?.api || !source.vodId) return
        const id = sourceProbeKey(source)
        if (seen.has(id)) return
        seen.add(id)
        merged.push(source)
      }
      push(currentSource)
      ctx.sources.forEach(push)
      extras.forEach(push)
      const pinnedIdx = currentSource
        ? merged.findIndex((s) => sameApi(s.api, currentSource.api) && s.vodId === currentSource.vodId)
        : -1
      const pinned = pinnedIdx >= 0 ? merged[pinnedIdx] : undefined
      ctx.sources = orderSourcesAdFreeFirst(
        merged.filter((_, i) => i !== pinnedIdx),
        pinned
      )
      const hit = currentSource
        ? ctx.sources.findIndex((s) => sameApi(s.api, currentSource.api) && s.vodId === currentSource.vodId)
        : -1
      ctx.sourceIndex = hit >= 0 ? hit : 0
    },

    async syncPlaySources(force = false): Promise<void> {
      const ctx = this.playCtx
      if (!ctx || usePlayerStore().mode !== 'desktop') return
      const title = ctx.title.trim()
      // 直链/文件名不当作片名去搜（会搜出一堆无关结果）
      if (!title || /^https?:\/\//i.test(title) || /\.(m3u8|mp4|flv|mkv|ts|avi)(\?|$)/i.test(title)) return
      const year = (ctx.year ?? '').slice(0, 4)
      const key = `${normalizedLabel(title)}|${year}`
      if (!force && this.playSourcesFor === key) return
      if (this.playSourcesLoading) return

      // 缓存命中：直接复用上次聚合好的片源列表，不再请求站内搜索
      if (!force) {
        const cached = readPlaySourcesCache(key)
        if (cached) {
          this.playSourcesRemoved = 0
          this.mergePlaySources(cached.sources)
          this.applySourceProbes()
          this.playSourcesFor = key
          // 探测结果也走缓存；只有缺失/过期的才回源
          void this.probePlaySources()
          if (!cached.expired) return
          // 过期缓存先渲染，再后台静默刷新（继续走下面的搜索）
        }
      }

      const seq = ++this.playSourcesSeq
      this.playSourcesLoading = true
      try {
        const r = (await withTimeout(
          this.rpc(RpcMethod.CatalogSearch, { q: title }),
          20_000,
          '加载全部片源'
        )) as { cards: CatalogCard[] }
        if (seq !== this.playSourcesSeq) return
        const current = this.playCtx
        // 回源期间用户可能已经换了片：只认同一部片
        if (!current || normalizedLabel(current.title) !== normalizedLabel(title)) return
        const cards = (r.cards ?? []).filter(
          (card) =>
            normalizedLabel(card.name) === normalizedLabel(title) &&
            (!year || !card.year || card.year.slice(0, 4) === year)
        )
        const directory = orderSourcesAdFreeFirst(cards.flatMap(cardSources))
        // 记住这部片的全部片源，下次进播放页/重启直接复用
        if (directory.length) writePlaySourcesCache(key, directory)
        const merged: PlaySourceRef[] = []
        const seen = new Set<string>()
        // 当前片源排第一（它可能是手动补充的、站里搜不到的地址，必须保住）
        const currentSource = current.sources[current.sourceIndex ?? 0]
        const isCurrent = (source: PlaySourceRef): boolean =>
          !!currentSource && sameApi(source.api, currentSource.api) && source.vodId === currentSource.vodId
        const push = (source: PlaySourceRef | undefined): void => {
          if (!source?.api || !source.vodId) return
          const id = sourceProbeKey(source)
          if (seen.has(id)) return
          // 已检测为不可用的源不再并回来（强制刷新时放行，交给重新探测）
          if (!force && !isCurrent(source)) {
            const p = this.sourceProbes[id]
            if (p && !p.ok && Date.now() - p.at < SOURCE_PROBE_TTL) return
          }
          seen.add(id)
          merged.push(source)
        }
        push(currentSource)
        current.sources.forEach(push)
        directory.forEach(push)
        const pinnedIdx = currentSource
          ? merged.findIndex((s) => sameApi(s.api, currentSource.api) && s.vodId === currentSource.vodId)
          : -1
        const pinned = pinnedIdx >= 0 ? merged[pinnedIdx] : undefined
        current.sources = orderSourcesAdFreeFirst(
          merged.filter((_, i) => i !== pinnedIdx),
          pinned
        )
        const hit = currentSource
          ? current.sources.findIndex((s) => sameApi(s.api, currentSource.api) && s.vodId === currentSource.vodId)
          : -1
        current.sourceIndex = hit >= 0 ? hit : 0
        this.playSourcesFor = key
        if (!force) void this.probePlaySources()
      } catch {
        // 源站全挂时保留现有列表（下拉照常可用），下次换集/刷新再试
      } finally {
        if (seq === this.playSourcesSeq) this.playSourcesLoading = false
      }
    },

    /**
     * 播放源自动检测：播放时对当前片源逐个探测可播性与最高支持分辨率。
     *
     *  - 结果写入 `sourceProbes` 并落盘（12 小时内同一源不重复回源）；
     *  - 检测为不可用的源由 `applySourceProbes` 从 `playCtx.sources` 自动剔除；
     *  - 正在播放的当前源即使探测失败也保留（可能只是探测超时）。
     */
    async probePlaySources(force = false): Promise<void> {
      const ctx = this.playCtx
      if (!ctx || usePlayerStore().mode !== 'desktop') return
      if (!ctx.sources?.length) return
      const now = Date.now()
      if (force) {
        for (const s of ctx.sources) delete this.sourceProbes[sourceProbeKey(s)]
        writeSourceProbesCache(this.sourceProbes)
        this.playSourcesRemoved = 0
      }
      const pending = ctx.sources.filter((s) => {
        const p = this.sourceProbes[sourceProbeKey(s)]
        return !p || now - p.at > SOURCE_PROBE_TTL
      })
      if (!pending.length) {
        // 全部命中缓存：仍需按缓存结果剔除不可用源 / 修正 sourceIndex
        this.applySourceProbes()
        return
      }
      const seq = ++this.sourceProbeSeq
      const title = ctx.title
      this.sourceProbing = true
      try {
        const r = (await withTimeout(
          this.rpc(RpcMethod.CatalogSourceProbe, {
            sources: pending.map((s) => ({
              api: s.api,
              vodId: s.vodId,
              sourceId: s.sourceId,
              siteName: s.siteName
            })),
            episodeName: ctx.subtitle ?? ''
          }),
          180_000,
          '检测片源'
        )) as { results: SourceProbeResult[] }
        if (seq !== this.sourceProbeSeq) return
        const current = this.playCtx
        if (!current || normalizedLabel(current.title) !== normalizedLabel(title)) return
        const next = { ...this.sourceProbes }
        for (const res of r.results ?? []) {
          next[sourceProbeKey(res)] = { ...res, at: Date.now() }
        }
        this.sourceProbes = next
        writeSourceProbesCache(next)
        this.applySourceProbes()
      } catch {
        // 检测失败保留现有列表，下次播放/刷新再试
      } finally {
        if (seq === this.sourceProbeSeq) this.sourceProbing = false
      }
    },

    /** 按检测结果剔除不可用片源（保留当前正在播放的源），并修正 sourceIndex */
    applySourceProbes(): void {
      const ctx = this.playCtx
      if (!ctx) return
      const curSrc = ctx.sources[ctx.sourceIndex ?? 0]
      // 正在播放的源就是可用证据：探测超时/失败不改判为不可用，避免下拉显示「不可用」
      if (curSrc) {
        const key = sourceProbeKey(curSrc)
        const p = this.sourceProbes[key]
        if (p && !p.ok) {
          const next = { ...this.sourceProbes, [key]: { ...p, ok: true } }
          this.sourceProbes = next
          writeSourceProbesCache(next)
        }
      }
      const now = Date.now()
      const kept = ctx.sources.filter((s) => {
        if (curSrc && sameApi(s.api, curSrc.api) && s.vodId === curSrc.vodId) return true
        const p = this.sourceProbes[sourceProbeKey(s)]
        return !p || p.ok || now - p.at > SOURCE_PROBE_TTL
      })
      const removed = ctx.sources.length - kept.length
      if (removed <= 0) return
      ctx.sources = kept
      const hit = curSrc
        ? kept.findIndex((s) => sameApi(s.api, curSrc.api) && s.vodId === curSrc.vodId)
        : -1
      ctx.sourceIndex = hit >= 0 ? hit : 0
      this.playSourcesRemoved += removed
    },

    /**
     * 播放页「系列」自动补全：把片名拆成「基础片名 + 季号」后搜索基础片名，
     * 把同系列各季的条目聚成胶囊列表，供侧栏一键跳季。
     *
     * 只在「片名带季标记」或「类型看起来是剧集」时联网：电影没有季，不必为它多搜一次；
     * 结果按 `titleKey(基础片名)` 去重，同一部片反复换集不会重复请求站。
     */
    async syncPlaySeasons(force = false): Promise<void> {
      const ctx = this.playCtx
      if (!ctx || usePlayerStore().mode !== 'desktop') return
      const title = ctx.title.trim()
      // 直链/文件名不当作片名去搜（会搜出一堆无关结果）
      if (!title || /^https?:\/\//i.test(title) || /\.(m3u8|mp4|flv|mkv|ts|avi)(\?|$)/i.test(title)) {
        this.playSeasons = []
        this.playSeasonsFor = ''
        return
      }
      const tag = parseSeason(title)
      const looksSeries = /剧|动漫|动画|番|综艺|纪录|真人秀|脱口秀/.test(ctx.typeName ?? '')
      if (!tag && !looksSeries) {
        this.playSeasons = []
        this.playSeasonsFor = ''
        return
      }
      const base = tag?.base ?? title
      const key = titleKey(base)
      if (!force && this.playSeasonsFor === key) return
      const seq = ++this.playSeasonsSeq
      this.playSeasonsLoading = true
      try {
        const r = (await withTimeout(
          this.rpc(RpcMethod.CatalogSearch, { q: base }),
          20_000,
          '加载系列列表'
        )) as { cards: CatalogCard[] }
        if (seq !== this.playSeasonsSeq) return
        const current = this.playCtx
        // 回源期间用户可能已经换了片：只认同一部片
        if (!current) return
        if (titleKey(parseSeason(current.title)?.base ?? current.title.trim()) !== key) return
        const curSource = current.sources[current.sourceIndex ?? 0]
        const bySeason = new Map<number, PlaySeasonRef>()
        for (const card of r.cards ?? []) {
          const cardTag = parseSeason(card.name)
          // 基础片名必须对得上；没有季标记的条目按第 1 季算（「某剧」通常就是第一季）
          if (titleKey(cardTag?.base ?? card.name) !== key) continue
          const season = cardTag?.season ?? 1
          const ref = bySeason.get(season) ?? {
            season,
            label: `第${season}季`,
            name: card.name,
            year: card.year,
            sources: []
          }
          for (const source of cardSources(card)) {
            if (ref.sources.some((s) => sameApi(s.api, source.api) && s.vodId === source.vodId)) continue
            ref.sources.push(source)
          }
          if (ref.sources.length) bySeason.set(season, ref)
        }
        // 当前这一季必须在列表里：站里搜不到（或索引对不上）也要能高亮当前项
        const curSeason = tag?.season ?? 1
        if (!bySeason.has(curSeason) && curSource) {
          bySeason.set(curSeason, {
            season: curSeason,
            label: `第${curSeason}季`,
            name: current.title,
            year: current.year,
            sources: [curSource]
          })
        }
        const seasons = [...bySeason.values()].sort((a, b) => a.season - b.season)
        // 点某一季优先用当前所在的站；其余来源里优先无广源
        const rank = (s: PlaySourceRef): number => {
          if (curSource && sameApi(s.api, curSource.api)) return s.vodId === curSource.vodId ? 0 : 1
          return isAdFreeSource(s.siteName) ? 2 : 3
        }
        for (const season of seasons) season.sources.sort((a, b) => rank(a) - rank(b))
        this.playSeasons = seasons
        this.playSeasonsFor = key
      } catch {
        // 源站全挂：保留现有列表（胶囊照常可用），下次换片再试
      } finally {
        if (seq === this.playSeasonsSeq) this.playSeasonsLoading = false
      }
    },

    /**
     * 侧栏「系列」点某一季：
     *  - 这一季看过（内核按 api|vodId 记历史）→ 接着那一集、那一秒继续；
     *  - 没看过 → 从这一季第 1 集起播（多站条目依次试，与点卡片同一条起播预算）。
     */
    async switchPlaySeason(season: PlaySeasonRef): Promise<boolean> {
      const ctx = this.playCtx
      if (!ctx || !season.sources.length) return false
      const cur = parseSeason(ctx.title)
      if (cur && cur.season === season.season) return false
      const resume = await this.lookupHistoryResume(season.sources)
      if (resume) {
        await this.resumeHistory(resume.item, resume.groups, resume.position)
        return true
      }
      await this.playCatalogSources(season.name, `series:${season.season}:${season.name}`, season.sources)
      return true
    },

    /** 选集起播：task.create（在线模式直达）→ playTask 跨页起播 */
    async playEpisode(url: string, title: string) {
      const player = usePlayerStore()
      if (player.mode !== 'desktop') throw new Error('浏览器调试模式不支持')
      const seq = ++this.playSeq
      // 内核按 URL 复用任务：这条 URL 已经有任务时，本次拿回的可能就是别人的任务，
      // 过期分支绝不能删它（曾经把用户正在播的那条删掉，表现为「点了变黑」）。
      const reused = player.tasks.some((x) => x.url === url)
      let r: { task?: { id?: string } }
      try {
        r = (await withTimeout(
          this.rpc(RpcMethod.TaskCreate, {
            url,
            title,
            cacheMode: player.newTaskCacheMode
          }),
          BOOT_TASK_MS + 6_000,
          '创建播放任务'
        )) as { task?: { id?: string } }
      } catch (e) {
        throw new Error(`创建播放任务失败：${(e as Error).message}`)
      }
      // 等待期间用户又点了别的片：本次结果作废。
      // 只有「本次新建」的任务才顺手删掉（否则后台会堆积没人看的下载任务）；
      // 复用的任务属于既有播放，不能动。
      if (seq !== this.playSeq) {
        const staleId = r?.task?.id
        if (staleId && !reused) void this.rpc(RpcMethod.TaskDelete, { taskId: staleId }).catch(() => {})
        return
      }
      await player.refreshTasks()
      if (seq !== this.playSeq) return
      const t = player.tasks.find((x) => x.url === url) ?? player.tasks.find((x) => x.id === r?.task?.id)
      if (!t) throw new Error('任务创建失败')
      player.playTask(t)
      // P46：起播成功 → 把整组剧集同步给内核，窗口预缓存立刻开跑（失败不影响播放）
      void this.syncSeriesPrefetch(String(t.id))
    },

    /**
     * P46 剧集预缓存：起播/换集成功后把整组剧集与当前集序同步给内核。
     *
     * 触发时机：只在这里（playEpisode 成功之后）调用 —— 用户真正开始看了才预取，
     * 首页悬停/详情页浏览都不算。换集、换线路会再调一次（集序与 URL 一起刷新）。
     */
    async syncSeriesPrefetch(taskId: string): Promise<void> {
      if (!taskId || !this.queue.length) {
        this.prefetch = null
        return
      }
      const ctx = this.playCtx
      const src = ctx?.sources?.[ctx?.sourceIndex ?? 0]
      if (!ctx || !src?.api || !src.vodId) {
        this.prefetch = null
        return
      }
      const line = ctx.groups[ctx.groupIndex]?.from
      const sid = JSON.stringify([src.sourceId || src.api, src.vodId, ctx.groupIndex, line])
      const { poster, content, year, typeName, remarks, actor, director } = ctx
      const origin: SavedSeriesOrigin = {
        source: { ...src }, line, groupIndex: ctx.groupIndex,
        metadata: { poster, content, year, typeName, remarks, actor, director }
      }
      const queue = this.queue
      const index = this.queueIndex
      try {
        const st = (await this.rpc(RpcMethod.SeriesAttach, {
          seriesId: sid,
          title: ctx?.title || this.queueTitle,
          taskId,
          index,
          origin,
          episodes: queue.map((e, i) => ({ index: i, name: e.name, url: e.url }))
        })) as SeriesPrefetchStatus
        if (this.queue === queue && this.queueIndex === index) this.prefetch = st
      } catch {
        if (this.queue === queue && this.queueIndex === index) this.prefetch = null
      }
    },

    /** P46 侧栏 5s 刷新窗口进度（只读，不触发调度） */
    async refreshPrefetchStatus(taskId: string, initialize = false): Promise<void> {
      if (!taskId || (!this.prefetch && !initialize)) return
      const player = usePlayerStore()
      const seq = player.playSeq
      try {
        const status = (await this.rpc(RpcMethod.SeriesPrefetchStatus, {
          taskId
        })) as SeriesPrefetchStatus
        if (player.playSeq === seq && player.sourceTaskId === taskId) this.prefetch = status
      } catch {
        /* 内核忙/未挂接时忽略 */
      }
    },

    // ---------- 收藏 ----------

    async refreshFavorites() {
      const r = (await this.rpc(RpcMethod.CatalogFavoriteList)) as { favorites: Favorite[] }
      this.favorites = r.favorites
    },

    /** 收藏：传搜索卡片（自动聚合 ≤3 站详情）或单站详情 */
    async addFavorite(payload: { card?: CatalogCard; detail?: CatalogDetail }) {
      // Vue reactive Proxy 不能过 Electron 结构化克隆，先深拷贝为普通对象
      const plain = JSON.parse(JSON.stringify(payload)) as { card?: CatalogCard; detail?: CatalogDetail }
      const r = (await this.rpc(RpcMethod.CatalogFavoriteAdd, plain)) as { favorite: Favorite }
      await this.refreshFavorites()
      return r.favorite
    },

    async removeFavorite(id: string) {
      await this.rpc(RpcMethod.CatalogFavoriteRemove, { id })
      this.favorites = this.favorites.filter((f) => f.id !== id)
      if (this.activeFavoriteId === id) {
        this.activeFavoriteId = ''
        this.favoriteSources = []
      }
    },

    /**
     * P35 批量取消收藏（媒体库多选 / 规则清理）。
     *
     * 一次 RPC 删一批，本地只做一次过滤，避免逐条删时列表反复重排、
     * 勾选的卡片在动画中途换位。
     */
    async removeFavorites(ids: string[]): Promise<{ removed: number; failed: unknown[] }> {
      const list = ids.filter(Boolean)
      if (!list.length) return { removed: 0, failed: [] }
      const r = (await this.rpc(RpcMethod.CatalogFavoriteRemoveMany, { ids: list })) as {
        removed: number
        failed: { id: string; error: string }[]
      }
      const gone = new Set(list)
      this.favorites = this.favorites.filter((f) => !gone.has(f.id))
      if (this.activeFavoriteId && gone.has(this.activeFavoriteId)) {
        this.activeFavoriteId = ''
        this.favoriteSources = []
      }
      // 只清被删那几条的片源快照。
      // 不能调 invalidateFavoriteSources() 清空整张表 —— 媒体库的「按视频聚合」
      // 与封面都靠这份快照，一次取消收藏会让整个下载墙退回「一任务一卡」。
      const nextSources = { ...this.sourcesByFav }
      for (const fid of gone) delete nextSources[fid]
      this.sourcesByFav = nextSources
      const nextUpdates = { ...this.favUpdates }
      for (const fid of gone) delete nextUpdates[fid]
      this.favUpdates = nextUpdates
      return { removed: r.removed ?? list.length, failed: r.failed ?? [] }
    },

    /** 打开收藏片源弹层 */
    async openFavorite(id: string) {
      this.activeFavoriteId = id
      this.manualUrls = ''
      // 追更徽章已阅
      if (this.favUpdates[id]) {
        const rest = { ...this.favUpdates }
        delete rest[id]
        this.favUpdates = rest
      }
      await this.loadFavoriteSources(id)
    },

    async loadFavoriteSources(id: string) {
      this.sourcesLoadingFor = id
      try {
        const r = (await this.rpc(RpcMethod.CatalogFavoriteSources, { id })) as {
          sources: FavoriteSource[]
        }
        this.favoriteSources = r.sources
      } finally {
        this.sourcesLoadingFor = ''
      }
    },

    /**
     * P33 批量拉全部收藏的片源（媒体库按视频聚合用）。
     *
     * 聚合要靠「任务 URL 命中收藏剧集」来确认归属，单靠标题猜是不可靠的（P32 教训）。
     * 这些都是本地 SQLite 查询，但收藏上百时仍不宜一次性并发打爆 IPC，
     * 所以按 4 路分批；失败单个收藏只跳过它，不拖垮整轮。
     *
     * 结果缓存到 `sourcesByFav`，`force` 时重拉（收藏增删/追更后）。
     */
    async loadAllFavoriteSources(force = false): Promise<void> {
      const ids = this.favorites.map((f) => f.id)
      const missing = force ? ids : ids.filter((id) => !(id in this.sourcesByFav))
      if (!missing.length) return
      this.sourcesLoadingAll = true
      const BATCH = 4
      try {
        for (let i = 0; i < missing.length; i += BATCH) {
          const chunk = missing.slice(i, i + BATCH)
          const rows = await Promise.all(
            chunk.map(async (id) => {
              try {
                const r = (await this.rpc(RpcMethod.CatalogFavoriteSources, { id })) as {
                  sources: FavoriteSource[]
                }
                return [id, r.sources ?? []] as const
              } catch {
                // 单个收藏拉失败（已被删除/内核忙）就当没有片源，下一轮还会补
                return null
              }
            })
          )
          const next = { ...this.sourcesByFav }
          for (const row of rows) if (row) next[row[0]] = row[1]
          this.sourcesByFav = next
        }
      } finally {
        this.sourcesLoadingAll = false
      }
    },

    /** 收藏变更后让片源缓存失效（增删片源/删除收藏/追更都会影响聚合结果） */
    invalidateFavoriteSources(id?: string): void {
      if (!id) {
        this.sourcesByFav = {}
        return
      }
      if (id in this.sourcesByFav) {
        const next = { ...this.sourcesByFav }
        delete next[id]
        this.sourcesByFav = next
      }
    },

    /** 手动补充片源（名称$URL#名称$URL 或每行一个链接） */
    async addManualSource(favoriteId: string, urls: string, label?: string) {
      if (!urls.trim()) throw new Error('请粘贴片源链接')
      await this.rpc(RpcMethod.CatalogFavoriteSourceAdd, { favoriteId, urls, label })
      this.manualUrls = ''
      await Promise.all([this.loadFavoriteSources(favoriteId), this.refreshFavorites()])
    },

    async removeFavoriteSource(sourceId: string, favoriteId: string) {
      await this.rpc(RpcMethod.CatalogFavoriteSourceRemove, { sourceId })
      await Promise.all([this.loadFavoriteSources(favoriteId), this.refreshFavorites()])
    },

    /**
     * 收藏内选集起播：整组入队连播 + 进度上下文 + 最近播放记账。
     * 单集（不知整组时）也走队列（长度 1），保证播放页侧栏与连播语义一致。
     */
    async playFavoriteEpisode(
      ep: { name: string; url: string },
      title: string,
      episodes?: CatalogEpisode[],
      ctx?: Partial<PlayContext>
    ) {
      const favId = this.activeFavoriteId || ctx?.favoriteId || ''
      const base = favId ? this.favoriteContext(favId, ctx?.siteName ?? '', ctx?.groups ?? []) : {}
      const merged: Partial<PlayContext> = { ...base, ...ctx, favoriteId: favId }
      // P22 收藏里通常有多个片源（每站一条）：全部带进播放页，侧栏可跨源换
      if (!merged.sources?.length) {
        const auto = this.favoriteSources
          .filter((x) => x.api && x.vodId)
          .map((x) => ({ siteName: x.siteName, api: x.api as string, vodId: x.vodId as string }))
        if (auto.length) {
          merged.sources = auto
          const si = auto.findIndex((x) => sameApi(x.api, merged.api) && x.vodId === merged.vodId)
          merged.sourceIndex = si >= 0 ? si : 0
        }
      }
      const list = episodes?.length ? episodes : [{ name: ep.name, url: ep.url }]
      const idx = list.findIndex((e) => e.url === ep.url)
      await this.playFromQueue(
        list,
        Math.max(0, idx),
        title || merged.title || ep.name,
        favId,
        merged
      )
    }
  }
})

/** api 比较：内核会 normalize（去尾斜杠/小写），前端比对必须同样宽松 */
function sameApi(a?: string, b?: string): boolean {
  if (!a || !b) return false
  const n = (s: string) => s.trim().toLowerCase().replace(/\/+$/, '')
  return n(a) === n(b)
}

/** 按批切分文本行（避免单次 RPC 提交过多源站导致超时） */
function chunkLines(lines: string[], size: number): string[] {
  const out: string[] = []
  for (let i = 0; i < lines.length; i += size) out.push(lines.slice(i, i + size).join('\n'))
  return out
}
