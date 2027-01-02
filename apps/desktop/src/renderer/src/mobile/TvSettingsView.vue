<script setup lang="ts">
/**
 * P76 电视 / 投影仪专用设置页：
 * - 左侧分类、右侧大行设置，整行可聚焦；方向键在分类与设置项之间空间移动
 * - 选择项统一走大号选择弹层，文本项走表单弹层（OK 唤起系统输入法）
 * - 滑块用遥控器左右键直接调节（tv-nav 处理 range），不依赖触屏/鼠标
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type {
  CacheMode,
  CatalogSource,
  DanmakuSettings,
  ExtractConfig,
  LanDiscoveredHost,
  LanPeer,
  NetConfig,
  NetProxyMode,
  SrcCachePolicy,
  SrcCacheStats
} from '@polyframe/shared'
import type { UpdatePhase } from '../types'
import { usePlayerStore } from '../stores/player'
import { useCatalogStore } from '../stores/catalog'
import { useDanmakuStore } from '../stores/danmaku'
import { useThemeStore } from '../stores/theme'
import { formatVersion, useUpdateStore } from '../stores/update'
import { useLanStore } from '../stores/lan'
import { useSkipStore } from '../stores/skip'
import ReleaseNotes from '../components/ReleaseNotes.vue'
import VersionHistory from '../components/VersionHistory.vue'

const props = defineProps<{ initialSection?: string }>()
const store = usePlayerStore()
const catalog = useCatalogStore()
const dm = useDanmakuStore()
const theme = useThemeStore()
const upd = useUpdateStore()
const lan = useLanStore()
const skip = useSkipStore()
upd.init()

// ---- 分类 ----
const CATS = [
  { id: 'appearance', label: '外观', desc: '主题皮肤' },
  { id: 'playback', label: '播放与缓存', desc: '内核、默认模式与并发' },
  { id: 'storage', label: '存储与清理', desc: '缓存保留与片源缓存' },
  { id: 'update', label: '软件更新', desc: '检查更新与升级源' },
  { id: 'devices', label: '设备与互联', desc: '关联电脑与同步' },
  { id: 'sources', label: '内容源', desc: '采集站、TMDB 与字幕' },
  { id: 'danmaku', label: '弹幕', desc: '显示、凭据与缓存' },
  { id: 'about', label: '关于', desc: '版本与诊断日志' }
] as const
type CatId = (typeof CATS)[number]['id']

const SECTION_CAT: Record<string, CatId> = {
  'sec-appearance': 'appearance',
  'sec-runtime': 'playback',
  'sec-update': 'update',
  'sec-devices': 'devices',
  'sec-sources': 'sources',
  'sec-danmaku': 'danmaku',
  'sec-about': 'about'
}
function catFromSection(sec?: string): CatId {
  return sec && SECTION_CAT[sec] ? SECTION_CAT[sec] : 'appearance'
}

const rootEl = ref<HTMLElement | null>(null)
const panelEl = ref<HTMLElement | null>(null)
const activeCat = ref<CatId>(catFromSection(props.initialSection))
const currentCat = computed(() => CATS.find((c) => c.id === activeCat.value) ?? CATS[0])

function scrollHost(): HTMLElement | null {
  return rootEl.value?.closest<HTMLElement>('.m-content') ?? null
}

function selectCat(id: CatId, focusPanel = true): void {
  const changed = activeCat.value !== id
  activeCat.value = id
  if (changed) {
    const host = scrollHost()
    if (host) host.scrollTop = 0
  }
  if (!focusPanel) return
  void nextTick(() => {
    const target = panelEl.value?.querySelector<HTMLElement>(
      'button.tv-row:not([disabled]), button:not([disabled]), input:not([disabled]), select:not([disabled])'
    )
    if (!target) return
    target.focus({ preventScroll: true })
    target.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  })
}

/** 遥控焦点移到分类上即切换右侧面板，避免焦点停在分类而面板仍显示旧分类 */
function onCatFocus(id: CatId): void {
  if (activeCat.value !== id) selectCat(id, false)
}

watch(
  () => props.initialSection,
  (sec) => {
    if (sec) selectCat(catFromSection(sec), false)
  }
)

// ---- 通用提示 ----
const toast = ref('')
let toastTimer: ReturnType<typeof setTimeout> | null = null
function notify(msg: string): void {
  toast.value = msg
  if (toastTimer) clearTimeout(toastTimer)
  toastTimer = setTimeout(() => (toast.value = ''), 2800)
}

// ---- 选择弹层 / 表单弹层 / 内容弹层 ----
type ChoiceValue = string | number | boolean | null
interface ChoiceOption {
  value: ChoiceValue
  label: string
  desc?: string
  danger?: boolean
}
interface ChoiceCfg {
  title: string
  desc?: string
  value?: ChoiceValue
  options: ChoiceOption[]
  onPick: (v: ChoiceValue) => void | Promise<void>
}
const choice = ref<ChoiceCfg | null>(null)

function openChoice(cfg: ChoiceCfg): void {
  choice.value = cfg
}
function closeChoice(): void {
  choice.value = null
}
function pickChoice(v: ChoiceValue): void {
  const cfg = choice.value
  if (!cfg) return
  choice.value = null
  void Promise.resolve(cfg.onPick(v))
}

function confirmAction(
  title: string,
  desc: string,
  onYes: () => void | Promise<void>,
  yesLabel = '确认',
  danger = true
): void {
  openChoice({
    title,
    desc,
    value: 'no',
    options: [
      { value: 'yes', label: yesLabel, desc: '执行此操作', danger },
      { value: 'no', label: '取消', desc: '返回上一级' }
    ],
    onPick: (v) => {
      if (v === 'yes') return onYes()
    }
  })
}

interface FormField {
  key: string
  label: string
  value: string
  placeholder?: string
  type?: 'text' | 'password' | 'number' | 'textarea'
  inputmode?: 'text' | 'numeric' | 'decimal' | 'none' | 'search' | 'email' | 'tel' | 'url'
  maxlength?: number
}
interface FormCfg {
  title: string
  desc?: string
  fields: FormField[]
  submitLabel?: string
  autofocus?: string
  onSubmit: (values: Record<string, string>) => void | Promise<void>
}
const formDlg = ref<FormCfg | null>(null)

function openForm(cfg: FormCfg): void {
  formDlg.value = cfg
}
function closeForm(): void {
  formDlg.value = null
}
function submitForm(): void {
  const cfg = formDlg.value
  if (!cfg) return
  const values: Record<string, string> = {}
  for (const f of cfg.fields) values[f.key] = f.value
  formDlg.value = null
  void Promise.resolve(cfg.onSubmit(values))
}

const panelDlg = ref<{ title: string; kind: 'notes' | 'history'; notes?: string } | null>(null)

function onBackRequest(ev: Event): void {
  if (formDlg.value) {
    formDlg.value = null
    ev.preventDefault()
    return
  }
  if (choice.value) {
    choice.value = null
    ev.preventDefault()
    return
  }
  if (panelDlg.value) {
    panelDlg.value = null
    ev.preventDefault()
  }
}

// ---- 外观 ----
function openThemeChoice(): void {
  openChoice({
    title: '主题皮肤',
    desc: '立即生效并记住选择',
    value: theme.isDark ? 'dark' : 'light',
    options: [
      { value: 'dark', label: '暗色', desc: '低亮度环境更舒适，适合投影' },
      { value: 'light', label: '亮色', desc: '明亮环境对比更强' }
    ],
    onPick: (v) => theme.set(v === 'light' ? 'light' : 'dark')
  })
}

// ---- 运行时与存储 ----
const cacheModeOptions: { value: CacheMode; label: string; desc: string }[] = [
  { value: 'online', label: '在线（不落盘）', desc: '只在线播放，不占用存储' },
  { value: 'stream', label: '边下边播', desc: '播放头附近边下边播' },
  { value: 'precache', label: '预缓存（默认）', desc: '按策略提前缓存剧集' }
]

const policy = ref<{ retainDays: number; unfinishedDays: number; capacityGb: number } | null>(null)
const policyLoaded = ref(false)
async function loadPolicy(): Promise<void> {
  if (policyLoaded.value || !store.online) return
  try {
    policy.value = (await store.rpc('config.get_cache_policy')) as typeof policy.value
    policyLoaded.value = true
  } catch {
    /* 内核未就绪时静默 */
  }
}
async function savePolicy(): Promise<void> {
  if (!policy.value) return
  try {
    policy.value = (await store.rpc('config.set_cache_policy', {
      retainDays: policy.value.retainDays,
      unfinishedDays: policy.value.unfinishedDays,
      capacityGb: policy.value.capacityGb
    })) as typeof policy.value
    notify('缓存策略已保存（下一次清理循环生效）')
  } catch (e) {
    notify((e as Error).message)
  }
}
function retainDayLabel(v: number): string {
  if (v < 0) return '永久'
  if (v === 0) return '播完即删'
  return `${v} 天`
}
function openRetainChoice(): void {
  if (!policy.value) return
  openChoice({
    title: '播放完成后保留',
    desc: '覆盖 ≥90% 且到达片尾附近才算播完',
    value: policy.value.retainDays,
    options: [
      { value: -1, label: '永久', desc: '播完后不自动清理' },
      { value: 0, label: '到期即清理', desc: '播完立即进入清理队列' },
      { value: 1, label: '1 天' },
      { value: 7, label: '7 天' },
      { value: 30, label: '30 天' }
    ],
    onPick: (v) => {
      if (!policy.value) return
      policy.value.retainDays = Number(v)
      return savePolicy()
    }
  })
}
function openUnfinishedChoice(): void {
  if (!policy.value) return
  openChoice({
    title: '未播完保留',
    desc: '按最近播放时间计算，超时后清理',
    value: policy.value.unfinishedDays,
    options: [
      { value: 7, label: '7 天' },
      { value: 14, label: '14 天' },
      { value: 30, label: '30 天' }
    ],
    onPick: (v) => {
      if (!policy.value) return
      policy.value.unfinishedDays = Number(v)
      return savePolicy()
    }
  })
}
function openCapacityChoice(): void {
  if (!policy.value) return
  const presets = [1, 5, 10, 20, 50, 100, 200, 500]
  const cur = policy.value.capacityGb
  const list = presets.includes(cur) ? presets : [...presets, cur].sort((a, b) => a - b)
  openChoice({
    title: '容量上限',
    desc: '超出后按最久未用淘汰（在播任务受保护）',
    value: cur,
    options: list.map((v) => ({ value: v, label: `${v} GB` })),
    onPick: (v) => {
      if (!policy.value) return
      policy.value.capacityGb = Number(v)
      return savePolicy()
    }
  })
}

// 剧集预缓存
type PrefetchChoice = 'off' | 'three' | 'all' | 'custom'
const prefetchChoice = ref<PrefetchChoice>('three')
const prefetchCount = ref(3)
const prefetchLoaded = ref(false)
function applyPrefetch(cfg: { mode: string; count: number }, keepChoice = false): void {
  prefetchCount.value = cfg.count || 3
  if (keepChoice) return
  if (cfg.mode === 'off') prefetchChoice.value = 'off'
  else if (cfg.mode === 'all') prefetchChoice.value = 'all'
  else prefetchChoice.value = cfg.count === 3 ? 'three' : 'custom'
}
async function loadPrefetch(): Promise<void> {
  if (prefetchLoaded.value || !store.online) return
  try {
    applyPrefetch((await store.rpc('config.get_series_prefetch')) as { mode: string; count: number })
    prefetchLoaded.value = true
  } catch {
    /* 内核未就绪时静默 */
  }
}
async function onSavePrefetch(): Promise<void> {
  const mode = prefetchChoice.value === 'all' ? 'all' : prefetchChoice.value === 'off' ? 'off' : 'ahead'
  const count =
    prefetchChoice.value === 'three'
      ? 3
      : prefetchChoice.value === 'custom'
        ? Math.min(50, Math.max(1, Math.round(prefetchCount.value || 1)))
        : undefined
  try {
    const r = (await store.rpc('config.set_series_prefetch', {
      mode,
      ...(count ? { count } : {})
    })) as { mode: string; count: number }
    applyPrefetch(r, true)
    notify('剧集预缓存策略已保存（下一次起播/换集生效）')
  } catch (e) {
    notify((e as Error).message)
  }
}
const prefetchHint = computed(() => {
  if (prefetchChoice.value === 'off') return '已关闭：只在当前集播到 95% 后才顺延缓存下一集。'
  if (prefetchChoice.value === 'all') return '播放任意一集后，剩余全部剧集按顺序排队缓存。'
  if (prefetchChoice.value === 'three') return '播放任意一集后，自动缓存其后的 3 集；没看过的集不会提前缓存。'
  return `播放任意一集后，自动缓存其后的 ${prefetchCount.value || 1} 集。`
})
const prefetchLabel = computed(
  () =>
    ({ off: '关闭', three: '后续 3 集', all: '剩余全部', custom: '自定义集数' })[prefetchChoice.value]
)
function openPrefetchChoice(): void {
  openChoice({
    title: '剧集预缓存',
    desc: '播放任意一集后自动缓存后续剧集',
    value: prefetchChoice.value,
    options: [
      { value: 'off', label: '关闭', desc: '只在当前集播到 95% 后顺延缓存下一集' },
      { value: 'three', label: '后续 3 集', desc: '自动缓存其后的 3 集' },
      { value: 'all', label: '剩余全部', desc: '剩余全部剧集按顺序排队缓存' },
      { value: 'custom', label: '自定义集数', desc: '指定缓存后续集数' }
    ],
    onPick: (v) => {
      prefetchChoice.value = v as PrefetchChoice
      return onSavePrefetch()
    }
  })
}
function openPrefetchCountChoice(): void {
  const presets = [1, 2, 3, 5, 8, 10, 20, 30, 50]
  const cur = Math.min(50, Math.max(1, prefetchCount.value || 1))
  const list = presets.includes(cur) ? presets : [...presets, cur].sort((a, b) => a - b)
  openChoice({
    title: '预缓存集数',
    desc: '超过剩余集数时按实际剩余缓存',
    value: cur,
    options: list.map((v) => ({ value: v, label: `${v} 集` })),
    onPick: (v) => {
      prefetchCount.value = Number(v)
      prefetchChoice.value = 'custom'
      return onSavePrefetch()
    }
  })
}

// 下载并发
type DownloadCfg = { connections: number; prefetchSlots: number; processes: number }
const downloadCfg = ref<DownloadCfg | null>(null)
const downloadLoaded = ref(false)
async function loadDownload(): Promise<void> {
  if (downloadLoaded.value || !store.online) return
  try {
    downloadCfg.value = (await store.rpc('config.get_download')) as DownloadCfg
    downloadLoaded.value = true
  } catch {
    /* 内核未就绪时静默 */
  }
}
async function saveDownload(): Promise<void> {
  if (!downloadCfg.value) return
  try {
    downloadCfg.value = (await store.rpc('config.set_download', {
      connections: Math.min(16, Math.max(1, Math.round(downloadCfg.value.connections || 4))),
      prefetchSlots: Math.min(4, Math.max(1, Math.round(downloadCfg.value.prefetchSlots || 1))),
      processes: Math.min(8, Math.max(0, Math.round(downloadCfg.value.processes || 0)))
    })) as DownloadCfg
    notify('下载并发已保存（下一次起下载生效）')
  } catch (e) {
    notify((e as Error).message)
  }
}
function openNumChoice(
  title: string,
  desc: string,
  cur: number,
  presets: number[],
  unit: string,
  onPick: (v: number) => void | Promise<void>
): void {
  const list = presets.includes(cur) ? presets : [...presets, cur].sort((a, b) => a - b)
  openChoice({
    title,
    desc,
    value: cur,
    options: list.map((v) => ({ value: v, label: `${v}${unit}` })),
    onPick: (v) => onPick(Number(v))
  })
}
function openConnectionsChoice(): void {
  if (!downloadCfg.value) return
  openNumChoice(
    '下载并发',
    '单任务同时下载的分段数（区间认领，类似 IDM 多连接）',
    downloadCfg.value.connections,
    [1, 2, 4, 6, 8, 12, 16],
    ' 路',
    (v) => {
      if (!downloadCfg.value) return
      downloadCfg.value.connections = v
      return saveDownload()
    }
  )
}
function openPrefetchSlotsChoice(): void {
  if (!downloadCfg.value) return
  openNumChoice(
    '播放时预取并发',
    '播放任务出网时预取任务保留的连接数',
    downloadCfg.value.prefetchSlots,
    [1, 2, 3, 4],
    ' 路',
    (v) => {
      if (!downloadCfg.value) return
      downloadCfg.value.prefetchSlots = v
      return saveDownload()
    }
  )
}
function openProcessesChoice(): void {
  if (!downloadCfg.value) return
  openNumChoice(
    'MP4 多进程下载',
    '0 = 关闭；开启后 MP4 任务启动 N 个独立下载子进程',
    downloadCfg.value.processes,
    [0, 1, 2, 3, 4, 6, 8],
    ' 个',
    (v) => {
      if (!downloadCfg.value) return
      downloadCfg.value.processes = v
      return saveDownload()
    }
  )
}

// 片头片尾跳过（全局默认值；单剧覆盖在播放页设置）
function fmtSkipSec(v: number): string {
  if (!(v > 0)) return '关闭'
  const m = Math.floor(v / 60)
  const s = v % 60
  return m > 0 ? `${m} 分${s ? ` ${s} 秒` : ''}` : `${s} 秒`
}
function toggleSkipEnabled(): void {
  const next = !skip.settings.enabled
  skip.saveGlobal({ enabled: next })
  notify(next ? '已开启片头片尾跳过' : '已关闭片头片尾跳过')
}
function toggleSkipAuto(): void {
  const next = !skip.settings.auto
  skip.saveGlobal({ auto: next })
  notify(next ? '已开启自动跳过' : '已改为显示跳过按钮')
}
function openSkipIntroForm(): void {
  openForm({
    title: '默认片头结束',
    desc: '从 0 播到该秒数之间算片头；0 = 不跳过片头',
    fields: [
      {
        key: 'sec',
        label: '秒数（0–3600）',
        value: String(skip.settings.intro),
        type: 'number',
        inputmode: 'numeric'
      }
    ],
    onSubmit: (v) => {
      const n = Math.max(0, Math.min(3600, Math.round(Number(v.sec) || 0)))
      skip.saveGlobal({ intro: n })
      notify(`默认片头结束已设为 ${fmtSkipSec(n)}`)
    }
  })
}
function openSkipOutroForm(): void {
  openForm({
    title: '默认片尾时长',
    desc: '距结尾多少秒开始算片尾；0 = 不跳过片尾',
    fields: [
      {
        key: 'sec',
        label: '秒数（0–3600）',
        value: String(skip.settings.outro),
        type: 'number',
        inputmode: 'numeric'
      }
    ],
    onSubmit: (v) => {
      const n = Math.max(0, Math.min(3600, Math.round(Number(v.sec) || 0)))
      skip.saveGlobal({ outro: n })
      notify(`默认片尾时长已设为 ${fmtSkipSec(n)}`)
    }
  })
}

// 网络出口 / 站点提取
const netMode = ref<NetProxyMode>('system')
const netLoaded = ref(false)
async function loadNet(): Promise<void> {
  if (netLoaded.value || !store.online) return
  try {
    netMode.value = ((await store.rpc('config.get_net')) as NetConfig).mode
    netLoaded.value = true
  } catch {
    /* 内核未就绪时静默 */
  }
}
async function saveNet(): Promise<void> {
  try {
    netMode.value = ((await store.rpc('config.set_net', { mode: netMode.value })) as NetConfig).mode
    notify(`网络出口已保存：${netMode.value === 'direct' ? '直连（忽略系统代理）' : '跟随系统代理'}`)
  } catch (e) {
    notify((e as Error).message)
  }
}
const netLabel = computed(() => (netMode.value === 'direct' ? '直连（忽略系统代理）' : '跟随系统代理'))
function openNetChoice(): void {
  openChoice({
    title: '网络出口',
    desc: '采集站接口、播放页与分片拉取走哪条路。部分源站会对代理出口 IP 直接回 HTTP 444，此时切成直连即可。',
    value: netMode.value,
    options: [
      { value: 'system', label: '跟随系统代理', desc: '使用系统代理（如 v2rayN）' },
      { value: 'direct', label: '直连（忽略系统代理）', desc: '不经过系统代理，新请求立即生效' }
    ],
    onPick: (v) => {
      netMode.value = v === 'direct' ? 'direct' : 'system'
      return saveNet()
    }
  })
}

const extractCfg = ref<ExtractConfig | null>(null)
async function loadExtract(): Promise<void> {
  if (!store.online) return
  try {
    extractCfg.value = (await store.rpc('config.get_extract')) as ExtractConfig
  } catch {
    /* 内核未就绪时静默 */
  }
}
async function saveExtract(): Promise<void> {
  if (!extractCfg.value) return
  try {
    extractCfg.value = (await store.rpc('config.set_extract', {
      ytdlpEnabled: extractCfg.value.ytdlpEnabled
    })) as ExtractConfig
    notify(`站点提取 yt-dlp 已${extractCfg.value.ytdlpEnabled ? '开启' : '关闭'}（立即生效）`)
  } catch (e) {
    notify((e as Error).message)
  }
}
function toggleExtract(): void {
  if (!extractCfg.value) return
  extractCfg.value.ytdlpEnabled = !extractCfg.value.ytdlpEnabled
  void saveExtract()
}
function openCacheModeChoice(): void {
  openChoice({
    title: '新建任务默认模式',
    desc: '启动新片、换集、换线路都按此建任务；直播自动退化为边下边播',
    value: store.newTaskCacheMode,
    options: cacheModeOptions.map((o) => ({ value: o.value, label: o.label, desc: o.desc })),
    onPick: (v) => {
      store.newTaskCacheMode = v as CacheMode
      void store.saveCacheModePref()
      notify('默认模式已保存')
    }
  })
}
const cacheModeLabel = computed(
  () => cacheModeOptions.find((o) => o.value === store.newTaskCacheMode)?.label ?? store.newTaskCacheMode
)

async function onPing(): Promise<void> {
  try {
    await store.ping()
    notify('内核连接正常')
  } catch (e) {
    notify((e as Error).message)
  }
}
async function onRefreshTasks(): Promise<void> {
  try {
    await store.refreshTasks()
    notify(`任务列表已刷新（${store.tasks.length} 个任务）`)
  } catch (e) {
    notify((e as Error).message)
  }
}

// ---- 片源内容缓存 ----
const srcStats = ref<SrcCacheStats | null>(null)
const srcPolicy = ref<SrcCachePolicy | null>(null)
const srcLoading = ref(false)
const srcSaving = ref(false)
const srcClearing = ref('')
const SRC_KIND_LABELS: Record<string, string> = {
  search: '搜索结果',
  category: '分类/更新流',
  detail: '片源详情',
  tmdb: 'TMDB 评分',
  poster: '海报图片',
  parselink: '解析直链'
}
function fmtBytes(b: number): string {
  if (b >= 1024 * 1024 * 1024) return `${(b / 1024 / 1024 / 1024).toFixed(2)} GB`
  if (b >= 1024 * 1024) return `${(b / 1024 / 1024).toFixed(1)} MB`
  if (b >= 1024) return `${Math.round(b / 1024)} KB`
  return `${b} B`
}
const srcHitRate = computed(() => {
  const s = srcStats.value
  if (!s) return '—'
  const total = s.hits + s.misses
  if (!total) return '—'
  return `${Math.round((s.hits / total) * 100)}%`
})
async function loadSrcCache(): Promise<void> {
  if (!store.online) return
  srcLoading.value = true
  try {
    const r = (await store.rpc('cache.src_stats')) as { stats: SrcCacheStats; policy: SrcCachePolicy }
    srcStats.value = r.stats
    srcPolicy.value = r.policy
  } catch {
    /* 内核未就绪时静默 */
  } finally {
    srcLoading.value = false
  }
}
async function saveSrcPolicy(): Promise<void> {
  if (!srcPolicy.value || srcSaving.value) return
  srcSaving.value = true
  try {
    const r = (await store.rpc('config.set_src_cache_policy', { ...srcPolicy.value })) as {
      policy: SrcCachePolicy
    }
    srcPolicy.value = r.policy
    notify('片源缓存策略已保存')
    await loadSrcCache()
  } catch (e) {
    notify((e as Error).message)
  } finally {
    srcSaving.value = false
  }
}
async function onClearSrcCache(kind?: string): Promise<void> {
  if (srcClearing.value) return
  srcClearing.value = kind ?? 'all'
  try {
    const r = (await store.rpc('cache.src_clear', kind ? { kind } : {})) as {
      removed: number
      freedBytes: number
    }
    notify(
      `已清理${kind ? SRC_KIND_LABELS[kind] ?? kind : '全部'}缓存：${r.removed} 条 / ${fmtBytes(r.freedBytes)}`
    )
    await loadSrcCache()
  } catch (e) {
    notify((e as Error).message)
  } finally {
    srcClearing.value = ''
  }
}
function confirmClearSrc(kind?: string): void {
  const label = kind ? SRC_KIND_LABELS[kind] ?? kind : '全部片源缓存'
  confirmAction('清理片源缓存', `确定清理${label}？清理后再次访问会重新请求源站。`, () => onClearSrcCache(kind), '清理')
}
function openSrcNumChoice(
  title: string,
  key: keyof SrcCachePolicy,
  presets: number[],
  unit: string
): void {
  if (!srcPolicy.value) return
  const cur = Number(srcPolicy.value[key])
  const list = presets.includes(cur) ? presets : [...presets, cur].sort((a, b) => a - b)
  openChoice({
    title,
    desc: '修改后自动保存（下一次请求生效）',
    value: cur,
    options: list.map((v) => ({ value: v, label: `${v} ${unit}` })),
    onPick: (v) => {
      if (!srcPolicy.value) return
      ;(srcPolicy.value as unknown as Record<string, unknown>)[key] = Number(v)
      return saveSrcPolicy()
    }
  })
}
function toggleOfflineFallback(): void {
  if (!srcPolicy.value) return
  srcPolicy.value.offlineFallback = !srcPolicy.value.offlineFallback
  void saveSrcPolicy()
}

// ---- 软件更新 ----
const PHASE_TEXT: Record<UpdatePhase, string> = {
  idle: '尚未检查',
  checking: '正在检查…',
  uptodate: '已是最新版本',
  available: '发现新版本',
  downloading: '正在下载升级包…',
  paused: '下载已暂停',
  downloaded: '升级包已就绪',
  applying: '正在应用升级…',
  'restart-required': '等待重启',
  error: '更新出错'
}
function fmtSpeed(b: number): string {
  if (b >= 1024 * 1024) return `${(b / 1024 / 1024).toFixed(1)} MB/s`
  return `${Math.max(1, Math.round(b / 1024))} KB/s`
}
function fmtDate(iso: string): string {
  return iso ? iso.slice(0, 10) : '—'
}
const updatePhaseText = computed(() =>
  upd.st.phase === 'restart-required' ? upd.restartHint : PHASE_TEXT[upd.st.phase]
)
const updIntervalLabel = computed(() => {
  const map: Record<number, string> = {
    1: '每小时',
    3: '每 3 小时',
    6: '每 6 小时',
    12: '每 12 小时',
    24: '每天',
    72: '每 3 天'
  }
  return map[upd.st.config.intervalHours] ?? `每 ${upd.st.config.intervalHours} 小时`
})
const updateProgressText = computed(() => {
  const p = upd.st.progress
  if (!p) return ''
  const pct = upd.pct >= 0 ? `${(upd.pct * 100).toFixed(0)}%` : ''
  const size = `${(p.received / 1048576).toFixed(1)}/${p.total ? (p.total / 1048576).toFixed(1) + ' MB' : '—'}`
  const speed = upd.st.phase === 'downloading' ? ` · ${fmtSpeed(p.speed)}` : ''
  return `${pct} ${size}${speed}`.trim()
})
async function checkUpdate(): Promise<void> {
  try {
    await upd.check()
    notify(PHASE_TEXT[upd.st.phase])
  } catch (e) {
    notify((e as Error).message)
  }
}
function openUpdToggle(key: 'enabled' | 'autoDownload', label: string): void {
  const next = !upd.st.config[key]
  void upd
    .setConfig({ [key]: next })
    .then(() => notify(`${label}已${next ? '开启' : '关闭'}`))
    .catch((e: Error) => notify(e.message))
}
function openUpdIntervalChoice(): void {
  openChoice({
    title: '自动检查间隔',
    value: upd.st.config.intervalHours,
    options: [
      { value: 1, label: '每小时' },
      { value: 3, label: '每 3 小时' },
      { value: 6, label: '每 6 小时' },
      { value: 12, label: '每 12 小时' },
      { value: 24, label: '每天' },
      { value: 72, label: '每 3 天' }
    ],
    onPick: (v) => {
      void upd
        .setConfig({ intervalHours: Number(v) })
        .then(() => notify('检查间隔已保存'))
        .catch((e: Error) => notify(e.message))
    }
  })
}
function editUpdateRepo(): void {
  openForm({
    title: '更新源',
    desc: 'GitHub 仓库，格式 owner/repo',
    fields: [{ key: 'repo', label: 'GitHub 仓库', value: upd.st.config.repo, placeholder: 'owner/repo' }],
    submitLabel: '保存更新源',
    onSubmit: async (v) => {
      try {
        await upd.setConfig({ repo: v.repo.trim() })
        notify('更新源已保存')
      } catch (e) {
        notify((e as Error).message)
      }
    }
  })
}
function editUpdateExtra(): void {
  openForm({
    title: '自定义镜像前缀',
    desc: '每行一个镜像前缀，如 https://my-mirror.example/（留空只用内置通道）',
    fields: [
      {
        key: 'extra',
        label: '镜像前缀',
        value: (upd.st.config.extraChannels ?? []).join('\n'),
        type: 'textarea',
        placeholder: '每行一个镜像前缀'
      }
    ],
    submitLabel: '保存',
    onSubmit: async (v) => {
      const extraChannels = v.extra
        .split('\n')
        .map((s) => s.trim())
        .filter(Boolean)
      try {
        await upd.setConfig({ extraChannels })
        notify('自定义镜像前缀已保存')
      } catch (e) {
        notify((e as Error).message)
      }
    }
  })
}
async function testUpdateChannels(): Promise<void> {
  try {
    await upd.testChannels()
    const ok = upd.probes.filter((p) => p.ok).length
    notify(`通道探测完成：可用 ${ok}/${upd.probes.length}`)
  } catch (e) {
    notify((e as Error).message)
  }
}
function openUpdateNotes(): void {
  panelDlg.value = { title: '更新说明', kind: 'notes', notes: upd.st.latest?.notes ?? '' }
}
function openVersionHistory(): void {
  panelDlg.value = { title: '版本记录（近 5 期）', kind: 'history' }
}
function doRestoreBackup(): void {
  confirmAction('还原上一版', '将用上一版程序替换当前版本，用户数据不受影响。', async () => {
    try {
      await upd.restoreBackup()
      notify('已开始还原上一版')
    } catch (e) {
      notify((e as Error).message)
    }
  })
}

// ---- 设备与互联（Android Client） ----
const lanNow = ref(Date.now())
let lanClock: ReturnType<typeof setInterval> | null = null
const lanStatus = computed(() => lan.status)
const lanCfg = computed(() => lan.status?.config ?? null)
const pcPeers = computed<LanPeer[]>(() => lan.pcPeers)
const primaryPc = computed<LanPeer | null>(() => pcPeers.value[0] ?? null)
const lanCache = computed(
  () =>
    lan.status?.cache ?? {
      hits: 0,
      misses: 0,
      bytesSaved: 0,
      assistEnabled: true,
      assistMode: 'stream',
      sessions: []
    }
)
const manualHost = ref('')
const manualPort = ref(47890)
const manualCode = ref('')
const discoveredHosts = ref<LanDiscoveredHost[]>([])
const hostCertByAddress = ref<Record<string, string>>({})

function fmtAgo(ts?: number | null): string {
  if (!ts) return '从未在线'
  const diff = Math.max(0, lanNow.value - ts)
  if (diff < 60_000) return `${Math.max(1, Math.round(diff / 1000))} 秒前在线`
  if (diff < 3_600_000) return `${Math.round(diff / 60_000)} 分钟前在线`
  return `${Math.round(diff / 3_600_000)} 小时前在线`
}
function syncAgoText(ts?: number | null): string {
  if (!ts) return '尚未同步'
  return fmtAgo(ts).replace('在线', '')
}
function isHostPicked(h: LanDiscoveredHost): boolean {
  const addr = h.address || ''
  const idx = addr.lastIndexOf(':')
  const host = idx > 0 ? addr.slice(0, idx) : addr
  const port = idx > 0 ? Number(addr.slice(idx + 1)) : h.tcpPort || 47890
  return manualHost.value.trim() === host && Number(manualPort.value) === port
}
async function onLanDiscover(): Promise<void> {
  try {
    const hosts = await lan.discover()
    discoveredHosts.value = hosts
    const certs = { ...hostCertByAddress.value }
    for (const h of hosts) {
      if (h.address) certs[h.address] = h.certHex
    }
    hostCertByAddress.value = certs
    if (!hosts.length) {
      notify('未发现设备：请确认电脑端已开启互联且在同一局域网')
    } else if (hosts.length === 1) {
      pickHostAndPair(hosts[0])
    } else {
      notify(`发现 ${hosts.length} 台电脑，请在下方列表选择`)
    }
  } catch (e) {
    notify((e as Error).message)
  }
}
function pickHostAndPair(h: LanDiscoveredHost): void {
  const addr = h.address || ''
  const idx = addr.lastIndexOf(':')
  manualHost.value = idx > 0 ? addr.slice(0, idx) : addr
  manualPort.value = h.tcpPort || 47890
  manualCode.value = ''
  openPairForm()
}
function openPairForm(): void {
  openForm({
    title: primaryPc.value ? '添加或重新关联电脑' : '关联电脑',
    desc: '输入电脑端「设置 → 设备与互联」显示的 6 位配对码；地址与端口可修改。',
    fields: [
      { key: 'host', label: '电脑地址', value: manualHost.value, placeholder: '192.168.1.10' },
      {
        key: 'port',
        label: '端口',
        value: String(manualPort.value || 47890),
        type: 'number',
        inputmode: 'numeric'
      },
      {
        key: 'code',
        label: '6 位配对码',
        value: manualCode.value,
        placeholder: '000000',
        inputmode: 'numeric',
        maxlength: 6
      }
    ],
    autofocus: 'code',
    submitLabel: '关联电脑',
    onSubmit: async (v) => {
      manualHost.value = v.host.trim()
      manualPort.value = Number(v.port) || 47890
      manualCode.value = v.code.trim()
      await onLanConnect()
    }
  })
}
async function onLanConnect(): Promise<void> {
  const host = manualHost.value.trim()
  const port = Number(manualPort.value) || 47890
  const code = manualCode.value.trim()
  if (!host) {
    notify('请填写或选择电脑地址')
    return
  }
  if (!/^\d{6}$/.test(code)) {
    notify('请输入 6 位数字配对码')
    return
  }
  const certHex = hostCertByAddress.value[`${host}:${port}`] ?? hostCertByAddress.value[host]
  try {
    await lan.pairConnect(host, port, code, certHex)
    manualCode.value = ''
    notify('配对请求已发送，请在电脑端点击「允许关联」')
  } catch (e) {
    notify((e as Error).message)
  }
}
async function onLanSyncNow(): Promise<void> {
  try {
    await lan.syncNow()
    notify('已触发同步')
  } catch (e) {
    notify((e as Error).message)
  }
}
function onLanToggle(key: 'autoSync' | 'autoCacheAccel', label: string): void {
  const cur = !!lanCfg.value?.[key]
  void lan
    .setConfig({ [key]: !cur })
    .then(() => notify(`${label}已${!cur ? '开启' : '关闭'}`))
    .catch((e: Error) => notify(e.message))
}
function confirmRemovePeer(peer: LanPeer): void {
  confirmAction('解除关联', `确定解除与「${peer.name}」的关联？解除后对方需要重新输入配对码。`, async () => {
    try {
      await lan.removePeer(peer.id)
      notify('已解除关联')
    } catch (e) {
      notify((e as Error).message)
    }
  })
}

// ---- 内容源 ----
const syncBusy = ref(false)
const probeBusy = ref(false)
async function loadSources(): Promise<void> {
  if (!store.online) return
  await Promise.all([catalog.refreshSources().catch(() => {}), catalog.loadPresetStat().catch(() => {})])
}
async function onSyncPresets(): Promise<void> {
  syncBusy.value = true
  try {
    const r = await catalog.syncPresets()
    notify(r.added ? `已补入 ${r.added} 个预设源站` : '预设库已全部就位')
  } catch (e) {
    notify((e as Error).message)
  } finally {
    syncBusy.value = false
  }
}
async function onProbeAll(): Promise<void> {
  probeBusy.value = true
  try {
    const r = await catalog.probeAllSources()
    notify(`测速完成：可用 ${r.ok} 个，失败 ${r.fail} 个`)
  } catch (e) {
    notify((e as Error).message)
  } finally {
    probeBusy.value = false
  }
}
async function onDisableDead(): Promise<void> {
  try {
    const n = await catalog.disableDeadSources()
    notify(n > 0 ? `已停用 ${n} 个失效源站` : '没有需要停用的源站')
  } catch (e) {
    notify((e as Error).message)
  }
}
async function doImport(text: string, url: string): Promise<void> {
  if (!text.trim() && !url.trim()) {
    notify('请粘贴源清单或填写订阅地址')
    return
  }
  try {
    const r = await catalog.importSources({ text, url })
    catalog.lastImportSummary =
      `新增 ${r.importedCount} 个 · 跳过已存在 ${r.skipped} 个 · 探测失败 ${r.failedCount} 个` +
      (r.adultDropped ? ` · 忽略成人向 ${r.adultDropped} 个` : '') +
      (r.failed.length ? ` · ${r.failed.slice(0, 3).join('；')}` : '')
    notify(`已导入 ${r.importedCount} 个源站`)
    await catalog.loadPresetStat().catch(() => {})
  } catch (e) {
    notify((e as Error).message)
  }
}
function openImportTextForm(): void {
  openForm({
    title: '批量导入源清单',
    desc: '每行一个：名称$https://…/api.php/provide/vod；也可整段粘贴 LibreTV / MoonTV 订阅 JSON 或 Base58 订阅文本',
    fields: [
      {
        key: 'text',
        label: '源清单',
        value: '',
        type: 'textarea',
        placeholder: '名称$https://…/api.php/provide/vod'
      }
    ],
    submitLabel: '解析并导入',
    onSubmit: async (v) => doImport(v.text, '')
  })
}
function openImportUrlForm(): void {
  openForm({
    title: '从订阅地址导入',
    desc: '拉取订阅地址后解析导入，如 Gist / 静态 JSON 的公开 URL',
    fields: [
      { key: 'url', label: '订阅地址', value: '', placeholder: 'https://…' }
    ],
    submitLabel: '解析并导入',
    onSubmit: async (v) => doImport('', v.url)
  })
}
function openAddSourceForm(): void {
  openForm({
    title: '添加源站',
    desc: '添加前会自动探测；同 API 已存在时自动跳过',
    fields: [
      { key: 'name', label: '源站名称', value: '', placeholder: '例如：某某资源' },
      { key: 'api', label: 'API 地址', value: '', placeholder: 'https://…/api.php/provide/vod' }
    ],
    submitLabel: '添加（自动探测）',
    onSubmit: async (v) => {
      if (!v.name.trim() || !v.api.trim()) {
        notify('请填写名称与 API 地址')
        return
      }
      try {
        await catalog.addSource(v.name.trim(), v.api.trim())
        notify('源站已添加')
      } catch (e) {
        notify((e as Error).message)
      }
    }
  })
}
function openSourceActions(s: CatalogSource): void {
  openChoice({
    title: s.name,
    desc: `${s.builtin ? '内置源站 · ' : ''}${s.enabled ? '已启用' : '已停用'} · 视频 ${s.videoCount != null ? s.videoCount.toLocaleString() : '—'} · 延迟 ${s.latencyMs != null ? `${s.latencyMs}ms` : '—'}\n${s.api}`,
    value: null,
    options: [
      { value: 'toggle', label: s.enabled ? '停用该源站' : '启用该源站' },
      { value: 'test', label: '测速' },
      { value: 'remove', label: '删除该源站', danger: true },
      { value: 'cancel', label: '取消' }
    ],
    onPick: async (v) => {
      if (v === 'toggle') {
        await catalog.updateSource(s.id, { enabled: !s.enabled }).catch((e: Error) => notify(e.message))
      } else if (v === 'test') {
        try {
          const ms = await catalog.testSource(s.id)
          notify(`测速 ${ms}ms`)
        } catch (e) {
          notify((e as Error).message)
        }
      } else if (v === 'remove') {
        confirmAction('删除源站', `确定删除「${s.name}」？`, async () => {
          await catalog.removeSource(s.id).catch((e: Error) => notify(e.message))
          notify('源站已删除')
        })
      }
    }
  })
}
async function editTmdbKey(): Promise<void> {
  let cur = ''
  try {
    cur = await catalog.loadTmdbKey()
  } catch {
    /* ignore */
  }
  openForm({
    title: 'TMDB 评分',
    desc: '可选。填 TMDB API Key 后，热榜与详情会带 TMDB 评分、人气；不填则完全不请求 TMDB。',
    fields: [{ key: 'key', label: 'TMDB API Key（v3 auth）', value: cur, type: 'password' }],
    submitLabel: '保存',
    onSubmit: async (v) => {
      try {
        await catalog.saveTmdbKey(v.key)
        notify(catalog.tmdbKey ? 'TMDB Key 已保存，详情页将展示评分' : 'TMDB Key 已清除')
      } catch (e) {
        notify((e as Error).message)
      }
    }
  })
}
async function editSubtitleKey(): Promise<void> {
  let cur = ''
  try {
    cur = await store.loadSubtitleKey()
  } catch {
    /* ignore */
  }
  openForm({
    title: '字幕自动下载',
    desc: '可选。填 OpenSubtitles.com 的 API Key 后，播放页可按片名搜索并下载外挂字幕。',
    fields: [{ key: 'key', label: 'OpenSubtitles API Key', value: cur, type: 'password' }],
    submitLabel: '保存',
    onSubmit: async (v) => {
      try {
        await store.saveSubtitleKey(v.key)
        notify(store.subtitleKey ? 'OpenSubtitles Key 已保存' : 'OpenSubtitles Key 已清除')
      } catch (e) {
        notify((e as Error).message)
      }
    }
  })
}

// ---- 弹幕 ----
const dmBusy = ref(false)
const dmTestMsg = ref('')
const dmTestOk = ref<boolean | null>(null)
const dmProviderLabel = computed(() => {
  const map: Record<string, string> = {
    dandanplay: '弹弹play',
    local: '仅本地弹幕',
    off: '关闭弹幕'
  }
  return map[dm.settings.provider] ?? dm.settings.provider
})
const dmAssBusy = ref(false)
const dmAssMsg = ref('')
const dmAssOk = ref(false)

function onDmNum(key: keyof DanmakuSettings, ev: Event): void {
  const v = Number((ev.target as HTMLInputElement).value)
  if (Number.isFinite(v)) void dm.saveSettings({ [key]: v } as Partial<DanmakuSettings>)
}
function toggleDmBool(key: keyof DanmakuSettings, label: string): void {
  const next = !(dm.settings[key] as boolean)
  void dm
    .saveSettings({ [key]: next } as Partial<DanmakuSettings>)
    .then(() => notify(`${label}已${next ? '开启' : '关闭'}`))
    .catch((e: Error) => notify(e.message))
}
function openDmProviderChoice(): void {
  openChoice({
    title: '弹幕来源',
    desc: dm.hasCredentials ? `已配置 ${dm.appIdMasked}` : '未配置凭据，仍可发送本地弹幕',
    value: dm.settings.provider,
    options: [
      { value: 'dandanplay', label: '弹弹play（在线弹幕库）', desc: '自动匹配在线弹幕' },
      { value: 'local', label: '仅本地弹幕', desc: '只显示本地导入/缓存的弹幕' },
      { value: 'off', label: '关闭弹幕', desc: '不加载也不显示弹幕' }
    ],
    onPick: (v) => {
      void dm
        .saveSettings({ provider: v as DanmakuSettings['provider'] })
        .then(() => notify('弹幕来源已保存'))
        .catch((e: Error) => notify(e.message))
    }
  })
}
async function saveDmCredentials(appId: string, secret: string): Promise<void> {
  if (!appId.trim() || !secret.trim()) {
    dmTestMsg.value = 'AppId 与 AppSecret 都要填写'
    dmTestOk.value = false
    notify(dmTestMsg.value)
    return
  }
  dmBusy.value = true
  try {
    const r = await dm.setCredentials(appId.trim(), secret.trim())
    dmTestMsg.value = r.message
    dmTestOk.value = r.ok
    if (r.ok) {
      const t = await dm.testCredentials()
      dmTestMsg.value = t.message
      dmTestOk.value = t.ok
    }
    notify(dmTestMsg.value)
  } finally {
    dmBusy.value = false
  }
}
function editDmCredentials(): void {
  openForm({
    title: '弹弹play 凭据',
    desc: '填写弹弹play 开放平台申请的 AppId 与 AppSecret；保存后会自动测试。申请地址 doc.dandanplay.com。',
    fields: [
      { key: 'appId', label: 'AppId', value: '', placeholder: 'AppId' },
      { key: 'secret', label: 'AppSecret', value: '', placeholder: 'AppSecret', type: 'password' }
    ],
    autofocus: 'appId',
    submitLabel: '保存并测试',
    onSubmit: async (v) => saveDmCredentials(v.appId, v.secret)
  })
}
async function testDmCredentials(): Promise<void> {
  dmBusy.value = true
  try {
    const r = await dm.testCredentials()
    dmTestMsg.value = r.message
    dmTestOk.value = r.ok
    notify(r.message)
  } finally {
    dmBusy.value = false
  }
}
function confirmClearDmCredentials(): void {
  confirmAction('清除弹幕凭据', '清除后第三方在线弹幕源将不可用，本地弹幕仍可使用。', async () => {
    dmBusy.value = true
    try {
      await dm.clearCredentials()
      dmTestMsg.value = '凭据已清除，第三方弹幕源将不可用'
      dmTestOk.value = null
      notify(dmTestMsg.value)
    } finally {
      dmBusy.value = false
    }
  }, '清除')
}
function editBlockedWords(): void {
  openForm({
    title: '弹幕屏蔽词',
    desc: '每行一个关键词，命中（大小写不敏感）的弹幕将不显示；保存后当前播放的频道会立即重新过滤。',
    fields: [
      {
        key: 'words',
        label: '屏蔽词',
        value: (dm.settings.blockedWords ?? []).join('\n'),
        type: 'textarea',
        placeholder: '每行一个关键词'
      }
    ],
    submitLabel: '保存屏蔽词',
    onSubmit: async (v) => {
      const words = v.words
        .split('\n')
        .map((s) => s.trim())
        .filter(Boolean)
      try {
        await dm.saveSettings({ blockedWords: words })
        notify(`屏蔽词已保存（${words.length} 个生效）`)
      } catch (e) {
        notify((e as Error).message)
      }
    }
  })
}
function confirmRemoveChannel(id: string, title: string): void {
  confirmAction('删除弹幕缓存', `确定删除「${title}」的已缓存弹幕？`, async () => {
    try {
      await dm.removeChannel(id)
      notify('已删除该弹幕缓存')
    } catch (e) {
      notify((e as Error).message)
    }
  }, '删除')
}
const assCacheSize = computed(() => {
  const b = dm.assCache.bytes
  if (b >= 1024 * 1024) return `${(b / 1024 / 1024).toFixed(1)} MB`
  return `${Math.max(b > 0 ? 1 : 0, Math.round(b / 1024))} KB`
})
async function onCleanAssCache(): Promise<void> {
  if (dmAssBusy.value) return
  dmAssBusy.value = true
  try {
    const r = await dm.cleanAssCache(0)
    dmAssMsg.value = r.message
    dmAssOk.value = r.removed > 0
    notify(r.message)
  } finally {
    dmAssBusy.value = false
  }
}

// ---- 关于 ----
const diagPath = ref('')
async function openLogDir(): Promise<void> {
  const ok = await window.polyframe?.openLog?.()
  if (!ok) notify('日志尚未生成（内核未启动过）')
}

// ---- 初始化 ----
watch(
  () => store.online,
  (on) => {
    if (!on) return
    void loadPolicy()
    void loadPrefetch()
    void loadDownload()
    void loadNet()
    void loadExtract()
    void loadSrcCache()
    void loadSources()
    void dm.loadChannels()
    void dm.loadAssCache()
    void lan.refresh()
  },
  { immediate: true }
)

onMounted(() => {
  lan.init()
  lanClock = setInterval(() => (lanNow.value = Date.now()), 1000)
  void catalog.loadTmdbKey().catch(() => {})
  void store.loadSubtitleKey().catch(() => {})
  void window.polyframe?.diagPath?.().then((p) => (diagPath.value = p || ''))
  window.addEventListener('pf-back-request', onBackRequest)
  // 进入设置页先把焦点放到当前分类，避免停留在左侧主导航上、按右键落到随机分类
  void nextTick(() => {
    const cat = rootEl.value?.querySelector<HTMLElement>('.tv-set-cat.active, .tv-set-cat')
    cat?.focus({ preventScroll: true })
  })
})

onBeforeUnmount(() => {
  lan.stop()
  if (lanClock) clearInterval(lanClock)
  lanClock = null
  if (toastTimer) clearTimeout(toastTimer)
  window.removeEventListener('pf-back-request', onBackRequest)
})
</script>

<template>
  <div ref="rootEl" class="tv-settings">
    <header class="tv-set-head">
      <div>
        <h1>设置</h1>
        <p>遥控器：方向键选择 · OK 确认/切换 · 返回键返回</p>
      </div>
      <div class="tv-set-status" :class="{ on: store.online }">
        <span class="dot" aria-hidden="true"></span>
        {{ store.online ? '内核在线' : store.statusText }}
      </div>
    </header>

    <div class="tv-set-shell">
      <nav class="tv-set-cats" aria-label="设置分类">
        <button
          v-for="c in CATS"
          :key="c.id"
          type="button"
          class="tv-set-cat"
          :class="{ active: activeCat === c.id }"
          :aria-current="activeCat === c.id ? 'true' : undefined"
          @focus="onCatFocus(c.id)"
          @click="selectCat(c.id)"
        >
          <span class="cat-copy">
            <b>{{ c.label }}</b>
            <small>{{ c.desc }}</small>
          </span>
          <svg class="cat-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="m9 5 7 7-7 7" />
          </svg>
        </button>
      </nav>

      <section ref="panelEl" class="tv-set-panel">
        <header class="tv-panel-head">
          <h2>{{ currentCat.label }}</h2>
          <p>{{ currentCat.desc }}</p>
        </header>

        <!-- ===== 外观 ===== -->
        <template v-if="activeCat === 'appearance'">
          <div class="tv-group">
            <div class="tv-group-head">
              <h3>主题皮肤</h3>
              <p>立即生效并记住选择</p>
            </div>
            <button type="button" class="tv-row" @click="openThemeChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">主题皮肤</span>
                <span class="tv-row-desc">与左下角的明暗切换等价。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ theme.isDark ? '暗色' : '亮色' }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
          </div>
        </template>

        <!-- ===== 播放与缓存 ===== -->
        <template v-else-if="activeCat === 'playback'">
          <div class="tv-group">
            <div class="tv-group-head">
              <h3>内核状态</h3>
              <p>播放与下载内核的运行情况</p>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">状态</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val" :class="{ ok: store.online }">{{ store.statusText }}</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">内核版本</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val mono">{{ store.coreInfo?.version ?? '—' }}</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">RPC 端口</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val mono">{{ store.rpcPort ?? '—' }}</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">代理端口</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val mono">{{ store.proxyPort ?? '—' }}</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">Ping</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val mono">{{ store.pingMs !== null ? `${store.pingMs} ms` : '—' }}</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">播放内核</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val ok">{{ store.engine === 'exo' ? 'Media3 ExoPlayer' : 'hls.js 兜底' }}</span></span>
            </div>
            <div v-if="store.statusError" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc bad-text">{{ store.statusError }}</span></span>
            </div>
            <button type="button" class="tv-row" :disabled="!store.online" @click="onPing">
              <span class="tv-row-main"><span class="tv-row-label">Ping 内核</span><span class="tv-row-desc">测试当前内核 RPC 连接是否正常</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button type="button" class="tv-row" :disabled="!store.online" @click="onRefreshTasks">
              <span class="tv-row-main"><span class="tv-row-label">刷新任务</span><span class="tv-row-desc">重新拉取任务列表</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>播放与缓存</h3>
              <p>修改后立即保存，下一次起播/起下载生效</p>
            </div>
            <button type="button" class="tv-row" :disabled="!store.online" @click="openNetChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">网络出口</span>
                <span class="tv-row-desc">部分源站对代理出口 IP 直接回 HTTP 444，切直连即可。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ netLabel }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button v-if="extractCfg" type="button" class="tv-row" :disabled="!store.online" @click="toggleExtract">
              <span class="tv-row-main">
                <span class="tv-row-label">站点提取（yt-dlp）</span>
                <span class="tv-row-desc">
                  页面抓不到直链时的兜底提取；
                  {{ extractCfg.ytdlpAvailable ? `已检测到 yt-dlp${extractCfg.ytdlpVersion ? ' · ' + extractCfg.ytdlpVersion : ''}` : '未检测到 yt-dlp' }}
                </span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: extractCfg.ytdlpEnabled }"><i></i></span>
                <span class="tv-row-val">{{ extractCfg.ytdlpEnabled ? '启用' : '关闭' }}</span>
              </span>
            </button>
            <button type="button" class="tv-row" @click="openCacheModeChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">新建任务默认模式</span>
                <span class="tv-row-desc">启动新片、换集、换线路都按此建任务；直播自动退化为边下边播。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ cacheModeLabel }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button type="button" class="tv-row" :disabled="!store.online" @click="openPrefetchChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">剧集预缓存</span>
                <span class="tv-row-desc">{{ prefetchHint }}</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ prefetchLabel }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button v-if="prefetchChoice === 'custom'" type="button" class="tv-row" :disabled="!store.online" @click="openPrefetchCountChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">预缓存集数</span>
                <span class="tv-row-desc">超过剩余集数时按实际剩余缓存。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ prefetchCount }} 集</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button v-if="downloadCfg" type="button" class="tv-row" :disabled="!store.online" @click="openConnectionsChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">下载并发</span>
                <span class="tv-row-desc">单任务同时下载的分段数（区间认领，类似 IDM 多连接）。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ downloadCfg.connections }} 路</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button v-if="downloadCfg" type="button" class="tv-row" :disabled="!store.online" @click="openPrefetchSlotsChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">播放时预取并发</span>
                <span class="tv-row-desc">播放任务还在出网时，预取任务保留的连接数。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ downloadCfg.prefetchSlots }} 路</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button v-if="downloadCfg" type="button" class="tv-row" :disabled="!store.online" @click="openProcessesChoice">
              <span class="tv-row-main">
                <span class="tv-row-label">MP4 多进程下载</span>
                <span class="tv-row-desc">0 = 关闭；开启后 MP4 任务启动 N 个独立下载子进程。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ downloadCfg.processes }} 个</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button type="button" class="tv-row" @click="toggleSkipEnabled">
              <span class="tv-row-main">
                <span class="tv-row-label">跳过片头片尾</span>
                <span class="tv-row-desc">全局默认开关；播放页可按当前剧单独设置并记住。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: skip.settings.enabled }"><i></i></span>
                <span class="tv-row-val">{{ skip.settings.enabled ? '启用' : '关闭' }}</span>
              </span>
            </button>
            <button v-if="skip.settings.enabled" type="button" class="tv-row" @click="toggleSkipAuto">
              <span class="tv-row-main">
                <span class="tv-row-label">自动跳过</span>
                <span class="tv-row-desc">进入片头/片尾区间直接跳过；关闭则只显示跳过按钮。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: skip.settings.auto }"><i></i></span>
                <span class="tv-row-val">{{ skip.settings.auto ? '自动跳过' : '显示按钮' }}</span>
              </span>
            </button>
            <button v-if="skip.settings.enabled" type="button" class="tv-row" @click="openSkipIntroForm">
              <span class="tv-row-main">
                <span class="tv-row-label">默认片头结束</span>
                <span class="tv-row-desc">从 0 播到该秒数之间算片头；0 = 不跳过片头。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ fmtSkipSec(skip.settings.intro) }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button v-if="skip.settings.enabled" type="button" class="tv-row" @click="openSkipOutroForm">
              <span class="tv-row-main">
                <span class="tv-row-label">默认片尾时长</span>
                <span class="tv-row-desc">距结尾多少秒开始算片尾；0 = 不跳过片尾。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ fmtSkipSec(skip.settings.outro) }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
          </div>
        </template>

        <!-- ===== 存储与清理 ===== -->
        <template v-else-if="activeCat === 'storage'">
          <div class="tv-group">
            <div class="tv-group-head">
              <h3>存储与清理</h3>
              <p>改完即存，下一次清理循环生效</p>
            </div>
            <template v-if="policy">
              <button type="button" class="tv-row" @click="openRetainChoice">
                <span class="tv-row-main">
                  <span class="tv-row-label">播放完成后保留</span>
                  <span class="tv-row-desc">覆盖 ≥90% 且到达片尾附近才算播完，按此保留 {{ retainDayLabel(policy.retainDays) }}。</span>
                </span>
                <span class="tv-row-ctl">
                  <span class="tv-row-val">{{ retainDayLabel(policy.retainDays) }}</span>
                  <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
                </span>
              </button>
              <button type="button" class="tv-row" @click="openUnfinishedChoice">
                <span class="tv-row-main">
                  <span class="tv-row-label">未播完保留</span>
                  <span class="tv-row-desc">按最近播放时间计算，超时后清理。</span>
                </span>
                <span class="tv-row-ctl">
                  <span class="tv-row-val">{{ policy.unfinishedDays }} 天</span>
                  <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
                </span>
              </button>
              <button type="button" class="tv-row" @click="openCapacityChoice">
                <span class="tv-row-main">
                  <span class="tv-row-label">容量上限</span>
                  <span class="tv-row-desc">超出后按最久未用淘汰（在播任务受保护）。</span>
                </span>
                <span class="tv-row-ctl">
                  <span class="tv-row-val">{{ policy.capacityGb }} GB</span>
                  <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
                </span>
              </button>
            </template>
            <div v-else class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc">内核在线后载入清理策略</span></span>
            </div>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>片源内容缓存</h3>
              <p>搜索、分类、详情、TMDB 评分、海报与解析直链都会落盘复用</p>
            </div>
            <template v-if="srcStats">
              <div class="tv-row is-info">
                <span class="tv-row-main"><span class="tv-row-label">占用空间</span></span>
                <span class="tv-row-ctl"><span class="tv-row-val mono">{{ fmtBytes(srcStats.bytes) }}</span></span>
              </div>
              <div class="tv-row is-info">
                <span class="tv-row-main"><span class="tv-row-label">缓存条目</span></span>
                <span class="tv-row-ctl"><span class="tv-row-val mono">{{ srcStats.entries }} 条</span></span>
              </div>
              <div class="tv-row is-info">
                <span class="tv-row-main"><span class="tv-row-label">命中率</span></span>
                <span class="tv-row-ctl"><span class="tv-row-val mono">{{ srcHitRate }}（命中 {{ srcStats.hits }} / 未命中 {{ srcStats.misses }}）</span></span>
              </div>
              <div class="tv-row is-info">
                <span class="tv-row-main"><span class="tv-row-label">降级复用</span></span>
                <span class="tv-row-ctl"><span class="tv-row-val mono">{{ srcStats.staleServed }} 次</span></span>
              </div>
            </template>
            <div v-else class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc">内核在线后载入片源缓存统计</span></span>
            </div>
            <button type="button" class="tv-row" :disabled="srcLoading" @click="loadSrcCache">
              <span class="tv-row-main"><span class="tv-row-label">刷新统计</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcLoading ? '刷新中…' : '执行' }}</span></span>
            </button>
            <button type="button" class="tv-row" :disabled="!!srcClearing" @click="confirmClearSrc()">
              <span class="tv-row-main">
                <span class="tv-row-label danger-text">清空全部片源缓存</span>
                <span class="tv-row-desc">清理后再次访问会重新请求源站。</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcClearing === 'all' ? '清理中…' : '执行' }}</span></span>
            </button>
            <template v-if="srcStats && srcStats.kinds.length">
              <button
                v-for="k in srcStats.kinds"
                :key="k.kind"
                type="button"
                class="tv-row"
                :disabled="!!srcClearing"
                @click="confirmClearSrc(k.kind)"
              >
                <span class="tv-row-main">
                  <span class="tv-row-label">清理「{{ SRC_KIND_LABELS[k.kind] ?? k.kind }}」</span>
                  <span class="tv-row-desc">{{ k.entries }} 条 · {{ fmtBytes(k.bytes) }} · 命中 {{ k.hits }} / 未命中 {{ k.misses }}</span>
                </span>
                <span class="tv-row-ctl"><span class="tv-row-val">{{ srcClearing === k.kind ? '清理中…' : '清理' }}</span></span>
              </button>
            </template>
          </div>

          <div v-if="srcPolicy" class="tv-group">
            <div class="tv-group-head">
              <h3>片源缓存策略</h3>
              <p>修改后自动保存（下一次请求生效）</p>
            </div>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="openSrcNumChoice('搜索 TTL', 'ttlSearchMin', [5, 10, 20, 30, 60, 120, 360, 720, 1440], '分钟')">
              <span class="tv-row-main"><span class="tv-row-label">搜索 TTL</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcPolicy.ttlSearchMin }} 分钟</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="openSrcNumChoice('分类 TTL', 'ttlCategoryMin', [2, 5, 10, 30, 60, 120, 360, 1440], '分钟')">
              <span class="tv-row-main"><span class="tv-row-label">分类 TTL</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcPolicy.ttlCategoryMin }} 分钟</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="openSrcNumChoice('详情 TTL', 'ttlDetailMin', [10, 30, 60, 180, 360, 720, 1440, 2880, 10080], '分钟')">
              <span class="tv-row-main"><span class="tv-row-label">详情 TTL</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcPolicy.ttlDetailMin }} 分钟</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="openSrcNumChoice('解析直链 TTL', 'ttlParseMin', [2, 5, 10, 15, 30, 60, 120, 360, 1440], '分钟')">
              <span class="tv-row-main"><span class="tv-row-label">解析直链 TTL</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcPolicy.ttlParseMin }} 分钟</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="openSrcNumChoice('TMDB TTL', 'ttlTmdbHours', [6, 12, 24, 48, 72, 168, 336, 720], '小时')">
              <span class="tv-row-main"><span class="tv-row-label">TMDB TTL</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcPolicy.ttlTmdbHours }} 小时</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="openSrcNumChoice('海报 TTL', 'ttlPosterDays', [1, 3, 7, 14, 30, 90, 365, 3650], '天')">
              <span class="tv-row-main"><span class="tv-row-label">海报 TTL</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcPolicy.ttlPosterDays }} 天</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="openSrcNumChoice('缓存容量上限', 'capacityMb', [16, 32, 64, 128, 256, 512, 1024, 2048, 4096], 'MB')">
              <span class="tv-row-main"><span class="tv-row-label">容量上限</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ srcPolicy.capacityMb }} MB</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="srcSaving" @click="toggleOfflineFallback">
              <span class="tv-row-main">
                <span class="tv-row-label">源站不可用时回退旧数据</span>
                <span class="tv-row-desc">过期数据保留 7 天供回退。</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: srcPolicy.offlineFallback }"><i></i></span>
                <span class="tv-row-val">{{ srcPolicy.offlineFallback ? '开启' : '关闭' }}</span>
              </span>
            </button>
          </div>
        </template>

        <!-- ===== 软件更新 ===== -->
        <template v-else-if="activeCat === 'update'">
          <div class="tv-group">
            <div class="tv-group-head">
              <h3>版本与升级</h3>
              <p>{{ updatePhaseText }}</p>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">当前版本</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val mono">{{ formatVersion(upd.st.currentVersion) }} · {{ upd.formLabel }}</span></span>
            </div>
            <div v-if="upd.st.latest" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">最新版本</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val mono">{{ formatVersion(upd.st.latest.tag) }} · {{ fmtDate(upd.st.latest.publishedAt) }}</span></span>
            </div>
            <div v-if="upd.st.channel" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">更新通道</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val mono">{{ upd.st.channel }}</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-label">更新状态</span>
                <span class="tv-row-desc" :class="{ 'bad-text': upd.st.phase === 'error' }">{{ updatePhaseText }}</span>
                <span v-if="upd.st.error" class="tv-row-desc bad-text">{{ upd.st.error }}</span>
              </span>
            </div>
            <div v-if="['downloading', 'paused'].includes(upd.st.phase) && upd.st.progress" class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-label">下载进度</span>
                <span class="tv-row-desc mono">{{ updateProgressText }}</span>
              </span>
            </div>
            <button
              type="button"
              class="tv-row"
              :disabled="['checking', 'applying', 'restart-required', 'paused'].includes(upd.st.phase) || upd.downloading"
              @click="checkUpdate"
            >
              <span class="tv-row-main"><span class="tv-row-label">{{ upd.st.phase === 'checking' ? '检查中…' : '检查更新' }}</span><span class="tv-row-desc">从更新源检查是否有新版本</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button v-if="upd.st.phase === 'available'" type="button" class="tv-row" @click="upd.download()">
              <span class="tv-row-main"><span class="tv-row-label">下载升级包</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button v-if="upd.st.phase === 'downloading'" type="button" class="tv-row" @click="upd.pause()">
              <span class="tv-row-main"><span class="tv-row-label">暂停下载</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button v-if="upd.st.phase === 'paused'" type="button" class="tv-row" @click="upd.download()">
              <span class="tv-row-main"><span class="tv-row-label">继续下载</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button v-if="upd.st.phase === 'downloaded'" type="button" class="tv-row" @click="upd.install()">
              <span class="tv-row-main"><span class="tv-row-label">一键升级到 {{ formatVersion(upd.st.pkg?.tag) }}</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button v-if="upd.st.phase === 'restart-required'" type="button" class="tv-row" @click="upd.install()">
              <span class="tv-row-main"><span class="tv-row-label">立即重启</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button
              v-if="upd.st.needPermission"
              type="button"
              class="tv-row"
              @click="upd.openPermission()"
            >
              <span class="tv-row-main"><span class="tv-row-label">去开启权限</span><span class="tv-row-desc">允许安装未知应用 / 存储权限后返回重新安装</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">打开</span></span>
            </button>
            <button
              v-if="upd.st.phase === 'error' && !upd.st.needPermission"
              type="button"
              class="tv-row"
              @click="upd.st.pkg ? upd.install() : upd.st.error.includes('下载') ? upd.download() : checkUpdate()"
            >
              <span class="tv-row-main"><span class="tv-row-label">{{ upd.st.pkg ? '重试安装' : '重试' }}</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button v-if="upd.st.latest?.notes && ['available', 'paused', 'downloaded', 'restart-required'].includes(upd.st.phase)" type="button" class="tv-row" @click="openUpdateNotes">
              <span class="tv-row-main"><span class="tv-row-label">查看更新说明</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">查看</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button v-if="upd.st.pkg" type="button" class="tv-row" @click="upd.openDir()">
              <span class="tv-row-main"><span class="tv-row-label">打开缓存目录</span><span class="tv-row-desc">{{ upd.st.pkg.name }}<template v-if="upd.st.pkg.shaVerified">（SHA256 已校验）</template></span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button v-if="upd.st.backupAvailable" type="button" class="tv-row" :disabled="['applying', 'restart-required'].includes(upd.st.phase)" @click="doRestoreBackup">
              <span class="tv-row-main"><span class="tv-row-label danger-text">还原上一版</span><span class="tv-row-desc">用上一版程序替换当前版本，用户数据不受影响。</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>自动检查</h3>
            </div>
            <button type="button" class="tv-row" @click="openUpdToggle('enabled', '启动与定期自动检查')">
              <span class="tv-row-main"><span class="tv-row-label">启动与定期自动检查</span></span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: upd.st.config.enabled }"><i></i></span>
                <span class="tv-row-val">{{ upd.st.config.enabled ? '开启' : '关闭' }}</span>
              </span>
            </button>
            <button type="button" class="tv-row" @click="openUpdToggle('autoDownload', '发现新版后自动下载升级包')">
              <span class="tv-row-main"><span class="tv-row-label">发现新版后自动下载升级包</span></span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: upd.st.config.autoDownload }"><i></i></span>
                <span class="tv-row-val">{{ upd.st.config.autoDownload ? '开启' : '关闭' }}</span>
              </span>
            </button>
            <button type="button" class="tv-row" @click="openUpdIntervalChoice">
              <span class="tv-row-main"><span class="tv-row-label">检查间隔</span></span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ updIntervalLabel }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>更新源与通道</h3>
              <p>更新源为 GitHub Releases；下载前实测各通道速度，优先使用最快且支持断点续传的通道，断流自动续传并退避重试</p>
            </div>
            <button type="button" class="tv-row" @click="editUpdateRepo">
              <span class="tv-row-main">
                <span class="tv-row-label">更新源仓库</span>
                <span class="tv-row-desc mono">{{ upd.st.config.repo || '（默认仓库）' }}</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">修改</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" @click="editUpdateExtra">
              <span class="tv-row-main">
                <span class="tv-row-label">自定义镜像前缀</span>
                <span class="tv-row-desc">已配置 {{ upd.st.config.extraChannels?.length ?? 0 }} 个（留空只用内置通道）</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">修改</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="upd.probing" @click="testUpdateChannels">
              <span class="tv-row-main"><span class="tv-row-label">测试通道</span><span class="tv-row-desc">探测下载通道的可用性、速度与断点续传支持</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ upd.probing ? '探测中…' : '执行' }}</span></span>
            </button>
            <template v-if="upd.probes.length">
              <div v-for="p in upd.probes" :key="p.id" class="tv-row is-info">
                <span class="tv-row-main">
                  <span class="tv-row-label">{{ p.id }}</span>
                  <span class="tv-row-desc mono">{{ p.prefix || '（直连）' }}</span>
                </span>
                <span class="tv-row-ctl">
                  <span class="tv-row-val mono" :class="p.ok ? 'ok' : 'bad-text'">{{ p.ok ? `${Math.round((p.speed ?? 0) / 1024)}KB/s · ${p.range ? '可续传' : '不可续传'}` : p.error ?? '不可用' }}</span>
                </span>
              </div>
            </template>
            <button type="button" class="tv-row" @click="openVersionHistory">
              <span class="tv-row-main">
                <span class="tv-row-label">版本记录（近 5 期）</span>
                <span class="tv-row-desc">查看最近 5 个版本的调整内容，也可下载旧版本回退</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">查看</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
          </div>
        </template>

        <!-- ===== 设备与互联 ===== -->
        <template v-else-if="activeCat === 'devices'">
          <div v-if="primaryPc" class="tv-group">
            <div class="tv-group-head">
              <h3>已关联电脑</h3>
              <p>{{ primaryPc.name }} · {{ primaryPc.online ? '在线' : '离线' }}</p>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-label">{{ primaryPc.name }}</span>
                <span class="tv-row-desc">{{ primaryPc.platform }} · {{ primaryPc.address || primaryPc.id }}</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val" :class="{ ok: primaryPc.online }">{{ primaryPc.online ? '在线' : '离线' }}</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">同步状态</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">最近同步 {{ syncAgoText(lanStatus?.sync.lastSyncAt) }} · 待同步 {{ lanStatus?.sync.pending ?? 0 }} 条</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-label">加速统计</span><span class="tv-row-desc">命中 {{ lanCache.hits }} 次 · 未命中 {{ lanCache.misses }} 次 · 节省 {{ fmtBytes(lanCache.bytesSaved) }}</span></span>
            </div>
            <button type="button" class="tv-row" @click="onLanSyncNow">
              <span class="tv-row-main"><span class="tv-row-label">立即同步</span><span class="tv-row-desc">立即与电脑对齐观看记录</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button type="button" class="tv-row" @click="onLanToggle('autoSync', '自动同步观看记录')">
              <span class="tv-row-main"><span class="tv-row-label">自动同步观看记录</span><span class="tv-row-desc">电脑看到一半，电视打开历史可直接续播；电视进度也会自动回传。</span></span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: lanCfg?.autoSync }"><i></i></span>
                <span class="tv-row-val">{{ lanCfg?.autoSync ? '开启' : '关闭' }}</span>
              </span>
            </button>
            <button type="button" class="tv-row" @click="onLanToggle('autoCacheAccel', '使用电脑缓存加速播放')">
              <span class="tv-row-main"><span class="tv-row-label">使用电脑缓存加速播放</span><span class="tv-row-desc">播放优先从电脑已缓存或正在预缓存的分片取数据；电脑离线或未命中时自动回退本机源站。</span></span>
              <span class="tv-row-ctl">
                <span class="tv-switch" :class="{ on: lanCfg?.autoCacheAccel }"><i></i></span>
                <span class="tv-row-val">{{ lanCfg?.autoCacheAccel ? '开启' : '关闭' }}</span>
              </span>
            </button>
            <button type="button" class="tv-row" @click="confirmRemovePeer(primaryPc)">
              <span class="tv-row-main"><span class="tv-row-label danger-text">解除关联</span><span class="tv-row-desc">解除后需要重新输入配对码。</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <div v-if="lanStatus?.sync.error" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc bad-text">{{ lanStatus.sync.error }}</span></span>
            </div>
            <template v-if="pcPeers.length > 1">
              <button v-for="p in pcPeers.slice(1)" :key="p.id" type="button" class="tv-row" @click="confirmRemovePeer(p)">
                <span class="tv-row-main"><span class="tv-row-label">{{ p.name }}</span><span class="tv-row-desc">{{ p.platform }} · {{ p.online ? '在线' : fmtAgo(p.lastSeenAt) }}</span></span>
                <span class="tv-row-ctl"><span class="tv-row-val">解除</span></span>
              </button>
            </template>
          </div>
          <div v-else class="tv-group">
            <div class="tv-group-head">
              <h3>尚未关联电脑</h3>
              <p>同一 Wi-Fi 下关联电脑后，观看记录自动同步，播放优先使用电脑预缓存</p>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-desc">在电脑端打开「设置 → 设备与互联」，开启本机互联并显示 6 位配对码；电视与电脑连上同一个 Wi-Fi 后，在下方发现设备并输入配对码即可。</span>
              </span>
            </div>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>发现并关联电脑</h3>
              <p>扫描同一局域网内已开启本机互联的电脑</p>
            </div>
            <button type="button" class="tv-row" :disabled="lan.discovering" @click="onLanDiscover">
              <span class="tv-row-main"><span class="tv-row-label">扫描局域网</span><span class="tv-row-desc">只发现一台时会自动填入地址并弹出配对表单</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ lan.discovering ? '正在搜索…' : '执行' }}</span></span>
            </button>
            <button v-for="h in discoveredHosts" :key="h.hostId" type="button" class="tv-row" @click="pickHostAndPair(h)">
              <span class="tv-row-main">
                <span class="tv-row-label">{{ h.name }}<span v-if="isHostPicked(h)" class="tv-inline-tag">已选</span></span>
                <span class="tv-row-desc">{{ h.platform }} · {{ h.address || h.hostId }}</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">配对</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="lan.busy === 'pair'" @click="openPairForm">
              <span class="tv-row-main"><span class="tv-row-label">手动输入地址与配对码</span><span class="tv-row-desc">未发现设备时手动填写电脑 IP、端口与 6 位配对码</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ lan.busy === 'pair' ? '发送中…' : '打开' }}</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <div v-if="lan.clientPending" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc">配对请求已发送到 {{ lan.clientPending.host }}，请在电脑端点击「允许关联」…</span></span>
            </div>
            <div v-if="lanStatus?.sync.pairingError || lan.error" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc bad-text">{{ lanStatus?.sync.pairingError || lan.error }}</span></span>
            </div>
          </div>
        </template>

        <!-- ===== 内容源 ===== -->
        <template v-else-if="activeCat === 'sources'">
          <div class="tv-group">
            <div class="tv-group-head">
              <h3>发现源站（CMS 采集站）</h3>
              <p>首页在线搜索与分类浏览使用的采集站；预设库内置 {{ catalog.presetInstalled }}/{{ catalog.presetTotal }} 个实测可用源站</p>
            </div>
            <button type="button" class="tv-row" :disabled="syncBusy || catalog.presetsLoading" @click="onSyncPresets">
              <span class="tv-row-main"><span class="tv-row-label">同步预设库</span><span class="tv-row-desc">补入缺失的预设源站</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ syncBusy ? '同步中…' : '执行' }}</span></span>
            </button>
            <button type="button" class="tv-row" :disabled="probeBusy || !catalog.sources.length" @click="onProbeAll">
              <span class="tv-row-main"><span class="tv-row-label">全部测速</span><span class="tv-row-desc">逐个探测当前启用的源站</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ probeBusy ? '测速中…' : '执行' }}</span></span>
            </button>
            <button type="button" class="tv-row" @click="openImportTextForm">
              <span class="tv-row-main"><span class="tv-row-label">批量导入源清单</span><span class="tv-row-desc">粘贴清单或 LibreTV / MoonTV 订阅 JSON</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">打开</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" @click="openImportUrlForm">
              <span class="tv-row-main"><span class="tv-row-label">从订阅地址导入</span><span class="tv-row-desc">拉取订阅地址后解析导入</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">打开</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" @click="openAddSourceForm">
              <span class="tv-row-main"><span class="tv-row-label">添加源站</span><span class="tv-row-desc">填写名称与 API 地址，添加前自动探测</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">打开</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <div v-if="catalog.deadIds.length" class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-label">巡检发现 {{ catalog.deadIds.length }} 个失效源站</span>
                <span class="tv-row-desc">{{ catalog.deadNames.slice(0, 4).join('、') }}{{ catalog.deadNames.length > 4 ? '…' : '' }}，留着会拖慢聚合搜索</span>
              </span>
            </div>
            <button v-if="catalog.deadIds.length" type="button" class="tv-row" :disabled="catalog.disablingDead" @click="onDisableDead">
              <span class="tv-row-main"><span class="tv-row-label danger-text">一键停用失效源站</span><span class="tv-row-desc">可在源站列表中重新启用</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ catalog.disablingDead ? '停用中…' : '执行' }}</span></span>
            </button>
            <button v-if="catalog.deadIds.length" type="button" class="tv-row" @click="catalog.dismissDead()">
              <span class="tv-row-main"><span class="tv-row-label">忽略本次失效提示</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <div v-if="catalog.lastImportSummary" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc">{{ catalog.lastImportSummary }}</span></span>
            </div>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>源站列表（{{ catalog.sources.length }}）</h3>
              <p>选中一个源站后按 OK 进行启用/停用、测速或删除</p>
            </div>
            <button
              v-for="s in catalog.sources"
              :key="s.id"
              type="button"
              class="tv-row"
              @click="openSourceActions(s)"
            >
              <span class="tv-row-main">
                <span class="tv-row-label">
                  {{ s.name }}
                  <span v-if="s.builtin" class="tv-inline-tag">内置</span>
                  <span v-if="!s.enabled" class="tv-inline-tag is-off">已停用</span>
                </span>
                <span class="tv-row-desc mono">视频 {{ s.videoCount != null ? s.videoCount.toLocaleString() : '—' }} · {{ s.api }}</span>
              </span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">延迟 {{ s.latencyMs != null ? `${s.latencyMs}ms` : '—' }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <div v-if="!catalog.sources.length" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc">暂无源站（内核在线后载入）</span></span>
            </div>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>评分与字幕</h3>
              <p>可选增强能力，不配置时自动降级</p>
            </div>
            <button type="button" class="tv-row" @click="editTmdbKey">
              <span class="tv-row-main">
                <span class="tv-row-label">TMDB 评分</span>
                <span class="tv-row-desc">填 TMDB API Key 后，热榜与详情会带 TMDB 评分、人气。</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ catalog.tmdbKey ? '已配置' : '未配置' }}</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" @click="editSubtitleKey">
              <span class="tv-row-main">
                <span class="tv-row-label">字幕自动下载</span>
                <span class="tv-row-desc">填 OpenSubtitles API Key 后，播放页可按片名搜索并下载外挂字幕。</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ store.subtitleKey ? '已配置' : '未配置' }}</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
          </div>
        </template>

        <!-- ===== 弹幕 ===== -->
        <template v-else-if="activeCat === 'danmaku'">
          <div class="tv-group">
            <div class="tv-group-head">
              <h3>弹幕显示</h3>
              <p>开关按 OK 切换；滑块按左右键调节</p>
            </div>
            <button type="button" class="tv-row" @click="toggleDmBool('enabled', '弹幕')">
              <span class="tv-row-main"><span class="tv-row-label">启用弹幕</span><span class="tv-row-desc">关闭后不加载也不显示弹幕。</span></span>
              <span class="tv-row-ctl"><span class="tv-switch" :class="{ on: dm.settings.enabled }"><i></i></span><span class="tv-row-val">{{ dm.settings.enabled ? '开启' : '关闭' }}</span></span>
            </button>
            <button type="button" class="tv-row" @click="toggleDmBool('showSendBar', '显示发送栏')">
              <span class="tv-row-main"><span class="tv-row-label">显示发送栏</span></span>
              <span class="tv-row-ctl"><span class="tv-switch" :class="{ on: dm.settings.showSendBar }"><i></i></span><span class="tv-row-val">{{ dm.settings.showSendBar ? '开启' : '关闭' }}</span></span>
            </button>
            <button type="button" class="tv-row" @click="toggleDmBool('autoScale', '时间轴自动贴合')">
              <span class="tv-row-main"><span class="tv-row-label">时间轴自动贴合</span><span class="tv-row-desc">换片源时按比例缩放弹幕时间。</span></span>
              <span class="tv-row-ctl"><span class="tv-switch" :class="{ on: dm.settings.autoScale }"><i></i></span><span class="tv-row-val">{{ dm.settings.autoScale ? '开启' : '关闭' }}</span></span>
            </button>
            <button type="button" class="tv-row" @click="toggleDmBool('fxOverlay', '高级特效弹幕')">
              <span class="tv-row-main"><span class="tv-row-label">高级特效弹幕</span><span class="tv-row-desc">发光 / 渐变 / 图片弹幕。</span></span>
              <span class="tv-row-ctl"><span class="tv-switch" :class="{ on: dm.settings.fxOverlay }"><i></i></span><span class="tv-row-val">{{ dm.settings.fxOverlay ? '开启' : '关闭' }}</span></span>
            </button>
            <div class="tv-row is-slider">
              <span class="tv-row-main"><span class="tv-row-label">不透明度</span><span class="tv-row-desc">左右键调节</span></span>
              <span class="tv-row-ctl tv-slider-ctl">
                <span class="tv-row-val mono">{{ Math.round(dm.settings.opacity * 100) }}%</span>
                <input type="range" min="0.1" max="1" step="0.05" :value="dm.settings.opacity" aria-label="弹幕不透明度" @change="onDmNum('opacity', $event)" />
              </span>
            </div>
            <div class="tv-row is-slider">
              <span class="tv-row-main"><span class="tv-row-label">字号</span><span class="tv-row-desc">左右键调节</span></span>
              <span class="tv-row-ctl tv-slider-ctl">
                <span class="tv-row-val mono">{{ dm.settings.fontScale.toFixed(2) }}×</span>
                <input type="range" min="0.6" max="1.8" step="0.05" :value="dm.settings.fontScale" aria-label="弹幕字号" @change="onDmNum('fontScale', $event)" />
              </span>
            </div>
            <div class="tv-row is-slider">
              <span class="tv-row-main"><span class="tv-row-label">滚动时长</span><span class="tv-row-desc">左右键调节</span></span>
              <span class="tv-row-ctl tv-slider-ctl">
                <span class="tv-row-val mono">{{ (8 * dm.settings.speed).toFixed(1) }}s</span>
                <input type="range" min="0.5" max="1.5" step="0.05" :value="dm.settings.speed" aria-label="弹幕滚动时长" @change="onDmNum('speed', $event)" />
              </span>
            </div>
            <div class="tv-row is-slider">
              <span class="tv-row-main"><span class="tv-row-label">同屏密度</span><span class="tv-row-desc">左右键调节</span></span>
              <span class="tv-row-ctl tv-slider-ctl">
                <span class="tv-row-val mono">{{ Math.round(dm.settings.density * 100) }}%</span>
                <input type="range" min="0.1" max="1" step="0.05" :value="dm.settings.density" aria-label="弹幕同屏密度" @change="onDmNum('density', $event)" />
              </span>
            </div>
            <button type="button" class="tv-row" @click="toggleDmBool('blockScroll', '屏蔽滚动弹幕')">
              <span class="tv-row-main"><span class="tv-row-label">屏蔽滚动弹幕</span></span>
              <span class="tv-row-ctl"><span class="tv-switch" :class="{ on: dm.settings.blockScroll }"><i></i></span><span class="tv-row-val">{{ dm.settings.blockScroll ? '已屏蔽' : '显示' }}</span></span>
            </button>
            <button type="button" class="tv-row" @click="toggleDmBool('blockTop', '屏蔽顶部弹幕')">
              <span class="tv-row-main"><span class="tv-row-label">屏蔽顶部弹幕</span></span>
              <span class="tv-row-ctl"><span class="tv-switch" :class="{ on: dm.settings.blockTop }"><i></i></span><span class="tv-row-val">{{ dm.settings.blockTop ? '已屏蔽' : '显示' }}</span></span>
            </button>
            <button type="button" class="tv-row" @click="toggleDmBool('blockBottom', '屏蔽底部弹幕')">
              <span class="tv-row-main"><span class="tv-row-label">屏蔽底部弹幕</span></span>
              <span class="tv-row-ctl"><span class="tv-switch" :class="{ on: dm.settings.blockBottom }"><i></i></span><span class="tv-row-val">{{ dm.settings.blockBottom ? '已屏蔽' : '显示' }}</span></span>
            </button>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>弹幕源与凭据</h3>
              <p>{{ dm.hasCredentials ? `已配置 ${dm.appIdMasked}` : '未配置凭据，仍可发送本地弹幕' }}</p>
            </div>
            <button type="button" class="tv-row" @click="openDmProviderChoice">
              <span class="tv-row-main"><span class="tv-row-label">弹幕来源</span><span class="tv-row-desc">选择在线弹幕库或仅本地弹幕</span></span>
              <span class="tv-row-ctl">
                <span class="tv-row-val">{{ dmProviderLabel }}</span>
                <svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
              </span>
            </button>
            <button type="button" class="tv-row" :disabled="dmBusy" @click="editDmCredentials">
              <span class="tv-row-main"><span class="tv-row-label">配置弹弹play 凭据</span><span class="tv-row-desc">填写 AppId 与 AppSecret，保存后自动测试</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">打开</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
            <button type="button" class="tv-row" :disabled="dmBusy" @click="testDmCredentials">
              <span class="tv-row-main"><span class="tv-row-label">仅测试凭据</span><span class="tv-row-desc">不修改已保存的凭据，只测试是否可用</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ dmBusy ? '测试中…' : '执行' }}</span></span>
            </button>
            <button type="button" class="tv-row" :disabled="dmBusy || !dm.hasCredentials" @click="confirmClearDmCredentials">
              <span class="tv-row-main"><span class="tv-row-label danger-text">清除凭据</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <div v-if="dmTestMsg" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc" :class="dmTestOk === false ? 'bad-text' : dmTestOk ? 'ok' : ''">{{ dmTestMsg }}</span></span>
            </div>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>屏蔽词</h3>
              <p>当前 {{ dm.settings.blockedWords?.length ?? 0 }} 个生效</p>
            </div>
            <button type="button" class="tv-row" @click="editBlockedWords">
              <span class="tv-row-main">
                <span class="tv-row-label">编辑屏蔽词</span>
                <span class="tv-row-desc">每行一个关键词，命中（大小写不敏感）的弹幕将不显示。</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">打开</span><svg class="tv-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg></span>
            </button>
          </div>

          <div class="tv-group">
            <div class="tv-group-head">
              <h3>弹幕缓存</h3>
              <p>已缓存 {{ dm.channels.length }} 个频道；选中后按 OK 可删除</p>
            </div>
            <button
              v-for="c in dm.channels"
              :key="c.id"
              type="button"
              class="tv-row"
              @click="confirmRemoveChannel(c.id, `${c.title} ${c.episode ?? ''}`)"
            >
              <span class="tv-row-main">
                <span class="tv-row-label">{{ c.title }} {{ c.episode ?? '' }}</span>
                <span class="tv-row-desc">{{ c.provider }} · {{ c.itemCount }} 条</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">删除</span></span>
            </button>
            <div v-if="!dm.channels.length" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc">还没有缓存的弹幕；播放剧集后会自动匹配并缓存。</span></span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-label">弹幕字幕临时文件</span>
                <span class="tv-row-desc">{{ dm.assCache.files }} 个 · {{ assCacheSize }}</span>
              </span>
            </div>
            <button type="button" class="tv-row" :disabled="dmAssBusy || dm.assCache.files === 0" @click="onCleanAssCache">
              <span class="tv-row-main"><span class="tv-row-label">清理弹幕字幕临时文件</span><span class="tv-row-desc">已按「保留最新 60 个 + 7 天」自动清理</span></span>
              <span class="tv-row-ctl"><span class="tv-row-val">{{ dmAssBusy ? '清理中…' : '立即清理' }}</span></span>
            </button>
            <div v-if="dmAssMsg" class="tv-row is-info">
              <span class="tv-row-main"><span class="tv-row-desc" :class="dmAssOk ? 'ok' : 'bad-text'">{{ dmAssMsg }}</span></span>
            </div>
          </div>
        </template>

        <!-- ===== 关于 ===== -->
        <template v-else-if="activeCat === 'about'">
          <div class="tv-group">
            <div class="tv-group-head">
              <h3>聚影播放器</h3>
              <p>版本信息与诊断日志</p>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-label">版本</span>
                <span class="tv-row-desc">v{{ upd.st.currentVersion || '0.1' }} · {{ upd.formLabel }}</span>
              </span>
            </div>
            <div class="tv-row is-info">
              <span class="tv-row-main">
                <span class="tv-row-desc">Android 端多源视频播放器 —— 进程内内核 + Media3 ExoPlayer（hls.js 兜底）。本地 HTTP 代理是下载与播放的唯一边界。</span>
              </span>
            </div>
            <button type="button" class="tv-row" @click="openLogDir">
              <span class="tv-row-main">
                <span class="tv-row-label">打开日志目录</span>
                <span class="tv-row-desc">播放失败现场（内核 stderr + 界面报错）会写在同一份日志里{{ diagPath ? `：${diagPath}` : '' }}</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">执行</span></span>
            </button>
            <button type="button" class="tv-row" @click="upd.openProject()">
              <span class="tv-row-main">
                <span class="tv-row-label">前往项目主页</span>
                <span class="tv-row-desc mono">{{ upd.projectUrl }}</span>
              </span>
              <span class="tv-row-ctl"><span class="tv-row-val">打开</span></span>
            </button>
          </div>
        </template>
      </section>
    </div>

    <!-- 选择弹层 -->
    <div v-if="choice" class="tv-mask" @click.self="closeChoice">
      <div class="tv-dialog" role="dialog" aria-modal="true" :aria-label="choice.title">
        <h3>{{ choice.title }}</h3>
        <p v-if="choice.desc" class="tv-dialog-desc">{{ choice.desc }}</p>
        <p class="tv-dialog-tip">方向键选择 · OK 确认 · 返回键取消</p>
        <div class="tv-choice-list">
          <button
            v-for="opt in choice.options"
            :key="String(opt.value)"
            type="button"
            class="tv-choice"
            :class="{ active: opt.value === choice.value, danger: opt.danger }"
            :data-tv-autofocus="opt.value === choice.value ? '1' : undefined"
            @click="pickChoice(opt.value)"
          >
            <span class="tv-choice-copy">
              <b>{{ opt.label }}</b>
              <small v-if="opt.desc">{{ opt.desc }}</small>
            </span>
            <svg v-if="opt.value === choice.value" class="tv-check" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 4.5 4.5L19 7" /></svg>
          </button>
        </div>
      </div>
    </div>

    <!-- 表单弹层 -->
    <div v-if="formDlg" class="tv-mask" @click.self="closeForm">
      <div class="tv-dialog is-wide" role="dialog" aria-modal="true" :aria-label="formDlg.title">
        <h3>{{ formDlg.title }}</h3>
        <p v-if="formDlg.desc" class="tv-dialog-desc">{{ formDlg.desc }}</p>
        <p class="tv-dialog-tip">按 OK 唤起输入法 · 方向键下移选择按钮 · 返回键取消</p>
        <div class="tv-form">
          <label v-for="f in formDlg.fields" :key="f.key" class="tv-field">
            <span>{{ f.label }}</span>
            <textarea
              v-if="f.type === 'textarea'"
              v-model="f.value"
              rows="4"
              spellcheck="false"
              :placeholder="f.placeholder"
              :data-tv-autofocus="formDlg.autofocus === f.key ? '1' : undefined"
            ></textarea>
            <input
              v-else
              v-model="f.value"
              :type="f.type === 'password' ? 'password' : f.type === 'number' ? 'number' : 'text'"
              :inputmode="f.inputmode"
              :maxlength="f.maxlength"
              :placeholder="f.placeholder"
              spellcheck="false"
              autocomplete="off"
              :data-tv-autofocus="formDlg.autofocus === f.key ? '1' : undefined"
            />
          </label>
        </div>
        <div class="tv-dialog-actions">
          <button type="button" class="tv-btn" @click="closeForm">取消</button>
          <button type="button" class="tv-btn primary" @click="submitForm">{{ formDlg.submitLabel || '保存' }}</button>
        </div>
      </div>
    </div>

    <!-- 更新说明 / 版本记录 -->
    <div v-if="panelDlg" class="tv-mask" @click.self="panelDlg = null">
      <div class="tv-dialog is-wide" role="dialog" aria-modal="true" :aria-label="panelDlg.title">
        <div class="tv-dialog-head">
          <h3>{{ panelDlg.title }}</h3>
          <button type="button" class="tv-btn" data-tv-autofocus="1" @click="panelDlg = null">关闭</button>
        </div>
        <div class="tv-dialog-scroll">
          <ReleaseNotes v-if="panelDlg.kind === 'notes'" :notes="panelDlg.notes" />
          <VersionHistory v-else allow-install />
        </div>
      </div>
    </div>

    <div v-if="toast" class="toast" role="status">{{ toast }}</div>
  </div>
</template>

<style scoped>
.tv-settings {
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.tv-set-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  padding: 4px 2px 0;
}
.tv-set-head h1 {
  margin: 0;
  font-size: 26px;
  font-weight: 700;
  letter-spacing: -0.02em;
  line-height: 1.2;
}
.tv-set-head p {
  margin: 5px 0 0;
  font-size: 12.5px;
  color: var(--text-faint);
}
.tv-set-status {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 8px 14px;
  border-radius: 999px;
  border: 1px solid var(--line-2);
  background: var(--panel);
  font-size: 12.5px;
  font-weight: 600;
  color: var(--text-dim);
}
.tv-set-status .dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--text-faint);
}
.tv-set-status.on {
  color: var(--ok);
  border-color: color-mix(in srgb, var(--ok) 40%, var(--line));
}
.tv-set-status.on .dot {
  background: var(--ok);
  box-shadow: 0 0 0 4px color-mix(in srgb, var(--ok) 18%, transparent);
}

.tv-set-shell {
  display: grid;
  grid-template-columns: 236px minmax(0, 1fr);
  gap: 20px;
  align-items: start;
}

.tv-set-cats {
  position: sticky;
  top: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-bottom: 8px;
  z-index: 2;
}
.tv-set-cat {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  width: 100%;
  min-height: 62px;
  padding: 11px 13px;
  border: 1px solid transparent;
  border-radius: 14px;
  background: var(--panel);
  color: var(--text);
  text-align: left;
  box-shadow: none;
  transform: none !important;
  transition: background var(--t-fast) var(--ease), border-color var(--t-fast) var(--ease);
}
.tv-set-cat:hover:not(:disabled) {
  background: var(--panel-2);
  border-color: var(--line);
}
.tv-set-cat.active {
  background: var(--accent-soft);
  border-color: var(--accent-line);
  color: var(--accent-ink);
}
.cat-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.cat-copy b {
  font-size: 15.5px;
  font-weight: 700;
  line-height: 1.25;
}
.cat-copy small {
  font-size: 11.5px;
  color: var(--text-faint);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tv-set-cat.active .cat-copy small {
  color: color-mix(in srgb, var(--accent-ink) 72%, var(--text-faint));
}
.cat-chev {
  flex: none;
  width: 16px;
  height: 16px;
  color: var(--text-faint);
}
.tv-set-cat.active .cat-chev {
  color: var(--accent-ink);
}

.tv-set-panel {
  min-width: 0;
  padding-bottom: 12px;
}
.tv-panel-head {
  padding: 2px 2px 12px;
}
.tv-panel-head h2 {
  margin: 0;
  font-size: 20px;
  font-weight: 700;
  letter-spacing: -0.01em;
}
.tv-panel-head p {
  margin: 4px 0 0;
  font-size: 12.5px;
  color: var(--text-faint);
}

.tv-group {
  margin-bottom: 16px;
  border: 1px solid var(--line);
  border-radius: 16px;
  background: var(--panel);
  overflow: hidden;
}
.tv-group-head {
  padding: 14px 18px 10px;
}
.tv-group-head h3 {
  margin: 0;
  font-size: 16px;
  font-weight: 700;
}
.tv-group-head p {
  margin: 4px 0 0;
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-faint);
}

.tv-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 18px;
  width: 100%;
  min-height: 66px;
  padding: 12px 18px;
  border: 0;
  border-top: 1px solid var(--line);
  border-radius: 0;
  background: transparent;
  color: var(--text);
  text-align: left;
  box-shadow: none;
  transform: none !important;
  transition: background var(--t-fast) var(--ease);
}
.tv-row:hover:not(:disabled) {
  background: color-mix(in srgb, var(--panel-2) 70%, transparent);
}
.tv-row:disabled {
  opacity: 0.55;
}
.tv-row.is-info {
  cursor: default;
}
.tv-row-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.tv-row-label {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 15.5px;
  font-weight: 600;
  line-height: 1.3;
}
.tv-row-desc {
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-faint);
  overflow-wrap: anywhere;
  white-space: pre-line;
}
.tv-row-ctl {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 10px;
  max-width: 52%;
}
.tv-row-val {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--text-dim);
  text-align: right;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tv-row-val.ok,
.tv-row-desc.ok {
  color: var(--ok);
}
.tv-chev {
  flex: none;
  width: 17px;
  height: 17px;
  color: var(--text-faint);
}
.tv-switch {
  position: relative;
  flex: none;
  width: 50px;
  height: 28px;
  border-radius: 999px;
  border: 1px solid var(--line-2);
  background: var(--panel-3);
  transition: background var(--t-fast) var(--ease), border-color var(--t-fast) var(--ease);
}
.tv-switch i {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 22px;
  height: 22px;
  border-radius: 50%;
  background: var(--text-faint);
  transition: transform var(--t-fast) var(--ease), background var(--t-fast) var(--ease);
}
.tv-switch.on {
  background: var(--accent);
  border-color: transparent;
}
.tv-switch.on i {
  background: #fff;
  transform: translateX(22px);
}
.tv-inline-tag {
  flex: none;
  padding: 1px 7px;
  border-radius: 999px;
  border: 1px solid var(--line-2);
  background: var(--panel-2);
  font-size: 10.5px;
  font-weight: 600;
  color: var(--text-faint);
}
.tv-inline-tag.is-off {
  color: var(--warn);
  border-color: color-mix(in srgb, var(--warn) 40%, var(--line));
}

.tv-row.is-slider {
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
}
.tv-slider-ctl {
  flex: 1 1 100%;
  flex-direction: column;
  align-items: stretch;
  gap: 4px;
  width: 100%;
  max-width: none;
}
.tv-slider-ctl input[type='range'] {
  width: 100%;
  height: 34px;
  margin: 0;
  accent-color: var(--accent);
}

.tv-mask {
  position: absolute;
  inset: 0;
  z-index: 80;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 32px;
  background: rgb(0 0 0 / 0.62);
}
.tv-dialog {
  width: min(680px, 100%);
  max-height: 100%;
  display: flex;
  flex-direction: column;
  padding: 22px 24px;
  border: 1px solid var(--line-2);
  border-radius: 20px;
  background: var(--modal-bg);
  color: var(--text);
  box-shadow: var(--shadow-3);
}
.tv-dialog.is-wide {
  width: min(900px, 100%);
}
.tv-dialog h3 {
  margin: 0;
  font-size: 20px;
  font-weight: 700;
  line-height: 1.3;
}
.tv-dialog-desc {
  margin: 8px 0 0;
  font-size: 12.5px;
  line-height: 1.55;
  color: var(--text-dim);
  white-space: pre-line;
}
.tv-dialog-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
}
.tv-dialog-scroll {
  margin-top: 14px;
  min-height: 0;
  overflow-y: auto;
  padding-right: 4px;
}
.tv-choice-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin-top: 16px;
  min-height: 0;
  overflow-y: auto;
  padding: 2px;
}
.tv-choice {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  width: 100%;
  min-height: 62px;
  padding: 11px 16px;
  border: 1px solid var(--line);
  border-radius: 14px;
  background: var(--panel);
  color: var(--text);
  text-align: left;
  box-shadow: none;
  transform: none !important;
  transition: border-color var(--t-fast) var(--ease), background var(--t-fast) var(--ease);
}
.tv-choice:hover:not(:disabled) {
  background: var(--panel-2);
  border-color: var(--line-hover);
}
.tv-choice.active {
  border-color: var(--accent);
  background: var(--accent-soft);
  color: var(--accent-ink);
}
.tv-choice.danger b {
  color: var(--danger);
}
.tv-choice-copy {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}
.tv-choice-copy b {
  font-size: 16px;
  font-weight: 600;
  line-height: 1.3;
}
.tv-choice-copy small {
  font-size: 12px;
  line-height: 1.45;
  color: var(--text-faint);
  font-weight: 400;
}
.tv-choice.active .tv-choice-copy small {
  color: color-mix(in srgb, var(--accent-ink) 70%, var(--text-faint));
}
.tv-check {
  flex: none;
  width: 22px;
  height: 22px;
  color: var(--accent-ink);
}
.tv-form {
  display: flex;
  flex-direction: column;
  gap: 14px;
  margin-top: 16px;
  min-height: 0;
  overflow-y: auto;
  padding: 2px;
}
.tv-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.tv-field > span {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-dim);
}
.tv-settings .tv-field input,
.tv-settings .tv-field textarea {
  width: 100%;
  min-height: 52px;
  padding: 10px 14px;
  border: 1px solid var(--line-2);
  border-radius: 12px;
  background: var(--panel-2);
  color: var(--text);
  font-size: 16px;
  line-height: 1.4;
  box-shadow: none;
}
.tv-settings .tv-field textarea {
  min-height: 120px;
  resize: none;
}
.tv-dialog-actions {
  display: flex;
  justify-content: flex-end;
  gap: 12px;
  margin-top: 18px;
}
.tv-btn {
  min-height: 52px;
  padding: 0 24px;
  border: 1px solid var(--line-2);
  border-radius: 12px;
  background: var(--panel-2);
  color: var(--text);
  font-size: 15px;
  font-weight: 600;
  box-shadow: none;
  transform: none !important;
}
.tv-btn.primary {
  border-color: transparent;
  background: var(--accent);
  color: #fff;
}
.tv-btn:hover:not(:disabled) {
  border-color: var(--line-hover);
}
.tv-btn.primary:hover:not(:disabled) {
  border-color: transparent;
  filter: brightness(1.08);
}
.danger-text {
  color: var(--danger);
}
.bad-text {
  color: var(--danger);
}
.ok {
  color: var(--ok);
}
.mono {
  font-variant-numeric: tabular-nums;
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}

/* 圆角容器/滚动容器内改用内描边焦点，避免被 overflow 裁掉 */
.tv-settings .tv-row.tv-focused,
.tv-settings .tv-choice.tv-focused,
.tv-settings .tv-set-cat.tv-focused,
.tv-settings .tv-btn.tv-focused,
.tv-settings .tv-field input.tv-focused,
.tv-settings .tv-field textarea.tv-focused {
  outline-offset: -3px;
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--accent) 55%, transparent);
}
</style>
