<script setup lang="ts">
/**
 * P8 首页（真实数据版）/ P39 重排为「多维筛选的影视库」。
 *
 * 数据源 = catalog.category 聚合全部启用 CMS 源站（类型/地区/年份/热度在服务端过滤，
 * 评分与播放量由内核聚合回传）。内核离线时回落 homeData 演示库并明示模式。
 *
 * 布局：页头（片库/收藏 + 模式徽章）+ 搜索 + 筛选面板（4 维）+ 轮播（仅无筛选时）
 * + 结果栏（标题 / 数量 / 排序）+ 卡片流。
 * 组合语义见 lib/catalog-filters.ts 顶部注释，UI 底部同样写明，两边不许不一致。
 */
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { Button as AButton, Input as AInput } from '@arco-design/web-vue'
import { IconCopy, IconInfoCircle, IconMinusCircle, IconPlayArrow, IconRefresh, IconSearch, IconStar } from '@arco-design/web-vue/es/icon'
import CardContextMenu, { type CardMenuAction } from './CardContextMenu.vue'
import { cardFromHistory, favoriteByTitle } from '../lib/card-actions'
import { RpcMethod, type CatalogCard, type CatalogStats, type Favorite, type PlayHistoryItem } from '@polyframe/shared'
import { usePlayerStore } from '../stores/player'
import { mergeCards, readHomeCache, useCatalogStore, writeHomeCache } from '../stores/catalog'
import { historyPct, useHistoryStore } from '../stores/history'
import { continueCards, type ContinueCard } from '../lib/continue-watching'
import { BANNERS, REAL_VIDEOS, COVER_GRADS, formatViews, type VideoItem } from '../homeData'
import {
  AREA_OPTIONS,
  DEFAULT_FILTERS,
  HEAT_OPTIONS,
  SORT_OPTIONS,
  TYPE_OPTIONS,
  activeChips,
  buildCategoryParams,
  clearFilter,
  describeFilters,
  filterDemo,
  hasFilters,
  matchesFilters,
  scoreHint,
  sortCards,
  yearOptions,
  type FilterKey,
  type HomeFilters,
  type Option,
  type SortKey
} from '../lib/catalog-filters'

const player = usePlayerStore()
const catalog = useCatalogStore()
const history = useHistoryStore()
const searchMatchOrder = { exact: 0, title: 1, similar: 2, other: 3 }

// ---------- toast（与发现页同款轻反馈） ----------
const toast = ref('')
let toastTimer: ReturnType<typeof setTimeout> | null = null
function notify(msg: string) {
  toast.value = msg
  if (toastTimer) clearTimeout(toastTimer)
  toastTimer = setTimeout(() => (toast.value = ''), 2600)
}

// ---------- 视图 / 筛选状态 ----------
/** 片库 = 服务端聚合结果；收藏 = 本地收藏（只有类型/年份可筛） */
const view = ref<'library' | 'favorites'>('library')
const filters = reactive<HomeFilters>({ ...DEFAULT_FILTERS })
/** 高级筛选默认收起：首屏要让位给海报，而不是四行 chip */
const panelOpen = ref(false)
const stats = ref<CatalogStats | null>(null)
/** 年份选项一次生成（跨年由组件重挂载兜底，不每分钟重算） */
const yearOpts = yearOptions()

interface Row {
  key: FilterKey
  label: string
  options: readonly Option[]
  value: string
}

/**
 * 筛选面板行 = 除「类型」外的维度（类型常驻快捷条，见工具栏）。
 * 重复出现两次会让用户以为「这两处是不同条件」。
 */
const rows = computed<Row[]>(() => {
  const all: Row[] = [
    { key: 'area', label: '地区', options: AREA_OPTIONS, value: filters.area },
    { key: 'year', label: '年份', options: yearOpts, value: filters.year },
    { key: 'heat', label: '热度', options: HEAT_OPTIONS, value: filters.heat }
  ]
  // 收藏条目没有地区与评分字段：留着这两行只会「点了必然 0 条」
  if (view.value === 'favorites') return all.filter((r) => r.key === 'year')
  return all
})

/** 单选维度：再点一次已选项 = 取消（回到该维度第一项） */
function pick(key: FilterKey, value: string) {
  const cur = key === 'heat' ? filters.heat : filters[key]
  const fallback = key === 'heat' ? 'all' : ''
  const next = cur === value ? fallback : value
  if (key === 'heat') filters.heat = next as HomeFilters['heat']
  else if (key === 'type') filters.type = next
  else if (key === 'area') filters.area = next
  else filters.year = next
  // 搜索态：结果是已聚合的一页，改条件只在这一页里重筛，不必再扇出一次全站请求
  if (!searchCards.value) void load()
}

function dropChip(key: FilterKey) {
  Object.assign(filters, clearFilter(filters, key))
  if (!searchCards.value) void load()
}

function clearAll() {
  Object.assign(filters, { ...DEFAULT_FILTERS, sort: filters.sort })
  query.value = ''
  searchQuery.value = ''
  searchCards.value = null
  void load()
}

/**
 * 退出搜索，回到浏览列表（筛选与排序保留）。
 * 搜索态必须有一条明确的退路：结果栏按钮、清空输入、Esc、再点一次「片库」都走这里，
 * 否则用户会卡在搜索结果里 —— 清空关键词后列表仍来自 searchCards 的旧结果。
 */
function exitSearch() {
  if (!searchCards.value && !query.value) return
  query.value = ''
  searchQuery.value = ''
  searchCards.value = null
  stats.value = null
  void load()
}

/** 工具条刷新：搜索态重跑同一次搜索，浏览态重拉当前条件 */
function refresh() {
  if (query.value.trim() && view.value === 'library') {
    void doSearch()
    return
  }
  void load()
}

function pickSort(s: SortKey) {
  filters.sort = s
  // 排序要回源：内核是在**排序后**才截断到 60 条，客户端只重排这 60 条会让
  // 「按评分排」拿到的是「按热门挑出来的 60 条」，与用户预期不是一回事。
  // 搜索态没有服务端排序可发（结果是已聚合的一页），本地重排即可。
  if (!searchCards.value) void load()
}

function switchView(v: 'library' | 'favorites') {
  if (view.value === v) {
    // 已经在这个标签上：再点一次当作「回到这个标签的默认列表」，用来退出搜索
    exitSearch()
    return
  }
  view.value = v
  query.value = ''
  searchCards.value = null
  stats.value = null
  // 收藏没有地区/评分字段，带着这两个条件切过去会必然空列表
  filters.area = ''
  filters.heat = 'all'
  void load()
}

const chips = computed(() => activeChips(filters))
/** 面板按钮上的角标：只数面板内的维度（类型在快捷条上自己会亮） */
const panelCount = computed(() => chips.value.filter((c) => c.key !== 'type').length)
const filtered = computed(() => hasFilters(filters))
/** 只数启用的源站：停用的站不参与聚合，算进去会虚高 */
const enabledSources = computed(() => catalog.sources.filter((s) => s.enabled).length || '—')

// ---------- 统一卡片视图模型 ----------
interface HomeCard {
  key: string
  title: string
  poster: string
  /** 封面角标：remarks / 时长 / LIVE */
  tag: string
  isLive?: boolean
  cat: string
  heat: string
  time: string
  channel: string
  chIcon: string
  grad: [string, string]
  /** 豆瓣评分（无则空，不能当 0 分展示） */
  score?: number
  /** 真实卡片：交给起播链路 */
  raw?: CatalogCard
  /** 收藏卡片：直接播放该收藏的首个片源 */
  favId?: string
  /** demo 卡片：直连起播 */
  demo?: VideoItem
}

function mapReal(c: CatalogCard): HomeCard {
  return {
    key: 'r-' + c.key,
    title: c.name,
    poster: catalog.posterUrl(c.poster),
    tag: c.remarks ?? '',
    cat: c.typeName ?? '聚合片源',
    heat: `▲ ${c.sourceCount} 站收录`,
    time: (c.updateTime ?? '').slice(0, 10),
    channel: [c.typeName, c.area, c.year].filter(Boolean).join(' · ') || '多站聚合',
    chIcon: (c.area ?? c.typeName ?? '聚')[0],
    grad: COVER_GRADS[c.key.length % COVER_GRADS.length],
    score: c.score,
    raw: c
  }
}

function mapFav(f: Favorite): HomeCard {
  return {
    key: 'f-' + f.id,
    title: f.name,
    poster: catalog.posterUrl(f.poster),
    tag: f.remarks ?? '',
    cat: f.typeName ?? '收藏',
    heat: '⭐ 已收藏',
    time: (f.createdAt ?? '').slice(0, 10),
    channel: `${f.sourceCount} 个片源`,
    chIcon: (f.typeName ?? '藏')[0],
    grad: COVER_GRADS[f.id.length % COVER_GRADS.length],
    favId: f.id
  }
}

/** 仅用于封面占位图（真实卡片的 typeName 基本命中不到，回落 🎞） */
const CAT_ICONS: Record<string, string> = { 电影: '🎬', 剧集: '📺', 动漫: '🐼', 综艺: '🎤' }

function mapDemo(v: VideoItem): HomeCard {
  return {
    key: 'd-' + v.id,
    title: v.title,
    poster: v.poster,
    tag: v.duration,
    isLive: v.isLive,
    cat: v.cat,
    heat: `▶ ${formatViews(v.views)}`,
    time: v.date,
    channel: v.channel,
    chIcon: v.channel[0],
    grad: v.grad,
    demo: v
  }
}

// ---------- 数据状态 ----------
const query = ref('')
const loading = ref(false)
const dataMode = ref<'real' | 'demo'>('demo')
const realCards = ref<CatalogCard[]>([])
const realFavs = ref<Favorite[]>([])
const searchCards = ref<CatalogCard[] | null>(null)
/** 当前 searchCards 对应的关键词（搜索失败保留旧结果时，标题不能显示成新关键词） */
const searchQuery = ref('')
/** 最近一次加载/搜索失败原因：保留已有真实数据，只显示提示与原位重试 */
const loadError = ref('')
const failures = ref<string[]>([])
/** 轮播专用：首次「无筛选」的结果（之后筛选不打断轮播） */
const bannerCards = ref<CatalogCard[]>([])
// ---------- P43 分页 ----------
// 旧版首页只发一次 pg=1 就结束，内核再截断 60 条 —— 一个 50 万条的片库只能看到首屏那 60 部。
const page = ref(1)
const hasMore = ref(false)
const moreLoading = ref(false)
/** 请求代次：换条件/换视图后，慢回来的「加载更多」不能覆盖新列表 */
let loadToken = 0

/** 拉取当前视图 + 当前筛选条件的真实数据（始终回到第 1 页） */
async function load() {
  const token = ++loadToken
  loading.value = true
  searchCards.value = null
  loadError.value = ''
  failures.value = []
  if (player.mode !== 'desktop') {
    dataMode.value = 'demo'
    hasMore.value = false
    loading.value = false
    return
  }

  // 只有「片库 + 默认筛选 + 默认排序」的第一页读写本地缓存，其余条件不进缓存以免串味
  const cacheable =
    view.value === 'library' && !hasFilters(filters) && filters.sort === DEFAULT_FILTERS.sort
  /** 本次结果来自缓存：静默刷新失败时保留旧数据，不回落演示数据 */
  let fromCache = false
  if (cacheable && !realCards.value.length) {
    const hit = readHomeCache()
    if (hit) {
      fromCache = true
      realCards.value = hit.cards
      failures.value = hit.failures ?? []
      stats.value = hit.stats ?? null
      page.value = hit.page || 1
      hasMore.value = hit.hasMore
      if (!bannerCards.value.length) bannerCards.value = hit.cards
      dataMode.value = 'real'
      // TTL 内：缓存即最终结果，不联网；过期：缓存先顶着，下面继续静默更新
      loading.value = false
      if (!hit.expired) return
    }
  }
  try {
    if (view.value === 'favorites') {
      await catalog.refreshFavorites()
      if (token !== loadToken) return
      realFavs.value = [...catalog.favorites]
      realCards.value = []
      page.value = 1
      hasMore.value = false
      dataMode.value = 'real'
      return
    }
    const r = (await catalog.rpc(
      RpcMethod.CatalogCategory,
      buildCategoryParams(filters, 1)
    )) as { cards: CatalogCard[]; failures: string[]; stats?: CatalogStats; hasMore?: boolean; page?: number }
    if (token !== loadToken) return
    realCards.value = r.cards
    realFavs.value = []
    failures.value = r.failures
    stats.value = r.stats ?? null
    page.value = r.page ?? 1
    hasMore.value = !!r.hasMore
    // 首次无筛选的那一批就是热门榜，留给轮播（筛选后再拉也不覆盖）
    if (!bannerCards.value.length && !hasFilters(filters)) bannerCards.value = r.cards
    dataMode.value = 'real'
    if (cacheable && r.cards.length) {
      writeHomeCache({
        cards: r.cards,
        hasMore: !!r.hasMore,
        page: r.page ?? 1,
        failures: r.failures,
        stats: stats.value
      })
    }
  } catch (e) {
    if (token !== loadToken) return
    if (fromCache) return
    // 慢网/超时：保留已有的真实数据与当前列表，只提示失败并给原地重试，绝不切回演示库
    const msg = (e as Error).message
    if (dataMode.value === 'real') {
      loadError.value = msg
      notify(`加载失败（${msg}），已保留当前内容，可点重试`)
    } else {
      hasMore.value = false
      loadError.value = msg
      notify(`真实片库加载失败（${msg}），请检查网络后重试`)
    }
  } finally {
    if (token === loadToken) loading.value = false
  }
}

/** 追加下一页（浏览态走 category、搜索态走 search；演示数据没有下一页） */
async function loadMore() {
  if (moreLoading.value || loading.value || !hasMore.value) return
  if (player.mode !== 'desktop' || dataMode.value !== 'real') return
  moreLoading.value = true
  const token = loadToken
  const nextPg = page.value + 1
  try {
    if (searchCards.value) {
      const r = (await catalog.rpc(RpcMethod.CatalogSearch, {
        q: query.value,
        pg: nextPg,
        similar: true
      })) as { cards: CatalogCard[]; failures: string[]; hasMore?: boolean; page?: number }
      if (token !== loadToken) return
      searchCards.value = mergeCards(searchCards.value, r.cards)
      page.value = r.page ?? nextPg
      hasMore.value = !!r.hasMore
    } else {
      const r = (await catalog.rpc(
        RpcMethod.CatalogCategory,
        buildCategoryParams(filters, nextPg)
      )) as { cards: CatalogCard[]; failures: string[]; hasMore?: boolean; page?: number }
      if (token !== loadToken) return
      realCards.value = mergeCards(realCards.value, r.cards)
      // 内核一次可能消费多页（窄条件填页循环），页码以它回显的为准，别自增
      page.value = r.page ?? nextPg
      hasMore.value = !!r.hasMore
    }
  } catch (e) {
    notify(`加载更多失败：${(e as Error).message}`)
  } finally {
    moreLoading.value = false
  }
}

async function doSearch() {
  const q = query.value.trim()
  if (!q) {
    // 空关键词提交 = 退出搜索；直接清 searchCards 会让列表变空（搜索时 realCards 已被清）
    if (searchCards.value) {
      exitSearch()
      notify('已回到浏览模式')
    }
    return
  }
  query.value = q
  if (view.value === 'favorites') return // 收藏走本地匹配，列表 computed 直接生效
  const token = ++loadToken
  loading.value = true
  if (player.mode === 'desktop') {
    try {
      const r = (await catalog.rpc(RpcMethod.CatalogSearch, { q, pg: 1, similar: true })) as {
        cards: CatalogCard[]
        failures: string[]
        hasMore?: boolean
        page?: number
      }
      if (token !== loadToken) return
      searchCards.value = r.cards
      searchQuery.value = q
      loadError.value = ''
      failures.value = r.failures
      realCards.value = []
      realFavs.value = []
      stats.value = null
      page.value = r.page ?? 1
      hasMore.value = !!r.hasMore
      dataMode.value = 'real'
      loading.value = false
      if (!r.cards.length) {
        notify(`「${q}」无结果${r.failures.length ? `（${r.failures.length} 个源站失败）` : ''}`)
      }
      return
    } catch (e) {
      if (token !== loadToken) return
      // 聚合失败不切演示库：保留已有片库/上一次搜索结果，给提示与原位重试
      const msg = (e as Error).message
      loadError.value = msg
      notify(`聚合搜索失败（${msg}），已保留当前内容，可点重试`)
      loading.value = false
      return
    }
  }
  dataMode.value = 'demo'
  hasMore.value = false
  loading.value = false
}

// ---------- 列表 / 标题 / 空态 ----------
const demoResult = computed(() => filterDemo(REAL_VIDEOS, filters, query.value))

const list = computed<HomeCard[]>(() => {
  if (dataMode.value === 'real') {
    if (view.value === 'favorites') {
      // 收藏保持「收藏时间倒序」，不参与排序维度
      const hit = query.value
        ? realFavs.value.filter((f) => f.name.toLowerCase().includes(query.value.trim().toLowerCase()))
        : realFavs.value
      return hit.filter((f) => matchesFilters(f, filters)).map(mapFav)
    }
    // 搜索结果是已聚合一页，客户端再过一遍同样的维度（与服务端语义一致）；
    // 浏览态服务端已过滤，这里只负责排序（≤60 条，开销可忽略）
    const src = searchCards.value ?? realCards.value
    const hit = searchCards.value ? src.filter((c) => matchesFilters(c, filters)) : src
    const ordered = sortCards(hit, filters.sort)
    if (searchCards.value) {
      ordered.sort((a, b) =>
        searchMatchOrder[a.searchMatch ?? 'other'] - searchMatchOrder[b.searchMatch ?? 'other']
      )
    }
    return ordered.map(mapReal)
  }
  if (view.value === 'favorites') return []
  return demoResult.value.items.map(mapDemo)
})

const secTitle = computed(() => {
  // 标题以「真的有搜索结果」为准：只输入没提交时不能谎称这是搜索结果
  if (searchCards.value) return `「${searchQuery.value}」的搜索结果`
  if (view.value === 'favorites') return '我的收藏'
  return describeFilters(filters)
})

/**
 * 覆盖率统计：浏览态用内核返回的 stats；搜索态内核不返回（搜索结果不报覆盖率），
 * 就在这一页结果里现算 —— 否则搜索后选「豆瓣 8+」筛出 0 条时无法解释原因。
 */
const effectiveStats = computed<CatalogStats | null>(() => {
  if (stats.value) return stats.value
  const src = searchCards.value
  if (!src) return null
  return {
    total: src.length,
    doubanScored: src.filter((c) => c.score != null).length,
    siteScored: src.filter((c) => c.siteScore != null).length,
    matched: 0,
    filtered: true
  }
})

const hint = computed(() => scoreHint(effectiveStats.value, filters))

const emptyTitle = computed(() => {
  // 收藏为空是「还没收藏」，不是「条件太窄」：两种空态的下一步动作不一样
  if (view.value === 'favorites' && !realFavs.value.length) return '还没有收藏'
  if (filtered.value || query.value) return '这些条件下没有内容'
  return '这里空空如也'
})

const emptyText = computed(() => {
  if (view.value === 'favorites') {
    if (!realFavs.value.length) return '去片库找一部收藏，收藏会在这里按时间倒序排'
    if (filtered.value || query.value) return '收藏里没有符合这些条件的影片（收藏不含地区与评分，这两个维度已隐藏）'
    return '还没有收藏影片，去片库找一部收藏吧'
  }
  if (dataMode.value === 'demo') {
    const un = demoResult.value.unsupported
    if (un.length) {
      const names = un.map((k) => (k === 'area' ? '地区' : '热度')).join('、')
      return `演示数据没有「${names}」字段，无法按它筛选；配置源站后可切回真实片库`
    }
    return query.value ? `没有找到与「${query.value}」相关的视频` : '演示库暂无该分类，换个条件看看'
  }
  if (searchCards.value) {
    // 搜索 + 筛选是叠加的：空结果要说清是「搜不到」还是「条件太窄」
    return filtered.value
      ? `「${searchQuery.value}」的结果里没有符合当前筛选的影片，放宽条件或清空筛选再试`
      : `「${searchQuery.value}」没有找到结果${failures.value.length ? `（${failures.value.length} 个源站失败）` : ''}`
  }
  if (query.value) {
    return `「${query.value}」没有找到结果${failures.value.length ? `（${failures.value.length} 个源站失败）` : ''}`
  }
  if (hint.value) return hint.value
  if (failures.value.length) {
    return `启用的源站暂未返回数据（${failures.value.length} 个源站失败），可在设置 → 内容源里同步预设库后重试`
  }
  return '这些条件下没有内容，试试放宽条件'
})

// ---------- 回到顶部 ----------
// 滚动容器是 App.vue 的 .content（全应用唯一的纵向滚动区），本组件不自己开滚动条。
const rootEl = ref<HTMLElement | null>(null)
let scrollEl: HTMLElement | null = null
const showBackTop = ref(false)
/** 滚过约一屏才出现：刚滚一点就浮出来的按钮只会挡内容 */
const BACK_TOP_AT = 600
function onContentScroll() {
  showBackTop.value = (scrollEl?.scrollTop ?? 0) > BACK_TOP_AT
}
function backToTop() {
  scrollEl?.scrollTo({ top: 0, behavior: 'smooth' })
}

/** 轮播只在「片库 + 无筛选 + 无搜索」时出现：筛选中它只会挤走结果 */
const showCarousel = computed(
  () =>
    view.value === 'library' &&
    !filtered.value &&
    !query.value &&
    banners.value.length > 0
)

// ---------- 继续观看 ----------
//
// 数据来自 `play_history`，首页再按作品合并跨片源记录。
// 只在片库默认态出现：搜索/筛选中它只会把结果往下推，用户此刻要的是结果不是导航。
const continueItems = computed(() => {
  if (view.value !== 'library' || filtered.value || query.value) return []
  return continueCards(history.items, player.tasks, new Set(history.dismissedContinue))
})
/** 继续观看是用户自己的进度，属于内容而非装饰：不再按屏高砍掉（矮窗口/手机上更要能续播） */
const showContinue = computed(() => continueItems.value.length > 0)

function posterOf(p?: string): string {
  return catalog.posterUrl(p)
}
function leftText(it: { positionSec: number; durationSec: number }): string {
  const left = Math.max(0, it.durationSec - it.positionSec)
  const m = Math.round(left / 60)
  return m >= 60 ? `剩 ${Math.floor(m / 60)} 小时` : `剩 ${Math.max(1, m)} 分钟`
}
async function resumeItem(it: PlayHistoryItem, restart = false): Promise<void> {
  try {
    await history.resume(it, restart)
  } catch (e) {
    notify(`播放失败：${(e as Error).message}`)
  }
}

// ---------- 统一右键菜单：首页所有影视卡共用一套条目与交互 ----------
// 从前「继续观看」和「海报卡」各写了一套菜单（定位/键盘/关闭逻辑重复），
// 现在统一走 CardContextMenu：条目按卡片类型组装，动作按 key 分发。
type CtxTarget =
  | { kind: 'poster'; card: HomeCard }
  | { kind: 'continue'; card: ContinueCard }

const ctxMenu = ref<{ title: string; subtitle: string; items: CardMenuAction[]; x: number; y: number } | null>(
  null
)
let ctxTarget: CtxTarget | null = null
let ctxAnchor: HTMLElement | null = null
const ctxOpenKey = ref('')

function ctxItemsFor(target: CtxTarget): CardMenuAction[] {
  if (target.kind === 'poster') {
    const v = target.card
    const items: CardMenuAction[] = [
      { key: 'play', label: v.favId ? '播放该片' : '播放', icon: IconPlayArrow },
      { key: 'fav', label: isFavCard(v) ? '取消收藏' : '收藏', icon: IconStar }
    ]
    if (!v.favId) items.push({ key: 'detail', label: '查看详情与全部片源', icon: IconInfoCircle })
    items.push({ key: 'divider', label: '', divider: true })
    items.push({ key: 'copy', label: '复制片名', icon: IconCopy })
    return items
  }
  const card = target.card
  return [
    { key: 'resume', label: '继续播放', icon: IconPlayArrow },
    { key: 'restart', label: '从本集开头播放', icon: IconRefresh },
    { key: 'fav', label: isContinueFav(card) ? '取消收藏' : '收藏', icon: IconStar },
    { key: 'divider', label: '', divider: true },
    { key: 'dismiss', label: '从继续观看移除', icon: IconMinusCircle }
  ]
}

function openCtxMenu(target: CtxTarget, anchor: HTMLElement, x: number, y: number): void {
  ctxTarget = target
  ctxAnchor = anchor
  ctxOpenKey.value = target.kind === 'continue' ? target.card.item.key : target.card.key
  ctxMenu.value = {
    title: target.card.title,
    subtitle: target.kind === 'poster' ? target.card.channel : target.card.episodeName,
    items: ctxItemsFor(target),
    x,
    y
  }
}

function onContinueContext(event: MouseEvent, card: ContinueCard): void {
  openCtxMenu({ kind: 'continue', card }, event.currentTarget as HTMLElement, event.clientX, event.clientY)
}

function onCardContext(event: MouseEvent, card: HomeCard): void {
  // 演示卡片没有真实源站：收藏/详情都无从发起，保留原生行为
  if (!card.raw && !card.favId) return
  openCtxMenu({ kind: 'poster', card }, event.currentTarget as HTMLElement, event.clientX, event.clientY)
}

/** 菜单键 / Shift+F10：键盘也能开到同一份菜单 */
function onCardKeyMenu(event: KeyboardEvent, target: CtxTarget): void {
  if (event.key !== 'ContextMenu' && !(event.shiftKey && event.key === 'F10')) return
  event.preventDefault()
  const anchor = event.currentTarget as HTMLElement
  const rect = anchor.getBoundingClientRect()
  openCtxMenu(target, anchor, rect.left + 12, rect.top + 12)
}

function closeCtxMenu(restoreFocus = false): void {
  const anchor = ctxAnchor
  ctxTarget = null
  ctxAnchor = null
  ctxOpenKey.value = ''
  ctxMenu.value = null
  if (restoreFocus) anchor?.focus({ preventScroll: true })
}

async function copyTitle(title: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(title)
    notify(`已复制片名「${title}」`)
  } catch {
    notify('复制失败：剪贴板不可用')
  }
}

async function selectCtxAction(key: string): Promise<void> {
  const target = ctxTarget
  closeCtxMenu(true)
  if (!target) return
  if (target.kind === 'poster') {
    const v = target.card
    if (key === 'play') await openCard(v)
    else if (key === 'fav') await toggleFav(v)
    else if (key === 'detail') {
      if (v.raw) await catalog.openCardDetail(v.raw).catch((e) => notify((e as Error).message))
    } else if (key === 'copy') await copyTitle(v.title)
    return
  }
  const card = target.card
  if (key === 'resume') await resumeItem(card.item)
  else if (key === 'restart') await resumeItem(card.item, true)
  else if (key === 'fav') await toggleContinueFav(card)
  else if (key === 'dismiss') {
    history.dismissFromContinue(card.historyKeys)
    notify('已从继续观看移除')
  }
}

watch(() => player.route, () => closeCtxMenu())
watch(continueItems, (cards) => {
  const target = ctxTarget
  if (target?.kind !== 'continue') return
  if (!cards.some(({ item }) => item.key === target.card.item.key)) closeCtxMenu()
})
// 手动把关键词删空（没按搜索键/清空按钮）也要真的回到浏览，
// 否则列表仍显示旧搜索结果，而结果栏标题已经变回浏览态，像是点了没反应
watch(query, (v) => {
  if (!v.trim() && searchCards.value) exitSearch()
})

/**
 * 历史刷新：起播/播完都会改记录，但首页是保活页（onMounted 只跑一次）。
 * 用 1.2s 合并窗口跟随 `playSeq`，别把每集切换都变成一次 RPC。
 */
let histTimer: ReturnType<typeof window.setTimeout> | null = null
function refreshHistorySoon(): void {
  if (player.mode !== 'desktop' || histTimer !== null) return
  histTimer = window.setTimeout(() => {
    histTimer = null
    void history.refresh().catch(() => {})
  }, 1200)
}
watch(() => player.playSeq, refreshHistorySoon)

// ---------- 卡片交互 ----------
/** 演示卡片（直链）自管的起播锁；真实影片的起播状态统一放 catalog.boot */
const playingKey = ref('')
const bootKey = computed(() => catalog.boot?.key ?? '')
const busyKey = computed(() => bootKey.value || playingKey.value)
const bootElapsed = ref(0)
let bootTicker: ReturnType<typeof window.setInterval> | null = null
watch(
  () => catalog.boot,
  (b) => {
    if (b) {
      bootElapsed.value = 0
      if (bootTicker === null) {
        bootTicker = window.setInterval(() => {
          const cur = catalog.boot
          if (!cur) return
          bootElapsed.value = Math.max(0, Math.round((Date.now() - cur.startedAt) / 1000))
        }, 400)
      }
    } else if (bootTicker !== null) {
      window.clearInterval(bootTicker)
      bootTicker = null
      bootElapsed.value = 0
    }
  }
)
onBeforeUnmount(() => {
  if (bootTicker !== null) window.clearInterval(bootTicker)
})
const bootText = computed(() => {
  const b = catalog.boot
  if (!b) return ''
  if (b.phase === 'detail') {
    return b.attempts > 1 ? `正在获取片源（${b.attempt}/${b.attempts}）…` : '正在获取片源…'
  }
  if (b.phase === 'task') return '正在创建播放任务…'
  return '正在起播…'
})
const bootHint = computed(() => {
  const b = catalog.boot
  if (!b) return ''
  if (b.phase === 'detail' && bootElapsed.value >= 6) return '源站响应较慢，稍后会自动换下一个片源'
  if (b.phase === 'task' && bootElapsed.value >= 6) return '源站较慢，任务仍在创建中'
  return bootElapsed.value >= 3 ? '正在准备播放…' : ''
})
const bootError = ref('')
const lastBootCard = ref<HomeCard | null>(null)

async function openCard(card: HomeCard) {
  if (card.raw) {
    if (busyKey.value) return
    lastBootCard.value = card
    bootError.value = ''
    try {
      await catalog.playCard(card.raw, card.key)
    } catch (e) {
      if ((e as Error).name === 'BootCancelled') {
        notify('已取消起播')
        return
      }
      bootError.value = (e as Error).message
      notify(`起播失败：${(e as Error).message}`)
    }
    return
  }
  if (card.favId) {
    await playFavoriteCard(card.favId)
    return
  }
  if (card.demo && !playingKey.value) {
    playingKey.value = card.key
    try {
      catalog.setLooseContext(card.demo.title, '演示片源')
      await Promise.race([
        player.playDirect(card.demo.src, card.demo.title),
        new Promise((_, reject) =>
          window.setTimeout(() => reject(new Error('起播超时（15s 无响应）')), 15_000)
        )
      ])
      notify(`已切换到播放页：${card.demo.title}`)
    } catch (e) {
      notify(`起播失败：${(e as Error).message}`)
    } finally {
      playingKey.value = ''
    }
  }
}

function retryBoot() {
  if (!lastBootCard.value) return
  void openCard(lastBootCard.value)
}
function cancelBoot() {
  catalog.cancelBoot()
}

function onPosterErr(e: Event) {
  ;(e.target as HTMLImageElement).style.display = 'none'
}

// ---------- 轮播 ----------
interface Banner {
  key: string
  title: string
  meta: string
  gradBg: string
  img: string
  blur: boolean
  card: HomeCard
}
const banners = computed<Banner[]>(() => {
  if (dataMode.value === 'real') {
    const src = bannerCards.value.length ? bannerCards.value : realCards.value
    // 今日热门取前 10 部：轮播是首页唯一的「榜单」入口，只放 4 部撑不起这个位置
    return src.slice(0, 10).map((c) => {
      const card = mapReal(c)
      return {
        key: card.key,
        title: c.name,
        meta: [c.typeName, c.area, c.year].filter(Boolean).join(' · ') || '聚合片源',
        gradBg: `linear-gradient(120deg, ${card.grad[0]}, ${card.grad[1]})`,
        img: card.poster,
        blur: true,
        card
      }
    })
  }
  return BANNERS.map((v) => ({
    key: v.id,
    title: v.title,
    meta: `${formatViews(v.views)} 次播放 · ${v.duration} · ${v.channel}`,
    gradBg: `linear-gradient(120deg, ${v.grad[0]}, ${v.grad[1]})`,
    img: v.poster,
    blur: false,
    card: mapDemo(v)
  }))
})

function onBannerImgErr(e: Event) {
  ;(e.target as HTMLImageElement).style.display = 'none'
}

// ---------- 推荐位信息：当前这部的评分 / 简介 / 主创 ----------
//
// 列表接口只带评分与热度，简介、主演只在详情接口里。按「当前这张」懒加载并缓存：
// 轮播切到新片才发一次请求，同一部来回切不重复打源站；失败只让简介退化为「暂无」，
// 不影响轮播与起播。
interface HeroInfo {
  loading: boolean
  intro: string
  actor: string
  director: string
}
const heroInfos = ref<Record<string, HeroInfo>>({})
/** 每张卡片各取各的信息：简介卡跟着这张一起滑动，所以按卡片取而不是按「当前索引」 */
function infoOf(card: HomeCard): HeroInfo | undefined {
  return card.raw ? heroInfos.value[card.raw.key] : undefined
}
function introOf(card: HomeCard): string {
  return infoOf(card)?.intro ?? ''
}
function actorOf(card: HomeCard): string {
  return infoOf(card)?.actor ?? ''
}
function directorOf(card: HomeCard): string {
  return infoOf(card)?.director ?? ''
}
/** 主评分：豆瓣优先，其次站内，最后 TMDB 人气分（无评分不显示，不能当 0 分） */
function scoreOf(card: HomeCard): number {
  const raw = card.raw
  return raw ? raw.score ?? raw.siteScore ?? raw.tmdb?.rating ?? 0 : 0
}
function scoreLabelOf(card: HomeCard): string {
  const raw = card.raw
  if (!raw) return ''
  return raw.score ? '豆瓣' : raw.siteScore ? '站内' : 'TMDB'
}

/** 采集站简介常带 HTML：剥标签 + 还原实体 + 压缩空白（与详情弹层同款） */
function cleanIntro(raw: string): string {
  if (!raw) return ''
  const text = raw
    .replace(/<br\s*\/?>/gi, '\n')
    .replace(/<\/(p|div|li)>/gi, '\n')
    .replace(/<[^>]*>/g, '')
    .replace(/&nbsp;/gi, ' ')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&quot;/gi, '"')
    .replace(/&apos;|&#0?39;/gi, "'")
    .replace(/&#(\d+);/g, (_, n: string) => String.fromCodePoint(Number(n)))
    .replace(/&amp;/gi, '&')
  return text.replace(/[ \t]+/g, ' ').replace(/\n{3,}/g, '\n\n').trim()
}

async function ensureHeroInfo(card?: HomeCard): Promise<void> {
  const raw = card?.raw
  const entry = raw?.entries?.[0]
  if (dataMode.value !== 'real' || !raw || !entry) return
  if (heroInfos.value[raw.key]) return
  heroInfos.value = { ...heroInfos.value, [raw.key]: { loading: true, intro: '', actor: '', director: '' } }
  let detail: { content?: string; actor?: string; director?: string } | null = null
  try {
    detail = await catalog.fetchDetail(entry.api, entry.vodId, entry.sourceId)
  } catch {
    /* 简介失败不影响轮播：下面按空信息收尾，UI 显示「暂无简介」 */
  }
  heroInfos.value = {
    ...heroInfos.value,
    [raw.key]: {
      loading: false,
      intro: cleanIntro(detail?.content ?? ''),
      actor: detail?.actor ?? '',
      director: detail?.director ?? ''
    }
  }
}

const slideIdx = ref(0)
/** 轨道位：首尾各插一张克隆（0 = 末张克隆，n+1 = 首张克隆），真实位从 1 开始 */
const slidePos = ref(0)
/** 归位到真实位的那一帧要瞬时切换：带过渡归位会看到整条轨道倒着滑回去 */
const slideAnim = ref(true)
const slidesEl = ref<HTMLElement | null>(null)
let slideTimer: ReturnType<typeof setInterval> | null = null
/** 跨首尾的动画是否在跑（从落到克隆位到归位之间） */
let wrapping = false
let settling: Promise<void> | null = null

/**
 * 轨道内容：首尾各克隆一张。
 * 有了克隆位，「末张 → 首张」和「首张 → 末张」才能都保持同一个滑动方向，
 * 走到克隆位后再静默换成真实位，接缝对用户不可见。
 */
const loopBanners = computed<Banner[]>(() => {
  const list = banners.value
  if (list.length <= 1) return list
  const last = list[list.length - 1]
  const first = list[0]
  return [{ ...last, key: `${last.key}@tail` }, ...list, { ...first, key: `${first.key}@head` }]
})

function isClonePos(): boolean {
  const n = banners.value.length
  return n > 1 && (slidePos.value === 0 || slidePos.value === n + 1)
}

/**
 * 动画停在克隆位后静默换回真实位（视觉完全相同，用户看不出这一帧）。
 * 关过渡的那一帧必须先落地（等 nextTick + 强制回流），下一次改 transform 才会重新起过渡。
 */
function settleClone(): Promise<void> {
  if (settling) return settling
  const n = banners.value.length
  if (n <= 1 || !isClonePos()) {
    wrapping = false
    return Promise.resolve()
  }
  settling = (async () => {
    slideAnim.value = false
    slidePos.value = slidePos.value === 0 ? n : 1
    await nextTick()
    void slidesEl.value?.offsetWidth
    slideAnim.value = true
    wrapping = false
    settling = null
  })()
  return settling
}

/** 等这次翻页动画落地：跨首尾还没走完就换目标，会看到整屏画面瞬移 */
function waitSlideIdle(): Promise<void> {
  const el = slidesEl.value
  if (!el) return Promise.resolve()
  return new Promise<void>((resolve) => {
    let timer = 0
    const finish = () => {
      el.removeEventListener('transitionend', onEnd)
      window.clearTimeout(timer)
      resolve()
    }
    const onEnd = (e: TransitionEvent) => {
      if (e.target !== el || e.propertyName !== 'transform') return
      finish()
    }
    el.addEventListener('transitionend', onEnd)
    // 兜底：窗口隐藏/过渡被取消时不会有 transitionend
    timer = window.setTimeout(finish, 700)
  })
}

function onSlideTransitionEnd(e: TransitionEvent) {
  if (e.target !== slidesEl.value || e.propertyName !== 'transform') return
  void settleClone()
}

async function goSlide(i: number, dir: 0 | 1 | -1 = 0) {
  const n = banners.value.length
  if (!n) return
  if (n === 1) {
    slideIdx.value = 0
    slidePos.value = 0
    return
  }
  // 上一次跨首尾还在滑：先等它落地并归位，再从真实位接着滑
  if (wrapping) await waitSlideIdle()
  await settleClone()
  const target = ((i % n) + n) % n
  const cur = slideIdx.value
  if (dir === 1 && cur === n - 1 && target === 0) {
    // 末张 → 首张：多走一格落到首张克隆，方向不调头
    wrapping = true
    slidePos.value = n + 1
  } else if (dir === -1 && cur === 0 && target === n - 1) {
    // 首张 → 末张：多走一格落到末张克隆
    wrapping = true
    slidePos.value = 0
  } else {
    slidePos.value = target + 1
  }
  slideIdx.value = target
  restartSlideTimer()
}
/** hover 暂停：用户正在看/正要点「立即播放」时别自动翻走 */
let slidePaused = false
function pauseSlide() {
  slidePaused = true
  if (slideTimer) clearInterval(slideTimer)
  slideTimer = null
}
function resumeSlide() {
  slidePaused = false
  restartSlideTimer()
}
function restartSlideTimer() {
  if (slideTimer) clearInterval(slideTimer)
  // prefers-reduced-motion：不自动翻页（翻页动画对前庭敏感用户是干扰）
  if (slidePaused || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
  slideTimer = setInterval(() => {
    void goSlide(slideIdx.value + 1, 1)
  }, 5000)
}
watch(
  () => banners.value.length,
  (n) => {
    const keep = slideIdx.value < n ? slideIdx.value : 0
    slideIdx.value = keep
    // 换了一批片：轨道位跟着重算，且这一帧不要过渡（否则新列表会从旧位置滑进来）
    wrapping = false
    slideAnim.value = false
    slidePos.value = n > 1 ? keep + 1 : 0
    void nextTick(() => {
      slideAnim.value = true
    })
  },
  { immediate: true }
)
// 轮播切到哪张就补哪张的简介/主创，并**顺手预取后面两张**：
// 切页要跨 0.55s 的滑动动画，等露出新片再请求就会看到「简介加载中…」的二次跳变。
// 结果按片缓存，重复经过不重复请求。
watch(
  () => [slideIdx.value, banners.value[slideIdx.value]?.card.raw?.key ?? ''],
  () => {
    const n = banners.value.length
    if (!n) return
    for (const offset of [0, 1, 2]) {
      void ensureHeroInfo(banners.value[(slideIdx.value + offset) % n]?.card)
    }
  },
  { immediate: true }
)

let touchX = 0
function onTouchStart(e: TouchEvent) {
  touchX = e.touches[0].clientX
}
function onTouchEnd(e: TouchEvent) {
  const dx = e.changedTouches[0].clientX - touchX
  if (Math.abs(dx) < 40) return
  const dir = dx < 0 ? 1 : -1
  void goSlide(slideIdx.value + dir, dir)
}

const favBusyKey = ref('')
/** 收藏按「片名 + 年份」匹配：采集站卡片没有收藏 id，同名不同年要分开算 */
function favoriteOf(card?: CatalogCard): Favorite | undefined {
  if (!card) return undefined
  return catalog.favorites.find((f) => f.name === card.name && (f.year ?? '') === (card.year ?? ''))
}

/** 卡片右上角星标：收藏 / 取消收藏（只对真实片库卡片生效，演示数据不给收藏） */
async function toggleFav(v: HomeCard): Promise<void> {
  if (v.favId) {
    try {
      await catalog.removeFavorite(v.favId)
      notify(`已取消收藏「${v.title}」`)
      realFavs.value = [...catalog.favorites]
    } catch (e) {
      notify(`取消收藏失败：${(e as Error).message}`)
    }
    return
  }
  const card = v.raw
  if (!card || favBusyKey.value) return
  favBusyKey.value = v.key
  try {
    const hit = favoriteOf(card)
    if (hit) {
      await catalog.removeFavorite(hit.id)
      notify(`已取消收藏「${v.title}」`)
    } else {
      await catalog.addFavorite({ card })
      notify(`已收藏「${v.title}」，可在「收藏」页签查看`)
    }
    realFavs.value = [...catalog.favorites]
  } catch (e) {
    notify(`收藏失败：${(e as Error).message}`)
  } finally {
    favBusyKey.value = ''
  }
}

/** 收藏态：收藏页签的卡片看 favId，片库卡片按片名+年份匹配 */
function isFavCard(v: HomeCard): boolean {
  return !!(v.favId || (v.raw && favoriteOf(v.raw)))
}

// ---- 继续观看：收藏（历史记录没有聚合卡片，用当前片源合成一张最小卡片） ----
const continueFavBusy = ref('')
function isContinueFav(card: ContinueCard): boolean {
  return !!favoriteByTitle(catalog.favorites, card.item.title)
}

async function toggleContinueFav(card: ContinueCard): Promise<void> {
  if (continueFavBusy.value) return
  continueFavBusy.value = card.item.key
  try {
    const hit = favoriteByTitle(catalog.favorites, card.item.title)
    if (hit) {
      await catalog.removeFavorite(hit.id)
      notify(`已取消收藏「${card.title}」`)
    } else {
      const synth = cardFromHistory(card.item)
      if (!synth) {
        notify('这条记录缺少片源信息，无法收藏')
        return
      }
      await catalog.addFavorite({ card: synth })
      notify(`已收藏「${card.title}」，可在「收藏」页签查看`)
    }
    realFavs.value = [...catalog.favorites]
  } catch (e) {
    notify(`收藏失败：${(e as Error).message}`)
  } finally {
    continueFavBusy.value = ''
  }
}

// ---- 收藏页签：播放 / 追更检查（原媒体库能力，收敛到首页） ----
async function playFavoriteCard(favId: string): Promise<void> {
  try {
    await catalog.openFavorite(favId)
    const src = catalog.favoriteSources[0]
    const ep = src?.episodes?.[0]
    if (!src || !ep) {
      notify('该片源暂无剧集')
      return
    }
    const title = catalog.favorites.find((f) => f.id === favId)?.name ?? ''
    await catalog.playFavoriteEpisode(ep, title, src.episodes, {
      siteName: src.siteName,
      api: src.api,
      vodId: src.vodId,
      groups: [{ from: src.siteName || '片源', episodes: src.episodes }],
      groupIndex: 0
    })
  } catch (e) {
    notify(`播放失败：${(e as Error).message}`)
  }
}

async function checkFavUpdates(): Promise<void> {
  try {
    const list = await catalog.refreshFavoriteUpdates()
    notify(
      list.length
        ? `${list.length} 部收藏有更新（共 +${list.reduce((n, u) => n + u.added, 0)} 集）`
        : '全部收藏暂无更新'
    )
    realFavs.value = [...catalog.favorites]
  } catch (e) {
    notify((e as Error).message)
  }
}

onMounted(() => {
  restartSlideTimer()
  // 回到顶部按钮跟着 .content 的滚动位置走
  scrollEl = (rootEl.value?.closest('.content') as HTMLElement | null) ?? null
  scrollEl?.addEventListener('scroll', onContentScroll, { passive: true })
  onContentScroll()
  // 页头要显示「N 个源站」，发现页没进过也得有数
  if (!catalog.sources.length) catalog.refreshSources().catch(() => {})
  // 收藏状态：卡片上的星标要判断「已收藏」，进首页先拉一次（保活页只跑一次）
  if (player.mode === 'desktop' && !catalog.favorites.length) {
    catalog.refreshFavorites().catch(() => {})
  }
  // 继续观看：首页保活，进过一次就要有数据；之后靠 playSeq 增量刷新
  if (player.mode === 'desktop') void history.refresh().catch(() => {})
  void load()
})
onBeforeUnmount(() => {
  if (slideTimer) clearInterval(slideTimer)
  if (histTimer !== null) window.clearTimeout(histTimer)
  scrollEl?.removeEventListener('scroll', onContentScroll)
  scrollEl = null
})
</script>

<template>
  <section ref="rootEl" class="home-view">
    <!-- 工具条：搜索（核心动作）+ 类型快捷筛选 + 高级筛选，宽屏一行、窄屏自动折行 -->
    <div class="toolbar" data-tauri-drag-region="deep">
      <div class="search-bar" data-tauri-drag-region="false">
        <AInput
          v-model="query"
          class="search-input"
          :placeholder="view === 'favorites' ? '搜索收藏' : '搜索影片、剧集'"
          aria-label="搜索影片或剧集"
          allow-clear
          @press-enter="doSearch"
          @clear="exitSearch"
          @keydown.esc="exitSearch"
        >
          <template #prefix><IconSearch /></template>
        </AInput>
        <AButton class="search-go" :loading="loading" @click="doSearch">搜索</AButton>
      </div>

      <!-- 快捷分类条：类型常驻（最高频的一维），高级筛选收进按钮 -->
      <div class="qb-types" role="group" aria-label="类型">
        <button
          v-for="o in TYPE_OPTIONS"
          :key="o.key || 'all'"
          class="type-chip"
          :class="{ active: filters.type === o.key }"
          :title="o.hint ?? ''"
          @click="pick('type', o.key)"
        >
          {{ o.label }}
        </button>
      </div>

      <!-- 片库 / 收藏 两段；「发现」已移除：在线搜索与分类浏览都并进本页，不重复第二套 -->
      <div class="segmented view-seg" role="tablist" aria-label="视图">
        <button
          role="tab"
          :aria-selected="view === 'library'"
          :class="{ active: view === 'library' }"
          @click="switchView('library')"
        >
          片库
        </button>
        <button
          role="tab"
          :aria-selected="view === 'favorites'"
          :class="{ active: view === 'favorites' }"
          @click="switchView('favorites')"
        >
          收藏
        </button>
      </div>
      <button
        class="icon-btn"
        :disabled="loading"
        :title="searchCards ? '重新搜索' : '按当前条件重新拉取'"
        aria-label="刷新片库"
        @click="refresh"
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round">
          <path d="M20 11a8 8 0 1 0-2.6 6.3" />
          <path d="M20 5v6h-6" />
        </svg>
      </button>
      <button
        class="filter-btn"
        :class="{ on: panelOpen, armed: panelCount > 0 }"
        :aria-expanded="panelOpen"
        @click="panelOpen = !panelOpen"
      >
        <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round">
          <path d="M4 6h16M7 12h10M10 18h4" />
        </svg>
        筛选
        <span v-if="panelCount" class="fb-count">{{ panelCount }}</span>
      </button>
    </div>

    <!-- 高级筛选：默认收起，展开后每个维度一行（行内单选，行间「与」） -->
    <div v-if="panelOpen" class="filter-panel">
      <div v-for="row in rows" :key="row.key" class="fp-row">
        <span class="fp-label">{{ row.label }}</span>
        <div class="fp-chips" role="group" :aria-label="row.label">
          <button
            v-for="o in row.options"
            :key="o.key || 'all'"
            class="chip"
            :class="{ active: row.value === o.key }"
            :title="o.hint ?? ''"
            @click="pick(row.key, o.key)"
          >
            {{ o.label }}
          </button>
        </div>
      </div>
      <div class="fp-foot">
        <p class="fp-note">条件按<b>「与」</b>组合，行内单选（再点取消）；地区已含站方别名</p>
        <button v-if="chips.length" class="fp-clear" @click="clearAll">清空条件</button>
      </div>
    </div>

    <!-- 已选条件回显：随时能看出「现在到底筛了什么」 -->
    <div v-if="chips.length" class="active-filters">
      <span class="af-label">已选</span>
      <button v-for="c in chips" :key="c.key" class="af-chip" :title="`移除 ${c.label}`" @click="dropChip(c.key)">
        {{ c.label }}<span class="af-x" aria-hidden="true">×</span>
      </button>
      <button class="af-clear" @click="clearAll">清空全部</button>
    </div>

    <!-- 推荐位：只在「片库 · 无筛选 · 无搜索」时出现 -->
    <div
      v-if="showCarousel"
      class="hero"
      role="region"
      aria-label="推荐"
      @mouseenter="pauseSlide"
      @mouseleave="resumeSlide"
      @focusin="pauseSlide"
      @focusout="resumeSlide"
      @touchstart.passive="onTouchStart"
      @touchend.passive="onTouchEnd"
      @contextmenu.prevent
    >
      <div
        ref="slidesEl"
        class="slides"
        :class="{ 'no-anim': !slideAnim }"
        :style="{ transform: `translateX(-${slidePos * 100}%)` }"
        @transitionend="onSlideTransitionEnd"
        @transitioncancel="onSlideTransitionEnd"
      >
        <div v-for="(b, i) in loopBanners" :key="b.key" class="slide">
          <div class="slide-bg" :style="{ background: b.gradBg }"></div>
          <img v-if="b.img" :src="b.img" class="slide-img" alt="" @error="onBannerImgErr" />
          <div class="slide-shade"></div>
          <div class="slide-info">
            <span class="slide-tag">{{ dataMode === 'real' ? '今日热门' : '编辑推荐' }}</span>
            <h2>{{ b.title }}</h2>
            <p class="slide-meta">{{ b.meta }}</p>
            <div class="slide-ops">
              <button class="btn primary slide-play" :disabled="!!busyKey" @click="openCard(b.card)">
                <span class="play-tri" aria-hidden="true"></span>
                {{ bootKey === b.card.key || playingKey === b.card.key ? `起播中 ${bootElapsed || 0}s` : '立即播放' }}
              </button>
            </div>
          </div>

          <!-- 这部片的评分 / 简介 / 主创：跟着这张一起滑动；无边框，直接排在背景上 -->
          <div v-if="b.card.raw" class="slide-intro">
            <div class="si-top">
              <span v-if="scoreOf(b.card)" class="si-score">
                <b>{{ scoreOf(b.card).toFixed(1) }}</b><i>{{ scoreLabelOf(b.card) }}</i>
              </span>
              <span class="si-stat">{{ b.card.raw.sourceCount }} 站收录</span>
              <span v-if="b.card.raw.hits" class="si-stat">{{ formatViews(b.card.raw.hits) }} 次播放</span>
              <span v-if="b.card.raw.remarks" class="si-stat">{{ b.card.raw.remarks }}</span>
            </div>
            <p class="si-label">剧情简介</p>
            <p class="si-text" :class="{ dim: !introOf(b.card) }">
              {{ infoOf(b.card)?.loading ? '简介加载中…' : introOf(b.card) || '暂无简介' }}
            </p>
            <p v-if="actorOf(b.card)" class="si-cast"><b>主演</b><span>{{ actorOf(b.card) }}</span></p>
            <p v-if="directorOf(b.card)" class="si-cast"><b>导演</b><span>{{ directorOf(b.card) }}</span></p>
          </div>
          <!-- 演示数据没有详情接口：退回到平台说明 -->
          <div v-else class="slide-intro si-demo">
            <p class="hi-kicker">POLYFRAME PLAYER</p>
            <h3 class="hi-title">一个播放器，聚合你的全部片源</h3>
            <ul class="hi-list">
              <li><b>多源聚合</b><span>一次搜索命中全部源站</span></li>
              <li><b>多线路自愈</b><span>按健康度自动换线、绕行</span></li>
              <li><b>预缓存连播</b><span>下一集提前下好，选集秒开</span></li>
            </ul>
            <p class="hi-foot">已启用 <b>{{ enabledSources }}</b> 个源站 · 支持断点续播与弹幕</p>
          </div>

          <img v-if="b.img" :src="b.img" class="slide-poster" alt="" @error="onBannerImgErr" />
          <div v-if="i === slidePos" class="slide-live" aria-hidden="true"></div>
        </div>
      </div>

      <button class="car-btn prev" data-tv-skip="1" aria-label="上一张" @click="goSlide(slideIdx - 1, -1)">‹</button>
      <button class="car-btn next" data-tv-skip="1" aria-label="下一张" @click="goSlide(slideIdx + 1, 1)">›</button>
      <div class="dots">
        <button
          v-for="(b, i) in banners"
          :key="b.key"
          class="dot"
          data-tv-skip="1"
          :class="{ on: i === slideIdx }"
          :aria-label="`第 ${i + 1} 张`"
          @click="goSlide(i)"
        ></button>
      </div>
    </div>

    <!-- 继续观看：接着上次的地方看，不用先找片 -->
    <section v-if="showContinue" class="row-block" aria-label="继续观看" @contextmenu.prevent>
      <div class="row-head">
        <h3>继续观看</h3>
        <span class="row-sub">上次看到的位置</span>
      </div>
      <div class="row-track">
        <article
          v-for="card in continueItems"
          :key="card.item.key"
          class="c-card"
          role="button"
          tabindex="0"
          :aria-label="`继续观看 ${card.title}`"
          :aria-busy="catalog.boot?.key === card.item.key"
          aria-haspopup="menu"
          :aria-expanded="ctxOpenKey === card.item.key"
          @click="resumeItem(card.item)"
          @keydown.enter.prevent="resumeItem(card.item)"
          @keydown.space.prevent="resumeItem(card.item)"
          @keydown="onCardKeyMenu($event, { kind: 'continue', card })"
          @contextmenu.prevent="onContinueContext($event, card)"
        >
          <div class="c-poster">
            <img v-if="card.poster" :src="posterOf(card.poster)" class="c-img" loading="lazy" draggable="false" alt="" @error="onPosterErr" />
            <span v-else class="c-ph" aria-hidden="true">▶</span>
            <span class="c-resume" aria-hidden="true">
              <span class="play-tri"></span>
            </span>
            <!-- 悬停收藏：这条记录带源站信息才可收藏 -->
            <button
              v-if="card.item.api && card.item.vodId"
              class="c-fav"
              data-tv-skip="1"
              :class="{ on: isContinueFav(card), busy: continueFavBusy === card.item.key }"
              :title="isContinueFav(card) ? '取消收藏' : '收藏'"
              :aria-label="isContinueFav(card) ? `取消收藏 ${card.title}` : `收藏 ${card.title}`"
              @click.stop="toggleContinueFav(card)"
              @keydown.stop
            >
              <svg
                viewBox="0 0 24 24"
                width="13"
                height="13"
                :fill="isContinueFav(card) ? 'currentColor' : 'none'"
                stroke="currentColor"
                stroke-width="1.8"
                stroke-linecap="round"
                stroke-linejoin="round"
              >
                <path d="m12 3.7 2.6 5.3 5.8.8-4.2 4.1 1 5.8-5.2-2.8-5.2 2.8 1-5.8-4.2-4.1 5.8-.8z" />
              </svg>
            </button>
            <span class="c-bar"><i :style="{ width: historyPct(card.item) + '%' }"></i></span>
          </div>
          <div class="c-meta">
            <div class="c-title" :title="card.title">{{ card.title }}</div>
            <div class="c-sub">
              <span class="c-ep">{{ card.episodeName || '上次进度' }}</span>
              <span class="c-left">{{ catalog.boot?.key === card.item.key ? '正在续播…' : leftText(card.item) }}</span>
            </div>
          </div>
        </article>
      </div>
    </section>

    <!-- 结果栏：标题说清当前条件，排序放右侧 -->
    <div class="sec-head">
      <h3>{{ secTitle }}</h3>
      <span class="sec-count">{{ list.length }} 部</span>
      <!-- 搜索态的退路：清空输入之外再给一个显眼入口，别让人卡在结果里 -->
      <button v-if="searchCards || query" type="button" class="sec-back" @click="exitSearch">
        <span class="sb-ico" aria-hidden="true">←</span>退出搜索
      </button>
      <!-- 收藏页签：追更检查（原媒体库能力） -->
      <button v-if="view === 'favorites' && list.length" type="button" class="sec-back" @click="checkFavUpdates">
        <IconRefresh /> 检查更新
      </button>
      <!-- 只在演示数据时挂提示：真实数据下这枚徽章是纯噪音 -->
      <span
        v-if="dataMode !== 'real'"
        class="sec-badge"
        :title="`演示数据 · ${enabledSources} 个源站聚合（未连接真实源站）`"
      >
        演示数据
      </span>
      <div v-if="view === 'library'" class="sort-seg segmented" role="group" aria-label="排序">
        <button
          v-for="s in SORT_OPTIONS"
          :key="s.key"
          :class="{ active: filters.sort === s.key }"
          :title="s.hint ?? ''"
          @click="pickSort(s.key as SortKey)"
        >
          {{ s.label }}
        </button>
      </div>
    </div>

    <!-- 加载/搜索失败：保留已有内容，给出失败原因与原位重试 -->
    <div v-if="loadError" class="boot-alert load-alert" role="alert">
      <div class="ba-text">
        <strong>加载没成功</strong>
        <span class="dim">{{ loadError }}</span>
      </div>
      <div class="ba-ops">
        <button class="btn sm primary" :disabled="loading" @click="refresh">重试</button>
        <button class="btn sm ghost" @click="loadError = ''">知道了</button>
      </div>
    </div>

    <!-- 评分覆盖率提示：筛选命中少时先解释「是源站没给分」 -->
    <div v-if="hint" class="filter-hint">{{ hint }}</div>

    <!-- 起播失败：完整原因 + 原地重试 -->
    <div v-if="bootError" class="boot-alert">
      <div class="ba-text">
        <strong>起播没成功</strong>
        <span class="dim">{{ bootError }}</span>
      </div>
      <div class="ba-ops">
        <button class="btn sm primary" :disabled="!!busyKey" @click="retryBoot">重试</button>
        <button class="btn sm ghost" @click="bootError = ''">知道了</button>
      </div>
    </div>

    <!-- 骨架屏 -->
    <div v-if="loading" class="poster-grid">
      <div v-for="i in 12" :key="i" class="p-card sk">
        <div class="sk-poster"></div>
        <div class="sk-line w80"></div>
        <div class="sk-line w50"></div>
      </div>
    </div>

    <!-- 海报网格 -->
    <div v-else-if="list.length" class="poster-grid">
      <article
        v-for="v in list"
        :key="v.key"
        class="p-card"
        :class="{ playing: busyKey === v.key }"
        role="button"
        tabindex="0"
        :aria-label="`播放 ${v.title}`"
        :title="v.channel"
        @click="openCard(v)"
        @keydown.enter.prevent="openCard(v)"
        @keydown.space.prevent="openCard(v)"
        @keydown="onCardKeyMenu($event, { kind: 'poster', card: v })"
        @contextmenu.prevent="onCardContext($event, v)"
      >
        <div class="p-poster">
          <span
            class="p-fallback"
            aria-hidden="true"
            :style="{ background: `linear-gradient(150deg, ${v.grad[0]}, ${v.grad[1]})` }"
          ></span>
          <img v-if="v.poster" :src="v.poster" class="p-img" loading="lazy" alt="" @error="onPosterErr" />
          <span v-else class="p-ph">{{ CAT_ICONS[v.cat] ?? '🎞' }}</span>
          <span v-if="v.score" class="p-score" :title="`豆瓣评分 ${v.score.toFixed(1)}`">★ {{ v.score.toFixed(1) }}</span>
          <span v-if="v.tag" class="p-tag" :class="{ live: v.isLive }">{{ v.isLive ? '● LIVE' : v.tag }}</span>
          <span v-if="v.heat" class="p-st">{{ v.heat }}</span>
          <span class="p-hover" aria-hidden="true"><span class="p-play"><span class="play-tri"></span></span></span>
          <!-- 悬停/聚焦时露出收藏星标：不用跳详情就能收藏（演示卡片没有真实源站，不出这个按钮） -->
          <button
            v-if="v.raw || v.favId"
            class="p-fav"
            data-tv-skip="1"
            :class="{ on: isFavCard(v), busy: favBusyKey === v.key }"
            :disabled="!!favBusyKey"
            :title="isFavCard(v) ? '取消收藏' : '收藏'"
            :aria-label="isFavCard(v) ? `取消收藏 ${v.title}` : `收藏 ${v.title}`"
            @click.stop="toggleFav(v)"
            @keydown.stop
          >
            <svg
              viewBox="0 0 24 24"
              width="14"
              height="14"
              :fill="isFavCard(v) ? 'currentColor' : 'none'"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="m12 3.7 2.6 5.3 5.8.8-4.2 4.1 1 5.8-5.2-2.8-5.2 2.8 1-5.8-4.2-4.1 5.8-.8z" />
            </svg>
          </button>
          <div v-if="busyKey === v.key" class="p-loading">
            <span class="tl-spin" aria-hidden="true"></span>
            <span class="tl-main">{{ bootKey === v.key ? bootText : '正在起播…' }}</span>
            <span v-if="bootKey === v.key && bootHint" class="tl-hint">{{ bootHint }}</span>
            <span class="tl-time mono">{{ bootElapsed }}s</span>
            <button v-if="bootKey === v.key" class="tl-cancel" @click.stop="cancelBoot">取消</button>
          </div>
        </div>
        <div class="p-meta">
          <div class="p-title">{{ v.title }}</div>
          <div class="p-sub">
            <span v-if="v.raw?.searchMatch === 'similar'">相似片名 · </span>{{ v.channel }}
          </div>
        </div>
      </article>
    </div>

    <!-- 空态 -->
    <div v-else class="empty">
      <div class="empty-ico">📭</div>
      <div class="empty-title">{{ emptyTitle }}</div>
      <div class="empty-sub">{{ emptyText }}</div>
      <button v-if="view === 'favorites' && !realFavs.length" class="btn primary" @click="switchView('library')">
        去片库找一部
      </button>
      <button v-else-if="filtered || query" class="btn primary" @click="clearAll">清空筛选条件</button>
      <button v-else class="btn primary" @click="load">重新加载</button>
    </div>

    <!-- P43 翻页：一页只装得下 60 部，想看更多得能往后要 -->
    <div v-if="!loading && list.length && hasMore" class="more-row">
      <button class="btn ghost" :disabled="moreLoading" @click="loadMore">
        <span v-if="moreLoading" class="mr-spin" aria-hidden="true"></span>
        {{ moreLoading ? '加载中…' : '加载更多' }}
      </button>
      <span class="more-hint">已显示 {{ list.length }} 部 · 源站还有更多</span>
    </div>

    <!-- 统一右键菜单：继续观看 / 片库 / 收藏 共用 -->
    <CardContextMenu
      v-if="ctxMenu"
      :title="ctxMenu.title"
      :subtitle="ctxMenu.subtitle"
      :items="ctxMenu.items"
      :x="ctxMenu.x"
      :y="ctxMenu.y"
      @select="selectCtxAction"
      @close="closeCtxMenu"
    />

    <div v-if="toast" class="toast">{{ toast }}</div>

    <!-- 回到顶部：右下角悬浮，仅在滚过一段后出现 -->
    <Transition name="back-top">
      <button
        v-if="showBackTop"
        class="back-top"
        type="button"
        title="回到顶部"
        aria-label="回到顶部"
        @click="backToTop"
      >
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M12 19V5" />
          <path d="m5 12 7-7 7 7" />
        </svg>
      </button>
    </Transition>
  </section>
</template>

<style scoped>
/*
 * 影视库首页（P41 视觉重构）
 *
 * 层级：页头 → 搜索 → 快捷分类 → 高级筛选（收起） → 推荐位 → 继续观看 → 结果栏 → 海报流。
 * 三条硬约束，改样式时别破：
 * 1) 只吃 App.vue 的全局 token（颜色/圆角/间距/字号/动效），组件里不许出现写死的底色，
 *    否则亮色皮肤下必然冒出深色残留（P34 教训）。
 * 2) 海报是 2:3 竖版：源站给的 cover 就是竖版，硬塞 16:9 会把人物裁成一条缝。
 * 3) 首屏优先给内容：筛选面板默认收起、推荐位在搜索/筛选态下让位。
 */
.home-view {
  --poster-min: 152px;
  min-width: 0;
}

/* ---- 回到顶部：右下角悬浮（fixed 对齐窗口，扣掉 .content 的右内边距与滚动条） ---- */
.back-top {
  position: fixed;
  right: calc(var(--content-padding-inline, var(--sp-6)) + 10px);
  bottom: var(--sp-6);
  z-index: var(--z-sticky);
  width: 42px;
  height: 42px;
  padding: 0;
  display: grid;
  place-items: center;
  border: 1px solid var(--line);
  border-radius: var(--r-pill);
  background: var(--panel);
  color: var(--text-dim);
  box-shadow: var(--shadow-2);
  cursor: pointer;
  transition: color var(--t-fast) var(--ease), border-color var(--t-fast) var(--ease),
    background var(--t-fast) var(--ease), transform var(--t-fast) var(--ease);
}
.back-top:hover {
  border-color: var(--line-hover);
  background: var(--btn-hover);
  color: var(--accent);
  transform: translateY(-2px);
}
.back-top:active {
  transform: translateY(0);
}
/* 出现/消失只做轻微上浮 + 淡入：悬浮按钮不该抢视线 */
.back-top-enter-active,
.back-top-leave-active {
  transition: opacity var(--t-base) var(--ease), transform var(--t-base) var(--ease);
}
.back-top-enter-from,
.back-top-leave-to {
  opacity: 0;
  transform: translateY(8px);
}

.icon-btn {
  width: 30px;
  height: 30px;
  padding: 0;
  display: grid;
  place-items: center;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel);
  color: var(--text-dim);
  box-shadow: none;
}
.icon-btn:hover:not(:disabled) {
  border-color: var(--line-hover);
  background: var(--btn-hover);
  color: var(--text);
  transform: none;
}

/* ---- 搜索（pill 形态，页面第一动作） ---- */
.search-bar {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  flex: 1 1 300px;
  min-width: 220px;
  max-width: 520px;
  padding: 4px;
  border: 1px solid var(--line);
  border-radius: var(--r-pill);
  background: var(--panel);
  transition: border-color var(--t-base) var(--ease), box-shadow var(--t-base) var(--ease);
}
.search-bar:focus-within {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--accent-soft);
}
.search-input.arco-input-wrapper {
  flex: 1;
  min-width: 0;
  height: 32px;
  border: none;
  background: transparent;
  box-shadow: none;
}
.search-input :deep(.arco-input) { padding: 0; border: 0; background: transparent; box-shadow: none; color: var(--text); }
.search-input :deep(.arco-input::placeholder), .search-input :deep(.arco-input-prefix) { color: var(--text-faint); }
.search-go {
  flex: none;
  min-height: 32px;
  padding: 0 20px;
  border-radius: var(--r-pill);
  background: var(--panel-3);
  color: var(--text);
}

/* ---- 工具条：搜索 + 类型 + 筛选 ---- */
.toolbar {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  margin-inline: calc(-1 * var(--content-padding-inline));
  padding: 0 var(--content-padding-inline) var(--sp-3);
  flex-wrap: wrap;
}
.qb-types {
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 3px;
  min-width: 0;
  flex: 0 1 auto;
  /* 搜索按钮与「全部」都是强调色实心，中间必须留出比 gap 更大的呼吸位，否则会被读成一个蓝块 */
  margin-left: 6px;
  border: 1px solid var(--line);
  border-radius: var(--r-pill);
  background: var(--panel-2);
  overflow-x: auto;
  scrollbar-width: none;
}
.qb-types::-webkit-scrollbar {
  height: 0;
}
.type-chip {
  flex: none;
  height: 28px;
  padding: 0 15px;
  border: none;
  border-radius: var(--r-pill);
  background: transparent;
  color: var(--text-dim);
  font-size: var(--fs-sm);
  font-weight: 500;
  box-shadow: none;
  transition: background var(--t-fast) var(--ease), color var(--t-fast) var(--ease);
}
.type-chip:hover:not(:disabled) {
  background: var(--panel-hover);
  border: none;
  color: var(--text);
  transform: none;
}
.type-chip.active {
  background: var(--accent);
  color: #fff;
  font-weight: 650;
  box-shadow: 0 6px 16px -10px var(--accent);
}
.type-chip.active:hover:not(:disabled) {
  background: var(--accent-hi);
  color: #fff;
}
.view-seg {
  margin-left: auto;
  flex: none;
}
.view-seg button {
  min-height: 28px;
  padding: 0 12px;
  font-size: var(--fs-xs);
}
.filter-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 12px;
  border: 1px solid var(--line);
  border-radius: var(--r-pill);
  background: var(--panel);
  color: var(--text-dim);
  font-size: var(--fs-xs);
  box-shadow: none;
  flex: none;
}
.filter-btn:hover:not(:disabled) {
  border-color: var(--line-hover);
  background: var(--btn-hover);
  color: var(--text);
  transform: none;
}
.filter-btn.on {
  border-color: var(--accent-line);
  background: var(--accent-soft);
  color: var(--accent-ink);
}
.fb-count {
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  display: grid;
  place-items: center;
  border-radius: var(--r-pill);
  background: var(--accent);
  color: #fff;
  font-size: 10px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}

/* ---- 高级筛选面板 ---- */
.filter-panel {
  margin-bottom: var(--sp-3);
  padding: var(--sp-3) var(--sp-4);
  border: 1px solid var(--line);
  border-radius: var(--r-lg);
  background: var(--panel);
}
.fp-row {
  display: grid;
  grid-template-columns: 40px 1fr;
  align-items: center;
  gap: var(--sp-2);
  min-height: 30px;
}
.fp-label {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
}
.fp-chips {
  display: flex;
  align-items: center;
  gap: 6px;
  overflow-x: auto;
  padding: 2px 0;
  scrollbar-width: none;
}
.fp-chips::-webkit-scrollbar {
  height: 0;
}
.fp-chips .chip {
  flex: none;
  min-height: 26px;
  height: 26px;
  padding: 0 11px;
  font-size: var(--fs-2xs);
  line-height: 1.5;
}
.fp-foot {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-top: var(--sp-2);
  padding-top: var(--sp-2);
  border-top: 1px dashed var(--line);
}
.fp-note {
  margin: 0;
  font-size: var(--fs-2xs);
  line-height: 1.5;
  color: var(--text-faint);
  flex: 1;
  min-width: 0;
}
.fp-note b {
  color: var(--text-dim);
  font-weight: 600;
}
.fp-clear {
  flex: none;
  min-height: 0;
  padding: 3px 8px;
  border: none;
  background: transparent;
  color: var(--text-faint);
  font-size: var(--fs-2xs);
  text-decoration: underline;
  box-shadow: none;
}
.fp-clear:hover:not(:disabled) {
  border: none;
  color: var(--text);
  transform: none;
}

/* ---- 已选条件 ---- */
.active-filters {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  margin-bottom: var(--sp-3);
}
.af-label {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
}
.af-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-height: 0;
  padding: 3px 8px 3px 10px;
  border: 1px solid var(--accent-line);
  border-radius: var(--r-pill);
  background: var(--accent-soft);
  color: var(--accent-ink);
  font-size: var(--fs-2xs);
  box-shadow: none;
}
.af-chip:hover:not(:disabled) {
  border-color: var(--accent);
  background: var(--accent-soft);
  transform: none;
}
.af-x {
  font-size: 11px;
  line-height: 1;
  opacity: 0.75;
}
.af-clear {
  min-height: 0;
  padding: 3px 6px;
  border: none;
  background: transparent;
  color: var(--text-faint);
  font-size: var(--fs-2xs);
  text-decoration: underline;
  box-shadow: none;
}
.af-clear:hover:not(:disabled) {
  border: none;
  color: var(--text);
  transform: none;
}

/* ---- 推荐位 ---- */
.hero {
  position: relative;
  /* 高度与海报尺寸共用一套变量：海报高度跟着 hero 高度走 */
  --hero-h: clamp(195px, 29vh, 310px);
  --poster-h: calc(var(--hero-h) * 0.8);
  height: var(--hero-h);
  margin-bottom: var(--sp-4);
  border: 1px solid var(--line);
  border-radius: var(--r-xl);
  background: var(--panel-2);
  overflow: hidden;
}
.slides {
  display: flex;
  height: 100%;
  transition: transform 0.55s var(--ease);
  /* 提前交给合成层：滑动是纯 translate，别让 blur 背景在动画里反复重建 */
  will-change: transform;
}
/* 从克隆位归位到真实位：这一帧必须瞬时完成，不能有过渡 */
.slides.no-anim {
  transition: none;
}
.slide {
  position: relative;
  min-width: 100%;
  overflow: hidden;
  height: 100%;
  display: flex;
  align-items: center;
  gap: clamp(14px, 2vw, 40px);
  padding: 0 clamp(20px, 4%, 44px);
}
.slide-bg {
  position: absolute;
  inset: 0;
  background-color: var(--panel-2);
}
.slide-img {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  object-fit: cover;
  filter: blur(26px) saturate(1.15) brightness(0.52);
  transform: scale(1.22);
}
.slide-shade {
  position: absolute;
  inset: 0;
  background: linear-gradient(
    90deg,
    rgb(6 9 14 / 0.92) 0%,
    rgb(6 9 14 / 0.78) 34%,
    rgb(6 9 14 / 0.52) 60%,
    rgb(6 9 14 / 0.08) 88%
  );
}
.slide-info {
  position: relative;
  z-index: 2;
  flex: 1 1 auto;
  max-width: min(46%, 560px);
  min-width: 0;
}
.slide-tag {
  display: inline-flex;
  align-items: center;
  padding: 2px 9px;
  margin-bottom: var(--sp-2);
  border: 1px solid rgb(255 255 255 / 0.22);
  border-radius: var(--r-pill);
  background: rgb(255 255 255 / 0.12);
  color: #fff;
  font-size: 10px;
  font-weight: 600;
  letter-spacing: 0.3px;
  backdrop-filter: blur(6px);
}
.slide-info h2 {
  margin: 0 0 6px;
  color: #fff;
  font-size: clamp(26px, 3.1vw, 44px);
  font-weight: 700;
  line-height: 1.2;
  letter-spacing: -0.3px;
  text-shadow: 0 2px 14px rgb(0 0 0 / 0.5);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.slide-meta {
  margin: 0;
  color: rgb(255 255 255 / 0.76);
  font-size: var(--fs-xs);
  line-height: 1.5;
  text-shadow: 0 1px 6px rgb(0 0 0 / 0.5);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.slide-ops {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-top: var(--sp-4);
}
.slide-play {
  min-height: 36px;
  padding: 0 20px;
  border-radius: var(--r-pill);
  display: inline-flex;
  align-items: center;
  gap: 7px;
  box-shadow: 0 10px 24px -12px var(--accent);
}
/* 右海报：竖版，让「这是什么片」一眼可辨（正常排列，不靠绝对定位） */
.slide-poster {
  position: relative;
  flex: none;
  margin-left: auto;
  height: var(--poster-h);
  aspect-ratio: 2 / 3;
  object-fit: cover;
  border-radius: var(--r-lg);
  box-shadow: 0 24px 48px -20px rgb(0 0 0 / 0.85), 0 0 0 1px rgb(255 255 255 / 0.1);
  z-index: 2;
}
/*
 * 影片信息：跟这一张一起滑动（在 .slide 内），不再是盖在轮播上的固定层。
 * 不加边框/底色 —— 直接排在压暗过的背景上，靠字号与行距建立层级，
 * 读起来像海报上的文案，而不是界面上又贴了一张卡片。
 */
.slide-intro {
  position: relative;
  z-index: 2;
  flex: 0 1 440px;
  min-width: 0;
  margin-left: auto;
  color: #fff;
  text-shadow: 0 1px 10px rgb(0 0 0 / 0.55);
}
/* 演示数据兜底：平台说明 */
.si-demo {
  max-width: 440px;
}
.hi-kicker {
  margin: 0 0 4px;
  font-size: 9px;
  font-weight: 700;
  letter-spacing: 1.4px;
  color: rgb(255 255 255 / 0.55);
}
.hi-title {
  margin: 0 0 9px;
  font-size: var(--fs-md);
  font-weight: 650;
  line-height: 1.35;
}
.hi-list {
  display: grid;
  gap: 5px;
  margin: 0;
  padding: 0;
  list-style: none;
}
.hi-list li {
  display: flex;
  align-items: baseline;
  gap: 7px;
  min-width: 0;
}
.hi-list b {
  flex: none;
  font-size: var(--fs-2xs);
  font-weight: 650;
}
.hi-list b::before {
  content: '';
  display: inline-block;
  width: 5px;
  height: 5px;
  margin-right: 5px;
  border-radius: 50%;
  background: var(--accent);
  vertical-align: 1px;
}
.hi-list span {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--fs-2xs);
  color: rgb(255 255 255 / 0.66);
}
.hi-foot {
  margin: 9px 0 0;
  padding-top: 7px;
  border-top: 1px solid rgb(255 255 255 / 0.12);
  font-size: 10px;
  color: rgb(255 255 255 / 0.6);
}
.hi-foot b {
  color: #fff;
  font-weight: 650;
}
/* ---- 信息列：评分 / 数据 / 简介 / 主创（无卡片，靠排版分层） ---- */
.si-top {
  display: flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 0 14px;
  margin-bottom: 13px;
}
.si-score {
  display: inline-flex;
  align-items: baseline;
  gap: 5px;
  color: #ffc93c;
}
.si-score b {
  font-size: 22px;
  font-weight: 750;
  line-height: 1;
  letter-spacing: -0.8px;
}
.si-score i {
  font-style: normal;
  font-size: 10px;
  font-weight: 650;
  letter-spacing: 0.6px;
  color: rgb(255 201 60 / 0.78);
}
.si-stat {
  font-size: 11px;
  color: rgb(255 255 255 / 0.6);
  white-space: nowrap;
}
/* 数据项之间用间隔点，而不是一排胶囊：更像一行说明文字 */
.si-stat + .si-stat::before {
  content: '·';
  margin-right: 14px;
  color: rgb(255 255 255 / 0.3);
}
.si-label {
  margin: 0 0 6px;
  font-size: 9px;
  font-weight: 700;
  letter-spacing: 1.6px;
  color: rgb(255 255 255 / 0.4);
}
.si-text {
  margin: 0 0 11px;
  font-size: var(--fs-xs);
  line-height: 1.8;
  color: rgb(255 255 255 / 0.82);
  /* 简介最多 3 行：轮播位不承担长文阅读，但要把梗概说清 */
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.si-text.dim {
  color: rgb(255 255 255 / 0.45);
}
.si-cast {
  display: flex;
  align-items: baseline;
  gap: 8px;
  margin: 0;
  font-size: var(--fs-2xs);
  color: rgb(255 255 255 / 0.6);
}
.si-cast + .si-cast {
  margin-top: 4px;
}
.si-cast b {
  flex: none;
  color: rgb(255 255 255 / 0.36);
  font-weight: 600;
  letter-spacing: 0.5px;
}
.si-cast span {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.play-tri {
  width: 0;
  height: 0;
  border-left: 9px solid currentColor;
  border-top: 6px solid transparent;
  border-bottom: 6px solid transparent;
  margin-left: 2px;
}
.slide-live {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: 2px;
  background: var(--accent);
  transform-origin: left;
  animation: slide-progress 5s linear forwards;
  z-index: 4;
}
@keyframes slide-progress {
  from {
    transform: scaleX(0);
  }
  to {
    transform: scaleX(1);
  }
}
.car-btn {
  position: absolute;
  top: 50%;
  transform: translateY(-50%);
  width: 32px;
  height: 32px;
  padding: 0;
  display: grid;
  place-items: center;
  border-radius: 50%;
  border: 1px solid rgb(255 255 255 / 0.16);
  background: rgb(8 11 17 / 0.42);
  color: #fff;
  font-size: 17px;
  line-height: 1;
  z-index: 5;
  backdrop-filter: blur(8px);
  opacity: 0;
  transition: opacity var(--t-base) var(--ease), background var(--t-fast) var(--ease);
}
.hero:hover .car-btn,
.car-btn:focus-visible {
  opacity: 1;
}
.car-btn:hover:not(:disabled) {
  background: var(--accent);
  border-color: var(--accent);
  transform: translateY(-50%);
}
.car-btn.prev {
  left: 10px;
}
.car-btn.next {
  right: 10px;
}
.dots {
  position: absolute;
  bottom: 12px;
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  align-items: center;
  gap: 6px;
  z-index: 5;
}
.dot {
  width: 6px;
  height: 6px;
  min-height: 0;
  padding: 0;
  border-radius: var(--r-pill);
  border: none;
  background: rgb(255 255 255 / 0.4);
  box-shadow: none;
  transition: width var(--t-slow) var(--ease), background var(--t-fast) var(--ease);
}
.dot:hover:not(:disabled) {
  background: rgb(255 255 255 / 0.8);
  border: none;
  transform: none;
}
.dot.on {
  width: 18px;
  background: #fff;
}

/* ---- 继续观看（横向行） ---- */
.row-block {
  margin-bottom: var(--sp-6);
}
.row-head {
  display: flex;
  align-items: baseline;
  gap: var(--sp-2);
  margin-bottom: var(--sp-3);
}
.row-head h3 {
  margin: 0;
  font-size: var(--fs-lg);
  font-weight: 650;
  color: var(--text);
}
.row-sub {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
}
.row-track {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: 132px;
  gap: var(--sp-3);
  overflow-x: auto;
  scroll-snap-type: x proximity;
  /* 卡片被右边缘切一半就是「还能横滑」的提示，别让系统滚动条压在文字上 */
  scrollbar-width: none;
  padding-bottom: 2px;
}
.row-track::-webkit-scrollbar {
  height: 0;
}
.c-card {
  scroll-snap-align: start;
  min-width: 0;
  cursor: pointer;
}
.c-poster {
  position: relative;
  aspect-ratio: 2 / 3;
  border-radius: var(--r-md);
  overflow: hidden;
  background: linear-gradient(150deg, var(--fallback-a), var(--fallback-b));
  border: 1px solid var(--line);
}
/* 继续观看的收藏星标：与海报卡一致，默认隐形、悬停/已收藏时浮现 */
.c-fav {
  position: absolute;
  right: 5px;
  top: 5px;
  z-index: 4;
  width: 24px;
  height: 24px;
  /* 全局 button 带 min-height:34px / padding / line-height，不覆盖会把圆形徽标拉成长条 */
  min-height: 0;
  display: grid;
  place-items: center;
  padding: 0;
  line-height: 0;
  border: 1px solid rgb(255 255 255 / 0.18);
  border-radius: 50%;
  background: rgb(6 9 14 / 0.6);
  color: #fff;
  cursor: pointer;
  opacity: 0;
  transform: translateY(-2px);
  transition: opacity var(--t-fast) var(--ease), transform var(--t-fast) var(--ease),
    color var(--t-fast) var(--ease), border-color var(--t-fast) var(--ease);
}
.c-fav svg,
.p-fav svg {
  display: block;
  flex: none;
}
.c-card:hover .c-fav,
.c-card:focus-within .c-fav,
.c-fav.on {
  opacity: 1;
  transform: none;
}
.c-fav:hover {
  border-color: rgb(255 255 255 / 0.42);
}
.c-fav.on {
  color: var(--gold);
  border-color: rgb(255 201 60 / 0.45);
  background: rgb(34 26 6 / 0.72);
}
.c-fav.busy {
  opacity: 0.5;
}
.c-img {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  object-fit: cover;
  transition: transform var(--t-slow) var(--ease);
}
.c-card:hover .c-img {
  transform: scale(1.04);
}
.c-ph {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  font-size: 26px;
  color: rgb(255 255 255 / 0.5);
}
.c-resume {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  color: #fff;
  background: rgb(6 9 14 / 0.42);
  opacity: 0;
  transition: opacity var(--t-base) var(--ease);
}
.c-resume .play-tri {
  border-left-width: 10px;
  border-top-width: 7px;
  border-bottom-width: 7px;
}
.c-card:hover .c-resume,
.c-card:focus-visible .c-resume {
  opacity: 1;
}
.c-bar {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: 3px;
  background: rgb(255 255 255 / 0.22);
}
.c-bar i {
  display: block;
  height: 100%;
  background: var(--accent);
  border-radius: 0 2px 2px 0;
}
.c-meta {
  padding-top: 7px;
  min-width: 0;
}
.c-title {
  font-size: var(--fs-xs);
  font-weight: 600;
  color: var(--text);
  line-height: 1.4;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.c-sub {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 2px;
  font-size: 10px;
  color: var(--text-faint);
  min-width: 0;
}
.c-ep {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.c-left {
  flex: none;
  color: var(--accent);
}

/* ---- 结果栏 ---- */
.sec-head {
  display: flex;
  align-items: center;
  gap: 10px;
  margin: 0 0 var(--sp-3);
  flex-wrap: wrap;
}
.sec-head h3 {
  margin: 0;
  font-size: var(--fs-lg);
  font-weight: 650;
  color: var(--text);
}
.sec-count {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
  font-variant-numeric: tabular-nums;
}
/* 搜索态的「退出搜索」：轻量胶囊，不抢结果栏的视觉重心 */
.sec-back {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 24px;
  padding: 0 10px;
  border: 1px solid var(--line);
  border-radius: var(--r-pill);
  background: transparent;
  color: var(--text-dim);
  font-size: var(--fs-2xs);
  cursor: pointer;
  transition: color var(--t-fast) var(--ease), border-color var(--t-fast) var(--ease);
}
.sec-back:hover {
  color: var(--text);
  border-color: var(--line-hover);
}
.sec-back .sb-ico {
  font-size: 11px;
  line-height: 1;
}
/* 演示数据提示：页头撤掉后唯一还需要「告警」的信息 */
.sec-badge {
  padding: 1px 8px;
  border: 1px solid var(--warn-line);
  border-radius: var(--r-pill);
  background: var(--warn-bg);
  color: var(--warn);
  font-size: var(--fs-2xs);
  white-space: nowrap;
}
.sort-seg {
  margin-left: auto;
}
.sort-seg button {
  padding: 0 10px;
  min-height: 26px;
  font-size: var(--fs-2xs);
}

/* ---- 覆盖率提示 / 起播失败 ---- */
.filter-hint {
  margin: 0 0 var(--sp-3);
  padding: 7px 10px;
  border: 1px solid var(--warn-line);
  border-radius: var(--r-md);
  background: var(--warn-bg);
  color: var(--warn);
  font-size: var(--fs-2xs);
  line-height: 1.55;
}
.boot-alert {
  display: flex;
  align-items: flex-start;
  gap: var(--sp-3);
  margin: 0 0 var(--sp-3);
  padding: 10px 12px;
  border: 1px solid var(--danger-line);
  border-radius: var(--r-md);
  background: var(--danger-bg);
}
.boot-alert .ba-text {
  display: flex;
  flex-direction: column;
  gap: 3px;
  flex: 1 1 auto;
  min-width: 0;
  font-size: var(--fs-xs);
  line-height: 1.55;
  color: var(--text);
  word-break: break-word;
}
.boot-alert .ba-ops {
  display: flex;
  gap: 6px;
  flex: none;
}

/* ---- 海报网格 ---- */
.poster-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(var(--poster-min), 100%), 1fr));
  gap: var(--sp-4) var(--sp-3);
}

/* P43 翻页：按钮居中 + 一行灰字说明「为什么还有」。不用无限滚动 ——
   全应用唯一的滚动容器是 .content，挂观察器容易和视图切换抢生命周期。 */
.more-row {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--sp-2);
  padding: var(--sp-5) 0 var(--sp-3);
}
.more-row .btn {
  min-width: 160px;
  gap: 8px;
}
.more-hint {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
}
.mr-spin {
  display: inline-block;
  width: 12px;
  height: 12px;
  border-radius: 50%;
  border: 2px solid currentColor;
  border-top-color: transparent;
  opacity: 0.65;
  animation: tl-rot 0.9s linear infinite;
}
.p-card {
  min-width: 0;
  padding: 0;
  border: none;
  background: transparent;
  box-shadow: none;
  cursor: pointer;
  text-align: left;
}
.p-card:hover,
.p-card:focus-visible {
  border: none;
  background: transparent;
  box-shadow: none;
  transform: none;
}
.p-poster {
  position: relative;
  aspect-ratio: 2 / 3;
  border-radius: var(--r-lg);
  overflow: hidden;
  background: var(--fallback-a);
  box-shadow: 0 1px 2px rgb(0 0 0 / 0.35);
  transition: box-shadow var(--t-base) var(--ease), transform var(--t-base) var(--ease);
}
.p-card:hover .p-poster {
  transform: translateY(-2px);
  box-shadow: 0 16px 30px -16px rgb(0 0 0 / 0.85);
}
.p-fallback {
  position: absolute;
  inset: 0;
}
.p-img {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  object-fit: cover;
  transition: transform var(--t-slow) var(--ease);
}
.p-card:hover .p-img {
  transform: scale(1.05);
}
.p-ph {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  font-size: 30px;
}
/* 海报上的角标：恒用深色底 + 白字（压在海报上，与页面皮肤无关） */
.p-score {
  position: absolute;
  left: 6px;
  top: 6px;
  padding: 1px 6px;
  border-radius: var(--r-sm);
  background: rgb(6 9 14 / 0.72);
  color: var(--gold);
  font-size: 11px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  backdrop-filter: blur(4px);
}
.p-tag {
  position: absolute;
  right: 6px;
  top: 6px;
  max-width: calc(100% - 60px);
  padding: 1px 6px;
  border-radius: var(--r-sm);
  background: rgb(6 9 14 / 0.72);
  color: #fff;
  font-size: 10px;
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  backdrop-filter: blur(4px);
}
.p-tag.live {
  background: rgb(204 32 44 / 0.9);
  letter-spacing: 0.4px;
}
.p-st {
  position: absolute;
  left: 6px;
  bottom: 6px;
  padding: 1px 6px;
  border-radius: var(--r-sm);
  background: rgb(6 9 14 / 0.6);
  color: rgb(255 255 255 / 0.86);
  font-size: 10px;
  backdrop-filter: blur(4px);
}
.p-hover {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  background: linear-gradient(180deg, rgb(6 9 14 / 0.02) 30%, rgb(6 9 14 / 0.66));
  opacity: 0;
  transition: opacity var(--t-base) var(--ease);
}
.p-card:hover .p-hover,
.p-card:focus-visible .p-hover {
  opacity: 1;
}
/* 收藏星标：默认隐形，悬停/键盘聚焦/已收藏时浮现；放右下角避开片名角标 */
.p-fav {
  position: absolute;
  right: 6px;
  bottom: 6px;
  z-index: 5;
  width: 26px;
  height: 26px;
  /* 同上：清掉全局 button 的 min-height，保持正圆 */
  min-height: 0;
  display: grid;
  place-items: center;
  padding: 0;
  line-height: 0;
  border: 1px solid rgb(255 255 255 / 0.18);
  border-radius: 50%;
  background: rgb(6 9 14 / 0.6);
  color: #fff;
  cursor: pointer;
  opacity: 0;
  transform: translateY(2px);
  transition: opacity var(--t-fast) var(--ease), transform var(--t-fast) var(--ease),
    color var(--t-fast) var(--ease), border-color var(--t-fast) var(--ease),
    background var(--t-fast) var(--ease);
}
.p-card:hover .p-fav,
.p-card:focus-within .p-fav,
.p-fav.on {
  opacity: 1;
  transform: none;
}
.p-fav:hover {
  border-color: rgb(255 255 255 / 0.42);
  background: rgb(6 9 14 / 0.82);
}
.p-fav.on {
  color: var(--gold);
  border-color: rgb(255 201 60 / 0.45);
  background: rgb(34 26 6 / 0.72);
}
.p-fav.busy {
  opacity: 0.5;
}
.p-fav:disabled {
  cursor: default;
}
.p-play {
  width: 44px;
  height: 44px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  background: rgb(255 255 255 / 0.94);
  color: #0b0e14;
  box-shadow: 0 10px 24px -10px rgb(0 0 0 / 0.9);
}
.p-card.playing {
  pointer-events: none;
}
.p-loading {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 5px;
  padding: 10px;
  background: rgb(6 9 14 / 0.76);
  color: #fff;
  text-align: center;
  backdrop-filter: blur(2px);
}
.tl-spin {
  width: 18px;
  height: 18px;
  border-radius: 50%;
  border: 2px solid rgb(255 255 255 / 0.24);
  border-top-color: #fff;
  animation: tl-rot 0.9s linear infinite;
}
@keyframes tl-rot {
  to {
    transform: rotate(360deg);
  }
}
.tl-main {
  font-size: var(--fs-2xs);
  font-weight: 600;
  line-height: 1.35;
}
.tl-hint {
  font-size: 10px;
  line-height: 1.35;
  color: rgb(255 255 255 / 0.7);
}
.tl-time {
  font-size: 10px;
  color: rgb(255 255 255 / 0.55);
}
.tl-cancel {
  pointer-events: auto;
  min-height: 0;
  margin-top: 2px;
  padding: 3px 12px;
  border-radius: var(--r-pill);
  border: 1px solid rgb(255 255 255 / 0.3);
  background: rgb(255 255 255 / 0.14);
  color: #fff;
  font-size: 10px;
}
.tl-cancel:hover:not(:disabled) {
  background: rgb(255 255 255 / 0.24);
  border-color: rgb(255 255 255 / 0.42);
}
.p-meta {
  padding-top: 8px;
  min-width: 0;
}
.p-title {
  font-size: var(--fs-xs);
  font-weight: 600;
  line-height: 1.42;
  color: var(--text);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  min-height: 2.84em;
}
.p-sub {
  margin-top: 2px;
  font-size: 10px;
  color: var(--text-faint);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* ---- 骨架屏 ---- */
.p-card.sk {
  cursor: default;
}
.sk-poster {
  aspect-ratio: 2 / 3;
  border-radius: var(--r-lg);
  background: var(--skeleton);
  animation: sk-pulse 1.4s var(--ease) infinite;
}
.sk-line {
  height: 10px;
  margin-top: 9px;
  border-radius: var(--r-sm);
  background: var(--skeleton);
  animation: sk-pulse 1.4s var(--ease) infinite;
}
.sk-line.w80 {
  width: 80%;
}
.sk-line.w50 {
  width: 50%;
  margin-top: 6px;
}
@keyframes sk-pulse {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.55;
  }
}

/* ---- 响应式 ---- */
/* 窄窗口：海报缩到 128px，一行仍能放 4-5 张，避免只剩两张巨型卡 */
@media (max-width: 1180px) {
  .home-view {
    --poster-min: 140px;
  }
  /* 宽度不够时搜索独占一行，类型条与筛选排下一行，别把输入框挤成一条缝 */
  .search-bar {
    flex-basis: 100%;
    max-width: none;
    order: -1;
  }
  .slide-info h2 {
    font-size: var(--fs-xl);
  }
  /* 横向空间不够时不硬塞信息卡：它会压住标题或海报，先牺牲它 */
  .slide-intro {
    display: none;
  }
  .slide-info {
    max-width: 64%;
  }
}
@media (max-width: 900px) {
  .home-view {
    --poster-min: 124px;
  }
  /* 类型条按内容宽度收（不收满）：撑满会把胶囊右半边留成空白，比「筛选」单独一行更难看 */
  .hero {
    --hero-h: clamp(180px, 26vh, 240px);
    --poster-h: calc(var(--hero-h) * 0.7);
    height: var(--hero-h);
  }
  .slide-info {
    max-width: 62%;
  }
  .slide-poster {
    height: var(--poster-h);
  }
  .row-track {
    grid-auto-columns: 112px;
  }
  .fp-row {
    grid-template-columns: 1fr;
    gap: 2px;
    align-items: start;
    padding: 3px 0;
  }
}
@media (max-width: 720px) {
  .home-view {
    --poster-min: 96px;
  }
  .row-track {
    grid-auto-columns: 104px;
  }
  /* 结果栏挤成一行：排序收到最窄，省下的 34px 给海报 */
  .sec-head {
    gap: 8px;
  }
  .sort-seg button {
    padding: 0 8px;
  }
  .hh-title {
    font-size: var(--fs-lg);
  }
  .slide-poster {
    display: none;
  }
  .slide-info {
    max-width: 100%;
  }
  .slide-info h2 {
    font-size: var(--fs-lg);
  }
  .slide-idx {
    display: none;
  }
  .poster-grid {
    gap: var(--sp-3) var(--sp-2);
  }
  .p-title {
    font-size: var(--fs-2xs);
  }
}

</style>
