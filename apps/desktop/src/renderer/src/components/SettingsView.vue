<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { Button as AButton, Progress as AProgress } from '@arco-design/web-vue'
import type {
  CacheMode,
  DanmakuSettings,
  ExtractConfig,
  NetConfig,
  NetProxyMode,
  SrcCachePolicy,
  SrcCacheStats
} from '@polyframe/shared'
import { usePlayerStore } from '../stores/player'
import { useCatalogStore } from '../stores/catalog'
import { useDanmakuStore } from '../stores/danmaku'
import { useThemeStore } from '../stores/theme'
import { formatVersion, useUpdateStore } from '../stores/update'
import { useLanStore } from '../stores/lan'
import { useSkipStore } from '../stores/skip'
import type { LanDiscoveredHost, LanPeer } from '@polyframe/shared'
import type { UpdatePhase } from '../types'
import ReleaseNotes from './ReleaseNotes.vue'
import VersionHistory from './VersionHistory.vue'

const props = defineProps<{ initialSection?: string }>()
const isAndroid = __PLATFORM__ === 'android'
const store = usePlayerStore()
const catalog = useCatalogStore()
const dm = useDanmakuStore()
const theme = useThemeStore()
const upd = useUpdateStore()
const lan = useLanStore()
const skip = useSkipStore()
upd.init()

// ---- 片头片尾跳过（全局默认值；单剧覆盖在播放页设置） ----
function onSkipToggle(key: 'enabled' | 'auto', ev: Event): void {
  const val = (ev.target as HTMLSelectElement).value
  if (key === 'enabled') skip.saveGlobal({ enabled: val === 'on' })
  else skip.saveGlobal({ auto: val === 'auto' })
}
function onSkipSeconds(key: 'intro' | 'outro', ev: Event): void {
  const raw = Number((ev.target as HTMLInputElement).value)
  const val = Number.isFinite(raw) ? Math.min(3600, Math.max(0, Math.round(raw))) : 0
  skip.saveGlobal({ [key]: val })
}

// ---- 设置分区目录（长页面锚点导航） ----
const SECTION_NAVS = [
  { id: 'sec-appearance', label: '外观' },
  { id: 'sec-runtime', label: '运行时与存储' },
  { id: 'sec-update', label: '软件更新' },
  { id: 'sec-devices', label: '设备与互联' },
  { id: 'sec-sources', label: '内容源' },
  { id: 'sec-danmaku', label: '弹幕' },
  { id: 'sec-about', label: '关于' }
]
const pageEl = ref<HTMLElement | null>(null)
const stripEl = ref<HTMLElement | null>(null)
const activeSection = ref(SECTION_NAVS[0].id)
watch(activeSection, (id) => {
  const strip = stripEl.value
  if (!strip) return
  const chip = strip.querySelector<HTMLElement>('.m-sec-chip.active')
  if (!chip) return
  const delta = chip.getBoundingClientRect().left - strip.getBoundingClientRect().left
  strip.scrollBy({ left: delta - 32, behavior: 'smooth' })
})
/** 全应用唯一的滚动容器在 App.vue（.content），页面自身不滚动 */
let scrollHost: HTMLElement | Window = window

function trackSection(): void {
  const root = pageEl.value
  if (!root) return
  let current = SECTION_NAVS[0].id
  for (const nav of SECTION_NAVS) {
    const el = root.querySelector<HTMLElement>(`#${nav.id}`)
    if (!el) continue
    // 阈值取两倍行高：标题刚滚到顶部附近就算当前分区，不必等它完全贴边
    if (el.getBoundingClientRect().top <= 96) current = nav.id
  }
  activeSection.value = current
}

function goSection(id: string): void {
  activeSection.value = id
  pageEl.value
    ?.querySelector<HTMLElement>(`#${id}`)
    ?.scrollIntoView({ behavior: 'smooth', block: 'start' })
}

function jumpToInitialSection(): void {
  const id = props.initialSection
  if (!id) return
  window.setTimeout(() => goSection(id), 80)
}

onMounted(() => {
  const host = pageEl.value?.closest('.content')
  scrollHost = host instanceof HTMLElement ? host : window
  scrollHost.addEventListener('scroll', trackSection, { passive: true })
  trackSection()
  jumpToInitialSection()
})

onBeforeUnmount(() => {
  scrollHost.removeEventListener('scroll', trackSection)
})

watch(
  () => props.initialSection,
  (id) => {
    if (id) jumpToInitialSection()
  }
)

// ---- P50 软件更新 ----
const repoDraft = ref('')
const extraDraft = ref('')
const historyOpen = ref(false)

watch(
  () => upd.st.config.repo,
  (v) => {
    if (repoDraft.value !== v) repoDraft.value = v
  },
  { immediate: true }
)
watch(
  () => upd.st.config.extraChannels,
  (list) => {
    const text = (list ?? []).join('\n')
    if (extraDraft.value !== text) extraDraft.value = text
  },
  { immediate: true }
)

function onSaveUpdateSource(): void {
  const repo = repoDraft.value.trim()
  const extraChannels = extraDraft.value
    .split('\n')
    .map((s) => s.trim())
    .filter(Boolean)
  void upd
    .setConfig({ repo, extraChannels })
    .then(() => notify('更新源已保存'))
    .catch((e) => notify((e as Error).message))
}

function onUpdBool(key: 'enabled' | 'autoDownload', ev: Event): void {
  const input = ev.target as HTMLInputElement
  void upd.setConfig({ [key]: input.checked }).catch((error: Error) => {
    input.checked = upd.st.config[key]
    notify(error.message)
  })
}

function onUpdInterval(ev: Event): void {
  const select = ev.target as HTMLSelectElement
  void upd.setConfig({ intervalHours: Number(select.value) }).catch((error: Error) => {
    select.value = String(upd.st.config.intervalHours)
    notify(error.message)
  })
}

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

function onOpenHistory(): void {
  historyOpen.value = !historyOpen.value
}

async function onTestChannels(): Promise<void> {
  try {
    await upd.testChannels()
  } catch (e) {
    notify((e as Error).message)
  }
}

// ---- P11 弹幕设置 ----
const dmAppId = ref('')
const dmSecret = ref('')
const dmBusy = ref(false)
const dmTestMsg = ref('')
const dmTestOk = ref<boolean | null>(null)

/** 数值滑块：只在 change（松手）时落库，避免拖动过程中几十次 RPC */
function onDmNum(key: keyof DanmakuSettings, ev: Event): void {
  const v = Number((ev.target as HTMLInputElement).value)
  if (Number.isFinite(v)) void dm.saveSettings({ [key]: v } as Partial<DanmakuSettings>)
}

function onDmBool(key: keyof DanmakuSettings, ev: Event): void {
  const v = (ev.target as HTMLInputElement).checked
  void dm.saveSettings({ [key]: v } as Partial<DanmakuSettings>)
}

function onDmProvider(ev: Event): void {
  const v = (ev.target as HTMLSelectElement).value as DanmakuSettings['provider']
  void dm.saveSettings({ provider: v })
}

// ---- P15 屏蔽词 ----
const dmBlockedDraft = ref('')

/** settings 加载/变化后同步到草稿（只在用户没在编辑时覆盖） */
watch(
  () => dm.settings.blockedWords,
  (words) => {
    const draft = dmBlockedDraft.value.split('\n').map((s) => s.trim()).filter(Boolean)
    if (JSON.stringify(draft) !== JSON.stringify(words ?? [])) {
      dmBlockedDraft.value = (words ?? []).join('\n')
    }
  },
  { immediate: true }
)

const dmBlockedCount = computed(() => dm.settings.blockedWords?.length ?? 0)

function onSaveBlockedWords(): void {
  const words = dmBlockedDraft.value
    .split('\n')
    .map((s) => s.trim())
    .filter(Boolean)
  void dm.saveSettings({ blockedWords: words })
}

async function onSaveCredentials(): Promise<void> {
  if (!dmAppId.value.trim() || !dmSecret.value.trim()) {
    dmTestMsg.value = 'AppId 与 AppSecret 都要填写'
    dmTestOk.value = false
    return
  }
  dmBusy.value = true
  try {
    const r = await dm.setCredentials(dmAppId.value.trim(), dmSecret.value.trim())
    dmTestMsg.value = r.message
    dmTestOk.value = r.ok
    if (r.ok) {
      dmAppId.value = ''
      dmSecret.value = ''
      // 保存后立刻自检，把「填对了没有」当场反馈，而不是等用户去播放页踩坑
      await onTestCredentials()
    }
  } finally {
    dmBusy.value = false
  }
}

async function onTestCredentials(): Promise<void> {
  dmBusy.value = true
  try {
    const r = await dm.testCredentials()
    dmTestMsg.value = r.message
    dmTestOk.value = r.ok
  } finally {
    dmBusy.value = false
  }
}

async function onClearCredentials(): Promise<void> {
  dmBusy.value = true
  try {
    await dm.clearCredentials()
    dmTestMsg.value = '凭据已清除，第三方弹幕源将不可用'
    dmTestOk.value = null
  } finally {
    dmBusy.value = false
  }
}

// ---- P15 ASS 临时文件治理 ----
const dmAssBusy = ref(false)
const dmAssMsg = ref('')
const dmAssOk = ref(false)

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
  } finally {
    dmAssBusy.value = false
  }
}

watch(
  () => store.online,
  (on) => {
    if (on) {
      void dm.loadChannels()
      void dm.loadAssCache()
    }
  },
  { immediate: true }
)

// ---- 缓存策略（P3 迁移） ----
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
watch(
  () => store.online,
  (on) => {
    if (on) void loadPolicy()
  },
  { immediate: true }
)
async function onSavePolicy(): Promise<void> {
  if (!policy.value) return
  try {
    policy.value = (await store.rpc('config.set_cache_policy', {
      retainDays: policy.value.retainDays,
      unfinishedDays: policy.value.unfinishedDays,
      capacityGb: policy.value.capacityGb
    })) as typeof policy.value
    store.pushLog('info', '缓存策略已保存（下一次清理循环生效）')
  } catch (e) {
    store.pushLog('error', `保存策略失败：${(e as Error).message}`)
  }
}
function retainDayLabel(v: number): string {
  if (v < 0) return '永久'
  if (v === 0) return '播完即删'
  return `${v} 天`
}

// ---- P46 剧集预缓存策略（后续 3 集 / 全部剩余 / 自定义 N） ----
type PrefetchChoice = 'off' | 'three' | 'all' | 'custom'
const prefetchChoice = ref<PrefetchChoice>('three')
const prefetchCount = ref(3)
const prefetchLoaded = ref(false)
const prefetchSaving = ref(false)

function applyPrefetch(cfg: { mode: string; count: number }, keepChoice = false): void {
  prefetchCount.value = cfg.count || 3
  // 保存回执不覆盖用户刚选的档位：ahead + 3 集既可能是「后续 3 集」，也可能是
  // 「自定义 3 集」，只能由用户的选择决定 —— 否则选「自定义集数」会立刻被弹回去。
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
watch(
  () => store.online,
  (on) => {
    if (on) void loadPrefetch()
  },
  { immediate: true }
)

async function onSavePrefetch(): Promise<void> {
  const mode = prefetchChoice.value === 'all' ? 'all' : prefetchChoice.value === 'off' ? 'off' : 'ahead'
  const count =
    prefetchChoice.value === 'three'
      ? 3
      : prefetchChoice.value === 'custom'
        ? Math.min(50, Math.max(1, Math.round(prefetchCount.value || 1)))
        : undefined
  prefetchSaving.value = true
  try {
    const r = (await store.rpc('config.set_series_prefetch', {
      mode,
      ...(count ? { count } : {})
    })) as { mode: string; count: number }
    applyPrefetch(r, true)
    store.pushLog('info', '剧集预缓存策略已保存（下一次起播/换集生效）')
  } catch (e) {
    store.pushLog('error', `保存预缓存策略失败：${(e as Error).message}`)
  } finally {
    prefetchSaving.value = false
  }
}

const prefetchHint = computed(() => {
  if (prefetchChoice.value === 'off') return '已关闭：只在当前集播到 95% 后才顺延缓存下一集。'
  if (prefetchChoice.value === 'all') return '播放任意一集后，剩余全部剧集按顺序排队缓存（受容量上限与清理规则约束）。'
  if (prefetchChoice.value === 'three') return '播放任意一集后，自动缓存其后的 3 集；没看过的集不会提前缓存。'
  return `播放任意一集后，自动缓存其后的 ${prefetchCount.value || 1} 集（超过剩余集数时按实际剩余缓存）。`
})

// ---- P59 下载并发（多连接分段预缓存：区间认领，类似 IDM） ----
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

async function onSaveDownload(): Promise<void> {
  if (!downloadCfg.value) return
  try {
    downloadCfg.value = (await store.rpc('config.set_download', {
      connections: Math.min(16, Math.max(1, Math.round(downloadCfg.value.connections || 4))),
      prefetchSlots: Math.min(4, Math.max(1, Math.round(downloadCfg.value.prefetchSlots || 1))),
      processes: Math.min(8, Math.max(0, Math.round(downloadCfg.value.processes || 0)))
    })) as DownloadCfg
    const mp = downloadCfg.value.processes > 0 ? ` / MP4 多进程 ${downloadCfg.value.processes} 个` : ''
    store.pushLog('info', `下载并发已保存：${downloadCfg.value.connections} 路${mp}（下一次起下载生效）`)
  } catch (e) {
    store.pushLog('error', `保存下载并发失败：${(e as Error).message}`)
  }
}

watch(
  () => store.online,
  (on) => {
    if (on) void loadDownload()
  },
  { immediate: true }
)

// ---- 网络出口：跟随系统代理 / 直连（源站对海外出口 IP 常见 444 直拒） ----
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

async function onSaveNet(): Promise<void> {
  try {
    netMode.value = ((await store.rpc('config.set_net', { mode: netMode.value })) as NetConfig).mode
    store.pushLog(
      'info',
      `网络出口已保存：${netMode.value === 'direct' ? '直连（忽略系统代理）' : '跟随系统代理'}（新请求立即生效）`
    )
  } catch (e) {
    store.pushLog('error', `保存网络出口失败：${(e as Error).message}`)
  }
}

watch(
  () => store.online,
  (on) => {
    if (on) void loadNet()
  },
  { immediate: true }
)

// ---- P71 站点提取（yt-dlp 随包分发 + 开关） ----
const extractCfg = ref<ExtractConfig | null>(null)

async function loadExtract(): Promise<void> {
  if (!store.online) return
  try {
    extractCfg.value = (await store.rpc('config.get_extract')) as ExtractConfig
  } catch {
    /* 内核未就绪时静默 */
  }
}

async function onSaveExtract(): Promise<void> {
  if (!extractCfg.value) return
  try {
    extractCfg.value = (await store.rpc('config.set_extract', {
      ytdlpEnabled: extractCfg.value.ytdlpEnabled
    })) as ExtractConfig
    store.pushLog(
      'info',
      `站点提取 yt-dlp 已${extractCfg.value.ytdlpEnabled ? '开启' : '关闭'}（立即生效）`
    )
  } catch (e) {
    store.pushLog('error', `保存站点提取设置失败：${(e as Error).message}`)
  }
}

watch(
  () => store.online,
  (on) => {
    if (on) void loadExtract()
  },
  { immediate: true }
)

// ---- P19 片源内容缓存（元数据 / 海报 / 直链） ----
const srcStats = ref<SrcCacheStats | null>(null)
const srcPolicy = ref<SrcCachePolicy | null>(null)
const srcLoading = ref(false)
const srcSaving = ref(false)
const srcClearing = ref('')

/** 缓存类别中文名（与后端 kind 一一对应） */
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

/** 命中率：命中 /（命中 + 未命中）；无请求时显示 — */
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

async function onSaveSrcPolicy(): Promise<void> {
  if (!srcPolicy.value || srcSaving.value) return
  srcSaving.value = true
  try {
    const r = (await store.rpc('config.set_src_cache_policy', { ...srcPolicy.value })) as {
      policy: SrcCachePolicy
    }
    srcPolicy.value = r.policy
    store.pushLog('info', '片源缓存策略已保存（下一次请求生效）')
    await loadSrcCache()
  } catch (e) {
    store.pushLog('error', `保存片源缓存策略失败：${(e as Error).message}`)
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
    store.pushLog(
      'info',
      `已清理${kind ? SRC_KIND_LABELS[kind] ?? kind : '全部'}缓存：${r.removed} 条 / ${fmtBytes(r.freedBytes)}`
    )
    await loadSrcCache()
  } catch (e) {
    store.pushLog('error', `清理片源缓存失败：${(e as Error).message}`)
  } finally {
    srcClearing.value = ''
  }
}

watch(
  () => store.online,
  (on) => {
    if (on) void loadSrcCache()
  },
  { immediate: true }
)

// ---- 播放默认档（P29：默认 = 预缓存） ----
const cacheModeOptions: { value: CacheMode; label: string }[] = [
  { value: 'online', label: '在线（不落盘）' },
  { value: 'stream', label: '边下边播' },
  { value: 'precache', label: '预缓存（默认）' }
]

// ---- 内核状态 ----
async function onPing(): Promise<void> {
  try {
    await store.ping()
  } catch (e) {
    store.pushLog('error', (e as Error).message)
  }
}
async function onRefresh(): Promise<void> {
  try {
    await store.refreshTasks()
    store.pushLog('info', `任务列表已刷新（${store.tasks.length} 个任务）`)
  } catch (e) {
    store.pushLog('error', (e as Error).message)
  }
}

// ---- P37 诊断日志 ----
// 「黑屏但没有任何提示」这类问题，现场只存在于内存里会直接丢失；
// 现在内核 stderr + 界面 warn/error 都写同一个文件，出问题直接把这个文件发出来即可。
const diagPath = ref('')
async function openLogDir(): Promise<void> {
  const ok = await window.polyframe?.openLog?.()
  if (!ok) notify('日志尚未生成（内核未启动过）')
}
void window.polyframe?.diagPath?.().then((p) => (diagPath.value = p || ''))

// ---- 发现源站（P7） ----
const newSource = ref({ name: '', api: '' })
const settingToast = ref('')
let toastTimer: ReturnType<typeof setTimeout> | null = null
function notify(msg: string) {
  settingToast.value = msg
  if (toastTimer) clearTimeout(toastTimer)
  toastTimer = setTimeout(() => (settingToast.value = ''), 2600)
}
async function loadSources(): Promise<void> {
  if (!store.online) return
  await Promise.all([catalog.refreshSources().catch(() => {}), catalog.loadPresetStat().catch(() => {})])
}
watch(
  () => store.online,
  (on) => {
    if (on) void loadSources()
  },
  { immediate: true }
)
async function onAddSource(): Promise<void> {
  const { name, api } = newSource.value
  if (!name.trim() || !api.trim()) {
    notify('请填写名称与 API 地址')
    return
  }
  try {
    await catalog.addSource(name.trim(), api.trim())
    newSource.value = { name: '', api: '' }
    notify('源站已添加')
  } catch (e) {
    notify((e as Error).message)
  }
}
async function onToggleSource(id: string, enabled: boolean): Promise<void> {
  await catalog.updateSource(id, { enabled }).catch((e) => notify((e as Error).message))
}
async function onTestSource(id: string): Promise<void> {
  try {
    const ms = await catalog.testSource(id)
    notify(`测速 ${ms}ms`)
  } catch (e) {
    notify((e as Error).message)
  }
}
async function onRemoveSource(id: string): Promise<void> {
  await catalog.removeSource(id).catch((e) => notify((e as Error).message))
}

// ---- 批量导入 / 失效源站 / TMDB（原「发现」页，去重后并入设置） ----
const showImport = ref(false)
const importText = ref('')
const importUrl = ref('')
const importing = ref(false)
async function onImportSources(): Promise<void> {
  if (!importText.value.trim() && !importUrl.value.trim()) {
    notify('请粘贴源清单或填写订阅地址')
    return
  }
  importing.value = true
  catalog.lastImportSummary = ''
  try {
    const r = await catalog.importSources({ text: importText.value, url: importUrl.value })
    catalog.lastImportSummary =
      `新增 ${r.importedCount} 个 · 跳过已存在 ${r.skipped} 个 · 探测失败 ${r.failedCount} 个` +
      (r.adultDropped ? ` · 忽略成人向 ${r.adultDropped} 个` : '') +
      (r.failed.length ? ` · ${r.failed.slice(0, 3).join('；')}` : '')
    notify(`已导入 ${r.importedCount} 个源站`)
    if (r.importedCount) {
      importText.value = ''
      importUrl.value = ''
    }
    await catalog.loadPresetStat().catch(() => {})
  } catch (e) {
    notify((e as Error).message)
  } finally {
    importing.value = false
  }
}
/** 一键停用上次巡检发现的失效源站（GYING 域名容灾原则：失效站留着只会拖慢聚合） */
async function onDisableDead(): Promise<void> {
  try {
    const n = await catalog.disableDeadSources()
    notify(n > 0 ? `已停用 ${n} 个失效源站（可在列表中重新启用）` : '没有需要停用的源站')
  } catch (e) {
    notify((e as Error).message)
  }
}
const tmdbKeyInput = ref('')
const tmdbSaving = ref(false)
void catalog
  .loadTmdbKey()
  .then((k) => (tmdbKeyInput.value = k))
  .catch(() => {})
async function onSaveTmdbKey(): Promise<void> {
  tmdbSaving.value = true
  try {
    await catalog.saveTmdbKey(tmdbKeyInput.value)
    notify(catalog.tmdbKey ? 'TMDB Key 已保存，详情页将展示评分' : 'TMDB Key 已清除')
  } catch (e) {
    notify((e as Error).message)
  } finally {
    tmdbSaving.value = false
  }
}

// ---- P75 字幕自动下载（OpenSubtitles Key） ----
const subtitleKeyInput = ref('')
const subtitleSaving = ref(false)
void store
  .loadSubtitleKey()
  .then((k) => (subtitleKeyInput.value = k))
  .catch(() => {})
async function onSaveSubtitleKey(): Promise<void> {
  subtitleSaving.value = true
  try {
    await store.saveSubtitleKey(subtitleKeyInput.value)
    notify(store.subtitleKey ? 'OpenSubtitles Key 已保存，播放页可搜索字幕' : 'OpenSubtitles Key 已清除')
  } catch (e) {
    notify((e as Error).message)
  } finally {
    subtitleSaving.value = false
  }
}

// ---- P8 预设库同步 / 全量测速 ----
const syncBusy = ref(false)
const probeBusy = ref(false)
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

// ---- P61 设备与互联（局域网配对 / 记录同步 / 预缓存加速） ----
const lanNow = ref(Date.now())
let lanClock: ReturnType<typeof setInterval> | null = null
const lanStatus = computed(() => lan.status)
const lanCfg = computed(() => lan.status?.config ?? null)
const lanPeers = computed<LanPeer[]>(() => lan.peers)
const pcPeers = computed<LanPeer[]>(() => lan.pcPeers)
const primaryPc = computed<LanPeer | null>(() => pcPeers.value[0] ?? null)
const sourcePeers = computed<LanPeer[]>(() => lan.sourcePeers)
const lanServe = computed(() => lan.serve)
/** P63：当前生效的加速来源（多来源调度结果，无可用时回退首个来源） */
const activeSource = computed<LanPeer | null>(() => lan.activeSource)
const incomingPairs = computed(() => lan.incoming)
function lanPeerName(deviceId?: string): string {
  if (!deviceId) return '未知设备'
  return lanPeers.value.find((p) => p.id === deviceId)?.name || deviceId.slice(0, 8)
}
function lanCapabilityLabel(p: LanPeer): string {
  if (p.authError) return '已失效'
  if (p.canPull && p.canServe) return '双向'
  if (p.canPull) return '可作为加速源'
  return '可使用本机缓存'
}
const pairCode = computed(() => lan.pairCode)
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
/** P62：配对确认时授予对端的权限（默认全开，可当场关闭） */
const approvePerms = ref({ syncHistory: true, useCache: true })

const pairSecondsLeft = computed(() => {
  const exp = pairCode.value?.expiresAt ?? 0
  return Math.max(0, Math.ceil((exp - lanNow.value) / 1000))
})
const pairingWaiting = computed(() => !!lan.clientPending)

function fmtAgo(ts?: number | null): string {
  if (!ts) return '从未在线'
  const diff = Math.max(0, Date.now() - ts)
  if (diff < 60_000) return `${Math.max(1, Math.round(diff / 1000))} 秒前在线`
  if (diff < 3_600_000) return `${Math.round(diff / 60_000)} 分钟前在线`
  return `${Math.round(diff / 3_600_000)} 小时前在线`
}
function syncAgoText(ts?: number | null): string {
  if (!ts) return '尚未同步'
  return fmtAgo(ts).replace('在线', '')
}

onMounted(() => {
  lan.init()
  lanClock = setInterval(() => (lanNow.value = Date.now()), 1000)
})
onBeforeUnmount(() => {
  lan.stop()
  if (lanClock) clearInterval(lanClock)
  lanClock = null
})
watch(
  () => store.online,
  (on) => {
    if (on) void lan.refresh()
  }
)

async function onLanToggleHost(ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement
  try {
    await lan.setConfig({ hostEnabled: input.checked })
    notify(input.checked ? '局域网互联已开启' : '局域网互联已关闭')
  } catch (e) {
    input.checked = !input.checked
    notify((e as Error).message)
  }
}
async function onLanStartPair(): Promise<void> {
  try {
    const r = await lan.startPairCode()
    notify(`配对码 ${r.code} 已生成（2 分钟内有效）`)
  } catch (e) {
    notify((e as Error).message)
  }
}
async function onLanApprove(requestId: string, accept: boolean): Promise<void> {
  try {
    const permissions = accept ? { ...approvePerms.value } : undefined
    await lan.approvePair(requestId, accept, permissions)
    if (accept) approvePerms.value = { syncHistory: true, useCache: true }
    notify(accept ? '已允许关联，等待对方完成配对' : '已拒绝该关联请求')
  } catch (e) {
    notify((e as Error).message)
  }
}
async function onLanToggleAssist(ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement
  await lan.setConfig({ assistEnabled: input.checked }).catch((e) => {
    input.checked = !input.checked
    notify((e as Error).message)
  })
}
async function onLanAssistMode(ev: Event): Promise<void> {
  const select = ev.target as HTMLSelectElement
  await lan.setConfig({ assistMode: select.value as 'stream' | 'precache' }).catch((e) => {
    notify((e as Error).message)
  })
}
async function onLanPerm(peer: LanPeer, key: 'syncHistory' | 'useCache', ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement
  try {
    await lan.updatePeer(peer.id, {
      permissions: { ...peer.permissions, [key]: input.checked }
    })
  } catch (e) {
    input.checked = !input.checked
    notify((e as Error).message)
  }
}
async function onLanRemovePeer(peer: LanPeer): Promise<void> {
  if (!window.confirm(`解除与「${peer.name}」的关联？解除后对方需要重新输入配对码。`)) return
  try {
    await lan.removePeer(peer.id)
    notify('已解除关联')
  } catch (e) {
    notify((e as Error).message)
  }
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
    if (!hosts.length) notify('未发现设备：请确认对方已开启互联且在同一局域网，或手动填写地址')
    else if (hosts.length === 1) onLanPickHost(hosts[0])
  } catch (e) {
    notify((e as Error).message)
  }
}
function onLanPickHost(h: LanDiscoveredHost): void {
  const addr = h.address || ''
  const idx = addr.lastIndexOf(':')
  manualHost.value = idx > 0 ? addr.slice(0, idx) : addr
  manualPort.value = h.tcpPort || 47890
  notify(`已选择「${h.name}」，请输入对方设备上显示的 6 位配对码`)
}
function isHostPicked(h: LanDiscoveredHost): boolean {
  const addr = h.address || ''
  const idx = addr.lastIndexOf(':')
  const host = idx > 0 ? addr.slice(0, idx) : addr
  const port = idx > 0 ? Number(addr.slice(idx + 1)) : h.tcpPort || 47890
  return manualHost.value.trim() === host && Number(manualPort.value) === port
}
async function onLanConnect(): Promise<void> {
  const host = manualHost.value.trim()
  const port = Number(manualPort.value) || 47890
  const code = manualCode.value.trim()
  if (!host) {
    notify('请填写或选择设备地址')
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
    notify('配对请求已发送，请在对方设备点击「允许关联」')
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
async function onLanPhoneToggle(key: 'autoSync' | 'autoCacheAccel', ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement
  await lan.setConfig({ [key]: input.checked }).catch((e) => {
    input.checked = !input.checked
    notify((e as Error).message)
  })
}
</script>

<template>
  <div ref="pageEl" class="settings-page">
    <div class="page-head">
      <div class="page-head-text">
        <h2>设置</h2>
        <p v-if="isAndroid">外观、缓存、设备互联、内容源与弹幕。</p>
        <p v-else>外观、播放与缓存、更新通道、内容源与弹幕；左侧目录可直接跳到对应分区。</p>
      </div>
    </div>

    <!-- 手机端分区目录：桌面左侧目录在窄屏隐藏，这里改成可横滑的粘性胶片条 -->
    <nav v-if="isAndroid" ref="stripEl" class="m-sec-strip" aria-label="设置分区">
      <button
        v-for="nav in SECTION_NAVS"
        :key="nav.id"
        class="m-sec-chip"
        :class="{ active: activeSection === nav.id }"
        :aria-current="activeSection === nav.id ? 'true' : undefined"
        @click="goSection(nav.id)"
      >
        {{ nav.label }}
      </button>
    </nav>

    <div class="settings-shell">
      <!-- 分区目录：粘性锚点，长页面不必从头滚到尾找入口 -->
      <aside class="settings-nav" aria-label="设置目录">
        <button
          v-for="nav in SECTION_NAVS"
          :key="nav.id"
          class="nav-item"
          :class="{ active: activeSection === nav.id }"
          @click="goSection(nav.id)"
        >
          {{ nav.label }}
        </button>
      </aside>

      <div class="settings-view">
        <!-- 外观 -->
        <section id="sec-appearance" class="sec">
          <header class="sec-head">
            <h2>外观</h2>
            <p>皮肤立即生效并记住选择</p>
          </header>
          <section class="card">
            <div class="rows">
              <div class="row">
                <div class="row-main">
                  <p class="row-label">主题皮肤</p>
                  <p class="row-desc">与左下角的明暗切换等价。</p>
                </div>
                <div class="row-control">
                  <div class="segmented" role="group" aria-label="皮肤">
                    <button :class="{ active: theme.isDark }" @click="theme.set('dark')">暗色</button>
                    <button :class="{ active: !theme.isDark }" @click="theme.set('light')">亮色</button>
                  </div>
                </div>
              </div>
            </div>
          </section>
        </section>

        <!-- 运行时与存储 -->
        <section id="sec-runtime" class="sec">
          <header class="sec-head">
            <h2>运行时与存储</h2>
            <p>内核状态、默认播放档、下载并发、缓存保留与剧集预取</p>
          </header>
          <div class="grid">
            <!-- 内核状态 -->
            <section class="card">
              <div class="card-head">
                <h3>内核状态</h3>
                <div class="head-actions">
                  <button class="mini" :disabled="!store.online" @click="onPing">Ping</button>
                  <button class="mini" :disabled="!store.online" @click="onRefresh">刷新任务</button>
                </div>
              </div>
              <div class="kv">
                <span class="k">状态</span>
                <span :class="store.online ? 'ok' : ''">{{ store.statusText }}</span>
              </div>
              <div class="kv"><span class="k">内核版本</span><span>{{ store.coreInfo?.version ?? '—' }}</span></div>
              <div class="kv"><span class="k">RPC 端口</span><span class="mono">{{ store.rpcPort ?? '—' }}</span></div>
              <div class="kv"><span class="k">代理端口</span><span class="mono">{{ store.proxyPort ?? '—' }}</span></div>
              <div class="kv">
                <span class="k">Ping</span>
                <span class="mono">{{ store.pingMs !== null ? `${store.pingMs} ms` : '—' }}</span>
              </div>
              <div v-if="!isAndroid" class="kv">
                <span class="k">libmpv</span>
                <span :class="store.mpvAvailable ? 'ok' : ''">{{ store.mpvDllPath || (store.mpvAvailable === false ? '不可用' : '未探测') }}</span>
              </div>
              <div v-else class="kv">
                <span class="k">播放内核</span>
                <span class="ok">{{ store.engine === 'exo' ? 'Media3 ExoPlayer' : 'hls.js 兜底' }}</span>
              </div>
              <div v-if="store.statusError" class="alert">{{ store.statusError }}</div>
            </section>

            <!-- 播放默认与剧集预取：行式设置，改完即存 -->
            <section class="card">
              <div class="card-head">
                <h3>播放与缓存</h3>
              </div>
              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">网络出口</p>
                    <p class="row-desc">
                      采集站接口、播放页与分片拉取走哪条路。跟随系统代理时，系统代理（如 v2rayN）会把请求送到其出口 IP，
                      部分源站对这类 IP 直接回 HTTP 444 并关连接，表现为「换了好几个源都播不了」；此时切成直连即可，新请求立即生效。
                    </p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select
                        v-model="netMode"
                        class="mode-select"
                        :disabled="!store.online"
                        @change="onSaveNet"
                      >
                        <option value="system">跟随系统代理</option>
                        <option value="direct">直连（忽略系统代理）</option>
                      </select>
                    </span>
                  </div>
                </div>
                <div v-if="extractCfg" class="row">
                  <div class="row-main">
                    <p class="row-label">站点提取（yt-dlp）</p>
                    <p class="row-desc">
                      页面抓取不到 m3u8 / mpd / mp4 时的兜底提取。
                      {{
                        extractCfg.ytdlpAvailable
                          ? `已检测到 yt-dlp${extractCfg.ytdlpVersion ? ' · ' + extractCfg.ytdlpVersion : ''}`
                          : '未检测到 yt-dlp.exe（安装包随附、应用目录或 PATH）'
                      }}。关闭后不再启动外部进程。
                    </p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select
                        v-model="extractCfg.ytdlpEnabled"
                        class="mode-select"
                        :disabled="!store.online"
                        @change="onSaveExtract"
                      >
                        <option :value="true">启用</option>
                        <option :value="false">关闭</option>
                      </select>
                    </span>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">新建任务默认模式</p>
                    <p class="row-desc">启动新片、换集、换线路都按此建任务；直播自动退化为边下边播。</p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select
                        v-model="store.newTaskCacheMode"
                        class="mode-select"
                        @change="store.saveCacheModePref()"
                      >
                        <option v-for="o in cacheModeOptions" :key="o.value" :value="o.value">{{ o.label }}</option>
                      </select>
                    </span>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">剧集预缓存</p>
                    <p class="row-desc">{{ prefetchHint }}</p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select
                        v-model="prefetchChoice"
                        class="mode-select"
                        :disabled="!store.online"
                        @change="onSavePrefetch"
                      >
                        <option value="off">关闭</option>
                        <option value="three">后续 3 集</option>
                        <option value="all">剩余全部</option>
                        <option value="custom">自定义集数</option>
                      </select>
                    </span>
                  </div>
                </div>
                <div v-if="prefetchChoice === 'custom'" class="row">
                  <div class="row-main">
                    <p class="row-label">预缓存集数</p>
                    <p class="row-desc">超过剩余集数时按实际剩余缓存。</p>
                  </div>
                  <div class="row-control">
                    <input
                      v-model.number="prefetchCount"
                      class="cap-input"
                      type="number"
                      min="1"
                      max="50"
                      step="1"
                      @change="onSavePrefetch"
                    />
                    <span class="unit">集</span>
                  </div>
                </div>
                <div v-if="downloadCfg" class="row">
                  <div class="row-main">
                    <p class="row-label">下载并发</p>
                    <p class="row-desc">单任务同时下载的分段数（区间认领，类似 IDM 多连接）；源站限流时自动降速。改完下一次起下载生效。</p>
                  </div>
                  <div class="row-control">
                    <input
                      v-model.number="downloadCfg.connections"
                      class="cap-input"
                      type="number"
                      min="1"
                      max="16"
                      step="1"
                      :disabled="!store.online"
                      @change="onSaveDownload"
                    />
                    <span class="unit">路</span>
                  </div>
                </div>
                <div v-if="downloadCfg" class="row">
                  <div class="row-main">
                    <p class="row-label">播放时预取并发</p>
                    <p class="row-desc">播放任务还在出网时，预取任务保留的连接数；调大预取更快，但可能影响画面缓冲。</p>
                  </div>
                  <div class="row-control">
                    <input
                      v-model.number="downloadCfg.prefetchSlots"
                      class="cap-input"
                      type="number"
                      min="1"
                      max="4"
                      step="1"
                      :disabled="!store.online"
                      @change="onSaveDownload"
                    />
                    <span class="unit">路</span>
                  </div>
                </div>
                <div v-if="downloadCfg" class="row">
                  <div class="row-main">
                    <p class="row-label">MP4 多进程下载</p>
                    <p class="row-desc">
                      0 = 关闭（单进程内多连接）；开启后 MP4 任务启动 N 个独立下载子进程，每进程按上方「下载并发」路数并发（总并发上限 64 路），适合单进程多连接跑不满的源站。改完下一次起下载生效。
                    </p>
                  </div>
                  <div class="row-control">
                    <input
                      v-model.number="downloadCfg.processes"
                      class="cap-input"
                      type="number"
                      min="0"
                      max="8"
                      step="1"
                      :disabled="!store.online"
                      @change="onSaveDownload"
                    />
                    <span class="unit">个</span>
                  </div>
                </div>
              </div>
            </section>

            <!-- 片头片尾跳过：全局默认值；播放页可按当前剧单独覆盖 -->
            <section class="card">
              <div class="card-head">
                <h3>跳过片头片尾</h3>
              </div>
              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">启用跳过</p>
                    <p class="row-desc">播放页片头/片尾区间显示「跳过」按钮；播放页还可按剧名单独设置并记住。</p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select
                        class="mode-select"
                        :value="skip.settings.enabled ? 'on' : 'off'"
                        @change="onSkipToggle('enabled', $event)"
                      >
                        <option value="on">启用</option>
                        <option value="off">关闭</option>
                      </select>
                    </span>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">自动跳过</p>
                    <p class="row-desc">开启后进入片头/片尾区间直接跳过（片尾有下一集则切下一集）；关闭则只显示跳过按钮。</p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select
                        class="mode-select"
                        :value="skip.settings.auto ? 'auto' : 'manual'"
                        :disabled="!skip.settings.enabled"
                        @change="onSkipToggle('auto', $event)"
                      >
                        <option value="auto">自动跳过</option>
                        <option value="manual">显示跳过按钮</option>
                      </select>
                    </span>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">默认片头结束</p>
                    <p class="row-desc">从 0 播到该秒数之间算片头；0 = 不跳过片头。</p>
                  </div>
                  <div class="row-control">
                    <input
                      class="cap-input"
                      type="number"
                      min="0"
                      max="3600"
                      step="1"
                      :disabled="!skip.settings.enabled"
                      :value="skip.settings.intro"
                      @change="onSkipSeconds('intro', $event)"
                    />
                    <span class="unit">秒</span>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">默认片尾时长</p>
                    <p class="row-desc">距结尾多少秒开始算片尾；0 = 不跳过片尾。</p>
                  </div>
                  <div class="row-control">
                    <input
                      class="cap-input"
                      type="number"
                      min="0"
                      max="3600"
                      step="1"
                      :disabled="!skip.settings.enabled"
                      :value="skip.settings.outro"
                      @change="onSkipSeconds('outro', $event)"
                    />
                    <span class="unit">秒</span>
                  </div>
                </div>
              </div>
            </section>

            <!-- 存储与清理：三项策略行式排列，改完即存 -->
            <section class="card span-2">
              <div class="card-head">
                <h3>存储与清理</h3>
              </div>
              <template v-if="policy">
                <div class="rows">
                  <div class="row">
                    <div class="row-main">
                      <p class="row-label">播放完成后保留</p>
                      <p class="row-desc">覆盖 ≥90% 且到达片尾附近才算播完，按此保留 {{ retainDayLabel(policy.retainDays) }}。</p>
                    </div>
                    <div class="row-control">
                      <span class="sel-box">
                        <select v-model.number="policy.retainDays" class="mode-select" @change="onSavePolicy">
                          <option :value="-1">永久</option>
                          <option :value="0">到期即清理</option>
                          <option :value="1">1 天</option>
                          <option :value="7">7 天</option>
                          <option :value="30">30 天</option>
                        </select>
                      </span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main">
                      <p class="row-label">未播完保留</p>
                      <p class="row-desc">按最近播放时间计算，超时后清理。</p>
                    </div>
                    <div class="row-control">
                      <span class="sel-box">
                        <select v-model.number="policy.unfinishedDays" class="mode-select" @change="onSavePolicy">
                          <option :value="7">7 天</option>
                          <option :value="14">14 天</option>
                          <option :value="30">30 天</option>
                        </select>
                      </span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main">
                      <p class="row-label">容量上限</p>
                      <p class="row-desc">超出后按最久未用淘汰（在播任务受保护）。</p>
                    </div>
                    <div class="row-control">
                      <input
                        v-model.number="policy.capacityGb"
                        type="number"
                        min="1"
                        max="500"
                        class="cap-input"
                        @change="onSavePolicy"
                      />
                      <span class="unit">GB</span>
                    </div>
                  </div>
                </div>
              </template>
              <p v-else class="dim empty-hint">内核在线后载入清理策略</p>
            </section>

            <!-- P19 片源内容缓存 -->
            <section class="card span-2">
              <div class="card-head">
                <h3>片源内容缓存</h3>
                <button class="mini primary" :disabled="srcSaving || !srcPolicy" @click="onSaveSrcPolicy">
                  {{ srcSaving ? '保存中…' : '保存策略' }}
                </button>
              </div>
              <p class="note">
                搜索、分类、详情、TMDB 评分、海报与解析直链都会落盘复用；源站临时不可用时回退到上次内容。
              </p>

              <div v-if="srcStats" class="stat-strip">
                <div class="stat">
                  <span class="stat-k">占用空间</span>
                  <span class="stat-v mono">{{ fmtBytes(srcStats.bytes) }}</span>
                  <span class="stat-sub">容量上限 {{ srcPolicy ? `${srcPolicy.capacityMb} MB` : '—' }}</span>
                </div>
                <div class="stat">
                  <span class="stat-k">缓存条目</span>
                  <span class="stat-v mono">{{ srcStats.entries }}</span>
                  <span class="stat-sub">条</span>
                </div>
                <div class="stat">
                  <span class="stat-k">命中率</span>
                  <span class="stat-v mono">{{ srcHitRate }}</span>
                  <span class="stat-sub">命中 {{ srcStats.hits }} / 未命中 {{ srcStats.misses }}</span>
                </div>
                <div class="stat">
                  <span class="stat-k">降级复用</span>
                  <span class="stat-v mono">{{ srcStats.staleServed }} 次</span>
                  <span class="stat-sub">源站不可用时回退旧数据</span>
                </div>
              </div>
              <p v-else class="dim empty-hint">内核在线后载入片源缓存统计</p>

              <div class="btn-row tight-top">
                <button class="mini" :disabled="srcLoading" @click="loadSrcCache">
                  {{ srcLoading ? '刷新中…' : '刷新统计' }}
                </button>
                <button class="mini" :disabled="!!srcClearing" @click="onClearSrcCache()">
                  {{ srcClearing === 'all' ? '清理中…' : '清空全部' }}
                </button>
              </div>

              <div v-if="srcStats && srcStats.kinds.length" class="table-wrap mt-3">
                <table>
                  <thead>
                    <tr>
                      <th>类别</th>
                      <th>条目</th>
                      <th>占用</th>
                      <th>命中</th>
                      <th>未命中</th>
                      <th>操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-for="k in srcStats.kinds" :key="k.kind">
                      <td>{{ SRC_KIND_LABELS[k.kind] ?? k.kind }}</td>
                      <td class="mono">{{ k.entries }}</td>
                      <td class="mono">{{ fmtBytes(k.bytes) }}</td>
                      <td class="mono">{{ k.hits }}</td>
                      <td class="mono">{{ k.misses }}</td>
                      <td>
                        <button class="mini" :disabled="!!srcClearing" @click="onClearSrcCache(k.kind)">
                          {{ srcClearing === k.kind ? '清理中…' : '清理' }}
                        </button>
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <template v-if="srcPolicy">
                <h4 class="sub-title">缓存策略</h4>
                <div class="rows two-col">
                  <div class="row">
                    <div class="row-main"><p class="row-label">搜索 TTL</p></div>
                    <div class="row-control">
                      <input v-model.number="srcPolicy.ttlSearchMin" type="number" min="2" max="1440" class="cap-input" />
                      <span class="unit">分钟</span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main"><p class="row-label">分类 TTL</p></div>
                    <div class="row-control">
                      <input v-model.number="srcPolicy.ttlCategoryMin" type="number" min="1" max="1440" class="cap-input" />
                      <span class="unit">分钟</span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main"><p class="row-label">详情 TTL</p></div>
                    <div class="row-control">
                      <input v-model.number="srcPolicy.ttlDetailMin" type="number" min="2" max="10080" class="cap-input" />
                      <span class="unit">分钟</span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main"><p class="row-label">解析直链 TTL</p></div>
                    <div class="row-control">
                      <input v-model.number="srcPolicy.ttlParseMin" type="number" min="1" max="1440" class="cap-input" />
                      <span class="unit">分钟</span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main"><p class="row-label">TMDB TTL</p></div>
                    <div class="row-control">
                      <input v-model.number="srcPolicy.ttlTmdbHours" type="number" min="1" max="720" class="cap-input" />
                      <span class="unit">小时</span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main"><p class="row-label">海报 TTL</p></div>
                    <div class="row-control">
                      <input v-model.number="srcPolicy.ttlPosterDays" type="number" min="1" max="3650" class="cap-input" />
                      <span class="unit">天</span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main"><p class="row-label">容量上限</p></div>
                    <div class="row-control">
                      <input v-model.number="srcPolicy.capacityMb" type="number" min="8" max="4096" class="cap-input" />
                      <span class="unit">MB</span>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main">
                      <p class="row-label">源站不可用时回退旧数据</p>
                      <p class="row-desc">过期数据保留 7 天供回退。</p>
                    </div>
                    <div class="row-control">
                      <input v-model="srcPolicy.offlineFallback" type="checkbox" />
                      <!-- 占位单位宽度：让复选框与上面带单位的输入框右缘对齐 -->
                      <span class="unit" aria-hidden="true"></span>
                    </div>
                  </div>
                </div>
                <p class="note foot">容量超出后按最久未用淘汰，命中即续命。</p>
              </template>
              <p v-else class="dim empty-hint">内核在线后载入片源缓存策略</p>
            </section>
          </div>
        </section>

        <!-- P50 软件更新 -->
        <section id="sec-update" class="sec">
          <header class="sec-head">
            <h2>软件更新</h2>
            <p>检查与下载新版本、配置更新源、回退历史版本</p>
          </header>
          <div class="grid">
            <!-- 版本与升级 -->
            <section class="card">
              <h3>版本与升级</h3>
              <div class="upd-row">
                <span class="k">当前版本</span>
                <span class="mono">{{ formatVersion(upd.st.currentVersion) }}</span>
                <span class="badge form-badge">{{ upd.formLabel }}</span>
                <span v-if="upd.st.latest" class="dim small">最新 {{ formatVersion(upd.st.latest.tag) }} · {{ fmtDate(upd.st.latest.publishedAt) }}</span>
                <span v-if="upd.st.channel" class="dim small">通道 {{ upd.st.channel }}</span>
              </div>

              <div class="upd-status" :class="{ bad: upd.st.phase === 'error' }">
                <span class="phase">{{ upd.st.phase === 'restart-required' ? upd.restartHint : PHASE_TEXT[upd.st.phase] }}</span>
                <span v-if="upd.st.error" class="err">{{ upd.st.error }}</span>
              </div>

              <!-- 下载进度条 -->
              <div v-if="['downloading', 'paused'].includes(upd.st.phase) && upd.st.progress" class="upd-progress">
                <AProgress :percent="Math.max(0, upd.pct)" :show-text="false" :color="'var(--accent)'" />
                <span class="mono small">
                  {{ upd.pct >= 0 ? `${(upd.pct * 100).toFixed(0)}%` : '' }}
                  {{ (upd.st.progress.received / 1048576).toFixed(1) }}/{{ upd.st.progress.total ? (upd.st.progress.total / 1048576).toFixed(1) + ' MB' : '—' }}
                  <template v-if="upd.st.phase === 'downloading'"> · {{ fmtSpeed(upd.st.progress.speed) }}</template>
                </span>
              </div>

              <details v-if="upd.st.latest && ['available', 'paused', 'downloaded', 'restart-required'].includes(upd.st.phase) && upd.st.latest.notes" class="upd-notes">
                <summary>查看更新说明</summary>
                <div class="notes-body">
                  <ReleaseNotes :notes="upd.st.latest.notes" />
                </div>
              </details>

              <div class="btn-row">
                <AButton size="small" :disabled="['checking', 'applying', 'restart-required', 'paused'].includes(upd.st.phase) || upd.downloading" @click="upd.check()">
                  {{ upd.st.phase === 'checking' ? '检查中…' : '检查更新' }}
                </AButton>
                <AButton v-if="upd.st.phase === 'available'" size="small" @click="upd.download()">下载升级包</AButton>
                <AButton v-if="upd.st.phase === 'downloading'" size="small" @click="upd.pause()">暂停下载</AButton>
                <AButton v-if="upd.st.phase === 'paused'" type="primary" size="small" @click="upd.download()">继续下载</AButton>
                <button
                  v-if="upd.st.phase === 'downloaded'"
                  class="mini primary"
                  @click="upd.install()"
                >
                  一键升级到 {{ formatVersion(upd.st.pkg?.tag) }}
                </button>
                <button v-if="upd.st.phase === 'restart-required'" class="mini primary" @click="upd.install()">立即重启</button>
                <button v-if="upd.st.needPermission" class="mini primary" @click="upd.openPermission()">去开启权限</button>
                <button v-if="upd.st.phase === 'error' && !upd.st.needPermission" class="mini" @click="upd.st.pkg ? upd.install() : upd.st.error.includes('下载') ? upd.download() : upd.check()">
                  {{ upd.st.pkg ? '重试安装' : '重试' }}
                </button>
                <button v-if="upd.st.pkg" class="mini" @click="upd.openDir()">打开缓存目录</button>
                <button v-if="upd.st.backupAvailable" class="mini danger" :disabled="['applying', 'restart-required'].includes(upd.st.phase)" @click="upd.restoreBackup()">还原上一版</button>
              </div>
              <p v-if="upd.st.pkg" class="note foot">
                就绪包：{{ upd.st.pkg.name }}<span v-if="upd.st.pkg.shaVerified">（SHA256 已校验）</span>
              </p>
              <p v-else class="note foot">
                {{ upd.formLabel === '便携版' ? '下载完成后点击重启更新。可从备份还原上一版。' : '下载完成后点击重启，更新会沿用当前安装目录。' }}
              </p>

              <h4 class="sub-title">自动检查</h4>
              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">启动与定期自动检查</p>
                  </div>
                  <div class="row-control">
                    <input type="checkbox" :checked="upd.st.config.enabled" @change="onUpdBool('enabled', $event)" />
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">发现新版后自动下载升级包</p>
                  </div>
                  <div class="row-control">
                    <input type="checkbox" :checked="upd.st.config.autoDownload" @change="onUpdBool('autoDownload', $event)" />
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">检查间隔</p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select class="mode-select" :value="upd.st.config.intervalHours" @change="onUpdInterval">
                        <option :value="1">每小时</option>
                        <option :value="3">每 3 小时</option>
                        <option :value="6">每 6 小时</option>
                        <option :value="12">每 12 小时</option>
                        <option :value="24">每天</option>
                        <option :value="72">每 3 天</option>
                      </select>
                    </span>
                  </div>
                </div>
              </div>
            </section>

            <!-- 更新源与通道 -->
            <section class="card">
              <h3>更新源与通道</h3>
              <p class="note">
                更新源为 GitHub Releases；下载前并发实测直连与镜像代理的真实下载速度，优先选用速度最快且支持断点续传的通道；
                断流或降速会自动切换通道并从断点续传，成功的通道会被记住、下次优先使用。
              </p>
              <div class="upd-src">
                <input v-model="repoDraft" class="w-repo mono" placeholder="owner/repo（GitHub 仓库）" spellcheck="false" />
                <button class="mini" @click="onSaveUpdateSource">保存更新源</button>
                <button class="mini" :disabled="upd.probing" @click="onTestChannels">
                  {{ upd.probing ? '探测中…' : '测试通道' }}
                </button>
              </div>
              <textarea
                v-model="extraDraft"
                class="w-desc upd-extra"
                rows="2"
                spellcheck="false"
                placeholder="自定义镜像前缀，每行一个，如 https://my-mirror.example/（留空只用内置通道）"
                @blur="onSaveUpdateSource"
              ></textarea>
              <div v-if="upd.probes.length" class="table-wrap mt-3">
                <table class="upd-probe-table">
                  <thead>
                    <tr>
                      <th>通道</th>
                      <th>前缀</th>
                      <th>耗时</th>
                      <th>速度</th>
                      <th>断点续传</th>
                      <th>结果</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-for="p in upd.probes" :key="p.id">
                      <td class="mono">{{ p.id }}</td>
                      <td class="mono dim small">{{ p.prefix || '（直连）' }}</td>
                      <td class="mono">{{ p.ok ? `${p.ms}ms` : '—' }}</td>
                      <td class="mono">{{ p.ok ? `${Math.round((p.speed ?? 0) / 1024)} KB/s` : '—' }}</td>
                      <td class="mono">{{ p.ok ? (p.range ? '支持' : '不支持') : '—' }}</td>
                      <td :class="p.ok ? 'good-text' : 'bad-text'">{{ p.ok ? '可用' : p.error ?? '不可用' }}</td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <h4 class="sub-title">版本记录（近 5 期）</h4>
              <p class="note">查看最近 5 个版本的调整内容；也可下载旧版本回退。</p>
              <div class="btn-row tight-top">
                <button class="mini" :disabled="upd.historyLoading" @click="onOpenHistory">
                  {{ upd.historyLoading ? '加载中…' : historyOpen ? '收起版本记录' : '查看近 5 期版本' }}
                </button>
              </div>
              <div v-if="historyOpen" class="ver-history-wrap mt-3">
                <VersionHistory allow-install />
              </div>
              <p class="note foot">
                回退会把所选历史版本的{{ upd.formLabel === '便携版' ? '便携包替换当前程序' : '安装包静默重装' }}，用户数据不受影响。
              </p>
            </section>
          </div>
        </section>

        <!-- P61/P62 设备与互联：电脑端（Hub + Peer 客户端双角色） -->
        <section v-if="!isAndroid" id="sec-devices" class="sec">
          <header class="sec-head">
            <h2>设备与互联</h2>
            <p>同一局域网内关联手机或其他电脑：自动同步观看记录，互用彼此已缓存 / 正在预缓存的分片加速播放</p>
          </header>

          <section v-for="req in incomingPairs" :key="req.requestId" class="card lan-incoming">
            <div class="card-head">
              <h3>设备请求关联</h3>
              <span class="lan-badge">待确认</span>
            </div>
            <p class="dim small">
              「{{ req.deviceName }}」（{{ req.platform }} · {{ req.address }}）请求关联本机。
              允许后可同步观看记录并使用本机缓存加速（可勾选授权）；若需使用对方缓存，请在下方「加速来源」中反向关联。可随时解除关联。
            </p>
            <div class="lan-approve-perms">
              <label class="lan-check">
                <input v-model="approvePerms.syncHistory" type="checkbox" />
                允许同步观看记录
              </label>
              <label class="lan-check">
                <input v-model="approvePerms.useCache" type="checkbox" />
                允许使用本机缓存加速
              </label>
            </div>
            <div class="lan-actions">
              <button class="about-btn lan-primary" @click="onLanApprove(req.requestId, true)">允许关联</button>
              <button class="about-btn" @click="onLanApprove(req.requestId, false)">拒绝</button>
            </div>
          </section>

          <div class="lan-grid">
            <!-- 1) 本机互联（服务端） -->
            <section class="card">
              <div class="card-head">
                <h3>本机互联</h3>
                <span class="lan-badge" :class="{ on: lanStatus?.hosting }">
                  {{ lanStatus?.hosting ? '运行中' : '未开启' }}
                </span>
              </div>
              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <div class="row-label">开启局域网互联</div>
                    <div class="row-desc">
                      监听 TCP {{ lanStatus?.port ?? 47890 }}（HTTPS 固定证书）与 UDP
                      {{ lanStatus?.discoveryPort ?? 47891 }} 发现；仅已配对设备可访问，默认关闭。
                    </div>
                  </div>
                  <div class="row-control">
                    <input
                      type="checkbox"
                      :checked="lanCfg?.hostEnabled"
                      @change="onLanToggleHost"
                    />
                  </div>
                </div>
                <div v-if="lanStatus?.listenError" class="row">
                  <div class="row-main">
                    <div class="row-desc bad-text">{{ lanStatus.listenError }}</div>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <div class="row-label">本机地址</div>
                    <div class="row-desc mono">{{ (lanStatus?.addresses ?? []).join(' · ') || '—' }}</div>
                    <div class="row-desc">
                      首次开启请允许 Windows 防火墙入站；手机或其他电脑需与本机连接同一局域网（勿用访客网络）。
                    </div>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <div class="row-label">关联设备</div>
                    <div class="row-desc">
                      在手机或其他电脑的「设置 → 设备与互联」中发现本机并输入下方 6 位配对码；请求会先在这里等待确认。
                    </div>
                  </div>
                  <div class="row-control">
                    <button class="about-btn" @click="onLanStartPair">
                      {{ pairCode ? '刷新配对码' : '显示配对码' }}
                    </button>
                  </div>
                </div>
                <div v-if="pairCode" class="row">
                  <div class="row-main">
                    <div class="lan-code">{{ pairCode.code }}</div>
                    <div class="row-desc">
                      {{ pairSecondsLeft > 0 ? `${pairSecondsLeft} 秒内有效` : '已过期，请刷新' }} ·
                      一次有效 · 仅限当前局域网
                    </div>
                  </div>
                  <div class="row-control">
                    <button class="about-btn" @click="onLanStartPair">换一个</button>
                  </div>
                </div>
              </div>
            </section>

            <!-- 2) 加速来源（客户端） -->
            <section class="card">
              <div class="card-head">
                <h3>加速来源</h3>
                <span class="lan-badge" :class="{ on: activeSource?.online, bad: !!activeSource?.authError }">
                  {{
                    activeSource
                      ? activeSource.authError
                        ? '已失效'
                        : activeSource.online
                          ? '在线'
                          : '离线'
                      : '未关联'
                  }}
                </span>
              </div>
              <div class="rows">
                <template v-if="activeSource">
                  <div class="row">
                    <div class="row-main">
                      <div class="row-label">
                        <span class="lan-dot" :class="{ on: activeSource.online }"></span>
                        {{ activeSource.name }}
                        <span class="dim small">{{ activeSource.platform }}</span>
                        <span v-if="sourcePeers.length > 1" class="lan-badge on">当前生效</span>
                      </div>
                      <div class="row-desc mono">{{ activeSource.address || activeSource.id }}</div>
                      <div class="row-desc">
                        最近同步：{{ lanStatus?.sync.lastSyncAt ? fmtAgo(lanStatus.sync.lastSyncAt).replace('在线', '') : '尚未同步' }}
                        · 待同步 {{ lanStatus?.sync.pending ?? 0 }} 条
                        <template v-if="sourcePeers.length > 1"> · 共 {{ sourcePeers.length }} 个加速来源</template>
                      </div>
                    </div>
                    <div class="row-control lan-peer-actions">
                      <button class="about-btn" @click="onLanSyncNow">立即同步</button>
                      <button class="about-btn" @click="onLanRemovePeer(activeSource)">解除关联</button>
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main">
                      <div class="row-label">自动同步观看记录</div>
                      <div class="row-desc">对方看到一半，本机打开历史可直接续播；本机进度也会自动回传。</div>
                    </div>
                    <div class="row-control">
                      <input type="checkbox" :checked="lanCfg?.autoSync" @change="onLanPhoneToggle('autoSync', $event)" />
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main">
                      <div class="row-label">使用对端缓存加速播放</div>
                      <div class="row-desc">播放优先从对端已缓存 / 预缓存分片取数据；对端离线或未命中时自动回退本机源站。</div>
                    </div>
                    <div class="row-control">
                      <input
                        type="checkbox"
                        :checked="lanCfg?.autoCacheAccel"
                        @change="onLanPhoneToggle('autoCacheAccel', $event)"
                      />
                    </div>
                  </div>
                  <div class="row">
                    <div class="row-main">
                      <div class="row-label">本机加速统计（来自对端）</div>
                      <div class="row-desc">
                        命中 {{ lanCache.hits }} 次 · 未命中 {{ lanCache.misses }} 次 · 节省 {{ fmtBytes(lanCache.bytesSaved) }}
                        <template v-if="lanCache.hits > 0">
                          · 平均延迟 {{ lanCache.avgLatencyMs ?? 0 }} ms（最近 {{ lanCache.lastLatencyMs ?? 0 }} ms）
                        </template>
                        （本次运行累计）
                      </div>
                      <div v-if="activeSource?.authError || lanStatus?.sync.error" class="row-desc bad-text">
                        {{ activeSource?.authError || lanStatus?.sync.error }}
                      </div>
                    </div>
                  </div>
                </template>
                <div v-else class="row">
                  <div class="row-main">
                    <div class="row-desc">
                      尚未关联加速来源：在另一台电脑的「设置 → 设备与互联」开启本机互联并显示 6 位配对码，然后在下方发现或填写地址完成关联。
                    </div>
                  </div>
                </div>

                <div class="row">
                  <div class="row-main">
                    <div class="row-label">步骤 1 · 发现来源设备</div>
                    <div class="row-desc">对方需已开启本机互联并与本机在同一局域网（或连接同一 Wi-Fi）。</div>
                    <div v-if="discoveredHosts.length" class="lan-host-list">
                      <button
                        v-for="h in discoveredHosts"
                        :key="h.hostId"
                        class="about-btn"
                        :class="{ 'lan-primary': manualHost && h.address?.startsWith(manualHost) }"
                        @click="onLanPickHost(h)"
                      >
                        {{ h.name }} · {{ h.address }}
                      </button>
                    </div>
                  </div>
                  <div class="row-control">
                    <button class="about-btn" :disabled="lan.discovering" @click="onLanDiscover">
                      {{ lan.discovering ? '扫描中…' : '扫描局域网' }}
                    </button>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <div class="row-label">步骤 2 · 输入地址与配对码</div>
                    <div class="row-desc">选择上方发现的设备会自动填入地址；也可手动填写对方 IP。</div>
                  </div>
                </div>
                <div class="lan-form">
                  <input v-model="manualHost" class="lan-input lan-input-host" placeholder="设备地址，如 192.168.1.10" />
                  <input v-model.number="manualPort" class="lan-input lan-input-port" type="number" placeholder="端口" />
                  <input
                    v-model="manualCode"
                    class="lan-input lan-input-code"
                    inputmode="numeric"
                    maxlength="6"
                    placeholder="6 位配对码"
                  />
                  <button class="about-btn lan-primary" :disabled="lan.busy === 'pair'" @click="onLanConnect">
                    {{ lan.busy === 'pair' ? '发送中…' : '关联来源设备' }}
                  </button>
                </div>
                <div v-if="pairingWaiting" class="row">
                  <div class="row-main">
                    <div class="row-desc">
                      配对请求已发送到 {{ lan.clientPending?.host }}，请在对方设备点击「允许关联」…
                    </div>
                  </div>
                </div>
                <div v-if="lanStatus?.sync.pairingError || lan.error" class="row">
                  <div class="row-main">
                    <div class="row-desc bad-text">{{ lanStatus?.sync.pairingError || lan.error }}</div>
                  </div>
                </div>
              </div>
            </section>

            <!-- 3) 加速与同步（服务端） -->
            <section class="card lan-span">
              <div class="card-head">
                <h3>加速与同步</h3>
                <span class="lan-badge" :class="{ on: lanStatus?.hosting }">本机作为服务端</span>
              </div>
              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <div class="row-label">允许其他设备使用本机缓存加速</div>
                    <div class="row-desc">其他设备播放时优先从本机已缓存 / 正在预缓存的分片取数据，缺失自动回退源站。</div>
                  </div>
                  <div class="row-control">
                    <input
                      type="checkbox"
                      :checked="lanCfg?.assistEnabled"
                      @change="onLanToggleAssist"
                    />
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <div class="row-label">其他设备播放时自动预缓存</div>
                    <div class="row-desc">本机没有该集任务时，按对方播放头创建辅助任务（会出现在任务列表）。</div>
                  </div>
                  <div class="row-control">
                    <select class="mode-select" :value="lanCfg?.assistMode" @change="onLanAssistMode">
                      <option value="stream">仅当前窗口（省空间）</option>
                      <option value="precache">整集预取</option>
                    </select>
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <div class="row-label">供片统计（向对端提供）</div>
                    <div class="row-desc">
                      向对端提供 {{ lanServe.hits }} 片 · 已发送 {{ fmtBytes(lanServe.bytes) }} · 当前对端播放
                      {{ lanCache.sessions.length }} 路
                    </div>
                    <div v-for="s in lanCache.sessions" :key="s.sessionId" class="row-desc">
                      {{ lanPeerName(s.deviceId) }} · {{ s.title || s.url }} — {{ s.done }}/{{ s.total || '?' }} 分片 ·
                      已服务 {{ s.servedHits ?? 0 }} 片 / {{ fmtBytes(s.servedBytes ?? 0) }}
                      <template v-if="s.playhead != null"> · 播放头 {{ s.playhead }}</template>
                    </div>
                  </div>
                </div>
              </div>
            </section>
          </div>

          <!-- 4) 已关联设备 -->
          <section class="card">
            <div class="card-head">
              <h3>已关联设备</h3>
              <span class="dim small">{{ lanPeers.length }} 台</span>
            </div>
            <div v-if="!lanPeers.length" class="dim small lan-empty">
              还没有关联设备：先开启本机互联并生成配对码，在手机或其他电脑端输入配对码；或在本机「加速来源」中关联另一台电脑。
            </div>
            <div v-else class="rows">
              <div v-for="p in lanPeers" :key="p.id" class="row">
                <div class="row-main">
                  <div class="row-label">
                    <span class="lan-dot" :class="{ on: p.online }"></span>
                    {{ p.name }}
                    <span class="dim small">
                      {{ p.platform }} · {{ p.online ? '在线' : fmtAgo(p.lastSeenAt) }}
                    </span>
                    <span
                      v-if="p.canPull || p.canServe || p.authError"
                      class="lan-badge"
                      :class="{ on: (p.canPull || p.canServe) && !p.authError, bad: !!p.authError }"
                    >
                      {{ lanCapabilityLabel(p) }}
                    </span>
                    <span
                      v-if="p.canPull && sourcePeers.length > 1 && activeSource?.id === p.id && !p.authError"
                      class="lan-badge on"
                    >
                      当前生效
                    </span>
                  </div>
                  <div class="row-desc mono">{{ p.address || p.id }}</div>
                  <div v-if="p.canPull && p.avgLatencyMs != null && !p.authError" class="row-desc">
                    实测延迟：平均 {{ p.avgLatencyMs }} ms · 最近 {{ p.lastLatencyMs ?? p.avgLatencyMs }} ms
                  </div>
                  <div v-if="p.authError" class="row-desc bad-text">{{ p.authError }}</div>
                </div>
                <div class="row-control lan-peer-actions">
                  <template v-if="p.canServe">
                    <label class="lan-check">
                      <input
                        type="checkbox"
                        :checked="p.permissions.syncHistory"
                        @change="onLanPerm(p, 'syncHistory', $event)"
                      />
                      同步记录
                    </label>
                    <label class="lan-check">
                      <input
                        type="checkbox"
                        :checked="p.permissions.useCache"
                        @change="onLanPerm(p, 'useCache', $event)"
                      />
                      缓存加速
                    </label>
                  </template>
                  <button class="about-btn" @click="onLanRemovePeer(p)">{{ p.canServe ? '解绑' : '解除关联' }}</button>
                </div>
              </div>
            </div>
          </section>
        </section>

        <!-- P61 设备与互联：手机端（Client） -->
        <section v-if="isAndroid" id="sec-devices" class="sec">
          <header class="sec-head">
            <h2>设备与互联</h2>
            <p>关联同一 Wi-Fi 下的电脑：观看记录自动同步，播放优先使用电脑预缓存</p>
          </header>

          <!-- 已关联电脑：状态、开关与加速统计（与 PC 端加速来源卡片对齐） -->
          <section v-if="primaryPc" class="card m-lan-card">
            <div class="m-lan-head">
              <div class="m-lan-peer">
                <span class="lan-dot" :class="{ on: primaryPc.online }" aria-hidden="true"></span>
                <div class="m-lan-peer-text">
                  <h3>{{ primaryPc.name }}</h3>
                  <p>{{ primaryPc.platform }}<template v-if="pcPeers.length > 1"> · 共 {{ pcPeers.length }} 台电脑</template></p>
                  <p class="mono">{{ primaryPc.address || primaryPc.id }}</p>
                </div>
              </div>
              <span class="lan-badge" :class="{ on: primaryPc.online }">
                {{ primaryPc.online ? '在线' : '离线' }}
              </span>
            </div>

            <div class="m-lan-sync">
              <span>最近同步 {{ syncAgoText(lanStatus?.sync.lastSyncAt) }}</span>
              <span :class="{ pending: (lanStatus?.sync.pending ?? 0) > 0 }">
                待同步 {{ lanStatus?.sync.pending ?? 0 }} 条
              </span>
            </div>

            <div class="m-lan-stats" aria-label="局域网加速统计">
              <div>
                <b>{{ lanCache.hits }}</b>
                <span>命中分片</span>
              </div>
              <div>
                <b>{{ lanCache.misses }}</b>
                <span>未命中</span>
              </div>
              <div>
                <b>{{ fmtBytes(lanCache.bytesSaved) }}</b>
                <span>已节省</span>
              </div>
            </div>

            <div class="m-lan-actions">
              <button class="about-btn m-lan-btn" @click="onLanSyncNow">立即同步</button>
              <button class="about-btn m-lan-btn danger" @click="onLanRemovePeer(primaryPc)">解除关联</button>
            </div>

            <div v-if="pcPeers.length > 1" class="m-lan-others">
              <div v-for="p in pcPeers.slice(1)" :key="p.id" class="m-lan-other">
                <div class="m-lan-other-main">
                  <span class="lan-dot" :class="{ on: p.online }" aria-hidden="true"></span>
                  <div>
                    <b>{{ p.name }}</b>
                    <p>{{ p.platform }} · {{ p.online ? '在线' : fmtAgo(p.lastSeenAt) }}</p>
                  </div>
                </div>
                <button class="mini" @click="onLanRemovePeer(p)">解除</button>
              </div>
            </div>

            <div class="m-lan-switches">
              <label class="m-switch-row">
                <span class="m-switch-copy">
                  <b>自动同步观看记录</b>
                  <small>电脑看到一半，手机打开历史可直接续播；手机进度也会自动回传电脑。</small>
                </span>
                <input
                  class="m-switch"
                  type="checkbox"
                  role="switch"
                  :checked="lanCfg?.autoSync"
                  @change="onLanPhoneToggle('autoSync', $event)"
                />
              </label>
              <label class="m-switch-row">
                <span class="m-switch-copy">
                  <b>使用电脑缓存加速播放</b>
                  <small>播放优先从电脑已缓存或正在预缓存的分片取数据；电脑离线或未命中时自动回退本机源站。</small>
                </span>
                <input
                  class="m-switch"
                  type="checkbox"
                  role="switch"
                  :checked="lanCfg?.autoCacheAccel"
                  @change="onLanPhoneToggle('autoCacheAccel', $event)"
                />
              </label>
            </div>
            <p v-if="lanStatus?.sync.error" class="m-lan-error">
              {{
                primaryPc.online
                  ? lanStatus.sync.error
                  : '暂时连不上电脑，观看记录会在恢复连接后自动同步；播放会自动回退本机源站。'
              }}
            </p>
          </section>

          <section v-else class="card m-lan-empty">
            <div class="card-head">
              <h3>尚未关联电脑</h3>
              <span class="lan-badge">未关联</span>
            </div>
            <p class="m-lan-empty-copy">
              在电脑端打开「设置 → 设备与互联」，开启本机互联并显示 6 位配对码；手机与电脑连上同一个 Wi-Fi 后，在下方发现设备并输入配对码即可。
            </p>
          </section>

          <!-- 发现与配对 -->
          <section class="card m-lan-pair">
            <div class="card-head">
              <h3>{{ primaryPc ? '添加或重新关联电脑' : '发现并关联电脑' }}</h3>
            </div>

            <div class="m-pair-step">
              <div class="m-pair-step-head">
                <span class="m-step-no" aria-hidden="true">1</span>
                <div>
                  <b>发现电脑</b>
                  <p>扫描同一局域网内已开启本机互联的电脑；只发现一台时会自动选中。</p>
                </div>
              </div>
              <button class="m-scan-btn" :disabled="lan.discovering" @click="onLanDiscover">
                <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <circle cx="12" cy="12" r="2.5" />
                  <path d="M7.8 7.8a6 6 0 0 0 0 8.4M16.2 7.8a6 6 0 0 1 0 8.4M5 5a10 10 0 0 0 0 14M19 5a10 10 0 0 1 0 14" />
                </svg>
                {{ lan.discovering ? '正在搜索局域网…' : '扫描局域网' }}
              </button>
              <div v-if="discoveredHosts.length" class="m-host-list" role="listbox" aria-label="发现的电脑">
                <button
                  v-for="h in discoveredHosts"
                  :key="h.hostId"
                  class="m-host-row"
                  :class="{ active: isHostPicked(h) }"
                  role="option"
                  :aria-selected="isHostPicked(h)"
                  @click="onLanPickHost(h)"
                >
                  <span class="m-host-ico" aria-hidden="true">
                    <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                      <rect x="3" y="4" width="18" height="12" rx="2" /><path d="M8 20h8M12 16v4" />
                    </svg>
                  </span>
                  <span class="m-host-copy">
                    <b>{{ h.name }}</b>
                    <small>{{ h.platform }} · {{ h.address || h.hostId }}</small>
                  </span>
                  <span class="m-host-pick">{{ isHostPicked(h) ? '已选' : '选择' }}</span>
                </button>
              </div>
              <p v-else class="m-pair-hint">未发现设备？请确认电脑端已开启互联，或在下方手动填写地址。</p>
            </div>

            <div class="m-pair-rule"></div>

            <div class="m-pair-step">
              <div class="m-pair-step-head">
                <span class="m-step-no" aria-hidden="true">2</span>
                <div>
                  <b>输入配对码</b>
                  <p>点选上方电脑会自动填入地址，也可以手动输入电脑 IP 与端口。</p>
                </div>
              </div>
              <div class="lan-form m-lan-form">
                <label class="m-field m-field-host">
                  <span>电脑地址</span>
                  <input v-model="manualHost" class="lan-input lan-input-host" placeholder="192.168.1.10" aria-label="电脑地址" autocomplete="off" />
                </label>
                <label class="m-field m-field-port">
                  <span>端口</span>
                  <input v-model.number="manualPort" class="lan-input lan-input-port" type="number" placeholder="47890" aria-label="端口" autocomplete="off" />
                </label>
                <label class="m-field m-field-code">
                  <span>6 位配对码</span>
                  <input
                    v-model="manualCode"
                    class="lan-input lan-input-code"
                    inputmode="numeric"
                    maxlength="6"
                    placeholder="000000"
                    aria-label="6 位配对码"
                    autocomplete="off"
                  />
                </label>
                <button class="about-btn lan-primary m-pair-submit" :disabled="lan.busy === 'pair'" @click="onLanConnect">
                  {{ lan.busy === 'pair' ? '发送中…' : primaryPc ? '关联这台电脑' : '关联电脑' }}
                </button>
              </div>
              <div v-if="pairingWaiting" class="m-pair-wait" role="status">
                <span class="spinner" aria-hidden="true"></span>
                <span>配对请求已发送到 <b>{{ lan.clientPending?.host }}</b>，请在电脑端点击「允许关联」…</span>
              </div>
              <p v-if="lanStatus?.sync.pairingError || lan.error" class="m-lan-error">
                {{ lanStatus?.sync.pairingError || lan.error }}
              </p>
            </div>
          </section>
        </section>

        <!-- 发现源站（P7） -->
        <section id="sec-sources" class="sec">
          <header class="sec-head">
            <h2>内容源</h2>
            <p>首页在线搜索与分类浏览使用的 CMS 采集站</p>
          </header>
          <section class="card">
            <div class="card-head">
              <h3>发现源站（CMS 采集站）</h3>
              <div class="head-actions">
                <button class="mini" :disabled="syncBusy || catalog.presetsLoading" @click="onSyncPresets">
                  {{ syncBusy ? '同步中…' : '同步预设库' }}
                </button>
                <button class="mini" :disabled="probeBusy || !catalog.sources.length" @click="onProbeAll">
                  {{ probeBusy ? '测速中…' : '全部测速' }}
                </button>
                <button class="mini" :class="{ active: showImport }" @click="showImport = !showImport">
                  批量导入
                </button>
              </div>
            </div>
            <p class="note">
              首页搜索与分类浏览走的都是这些采集站（苹果CMS V10 API）；停用后不参与聚合搜索，删除内置源后重新添加 API 即可恢复。
              预设库内置 {{ catalog.presetInstalled }}/{{ catalog.presetTotal }} 个实测可用源站。
            </p>
            <!-- 巡检发现失效站：一键停用，避免拖慢聚合 -->
            <div v-if="catalog.deadIds.length" class="dead-row">
              <span class="dead-text" :title="catalog.deadNames.join('、')">
                巡检发现 {{ catalog.deadIds.length }} 个失效源站（{{ catalog.deadNames.slice(0, 4).join('、') }}{{ catalog.deadNames.length > 4 ? '…' : '' }}），留着会拖慢聚合搜索
              </span>
              <button class="mini danger" :disabled="catalog.disablingDead" @click="onDisableDead">
                {{ catalog.disablingDead ? '停用中…' : '一键停用' }}
              </button>
              <button class="mini" @click="catalog.dismissDead()">忽略</button>
            </div>
            <!-- 批量导入：粘贴清单 / 订阅地址 -->
            <div v-if="showImport" class="import-panel">
              <textarea
                v-model="importText"
                class="import-text"
                rows="4"
                placeholder="每行一个：名称$https://…/api.php/provide/vod&#10;也可整段粘贴 LibreTV / MoonTV 订阅 JSON，或 Base58 订阅文本"
              ></textarea>
              <div class="btn-row">
                <input v-model="importUrl" class="w-api grow" placeholder="或填订阅地址（拉取后解析，如 Gist / 静态 JSON 的公开 URL）" />
                <button class="primary" :disabled="importing" @click="onImportSources">
                  {{ importing ? '解析中…' : '解析并导入' }}
                </button>
              </div>
              <p class="note">导入会先探测：只收能返回数据的站；同 API 已在列表中的自动跳过；清单标注成人向（isAdult）的条目不导入。</p>
              <p v-if="catalog.lastImportSummary" class="note">{{ catalog.lastImportSummary }}</p>
            </div>
            <!-- 添加入口上移：源站表可能很长，放表格后面会被滚出视野 -->
            <div class="btn-row add-source">
              <input v-model="newSource.name" class="w-name" placeholder="源站名称" />
              <input v-model="newSource.api" class="w-api" placeholder="https://…/api.php/provide/vod" />
              <button class="primary" @click="onAddSource">添加（自动探测）</button>
            </div>
            <!-- 手机端：表格式在窄屏会截断 API 并把操作列挤出屏幕，改为卡片列表 -->
            <div v-if="catalog.sources.length && isAndroid" class="m-src-list mt-3">
              <article v-for="s in catalog.sources" :key="s.id" class="m-src-card">
                <div class="m-src-top">
                  <div class="m-src-title">
                    <b>{{ s.name }}</b>
                    <span v-if="s.builtin" class="badge builtin-tag">内置</span>
                  </div>
                  <label class="m-src-toggle">
                    <input type="checkbox" :checked="s.enabled" @change="onToggleSource(s.id, !s.enabled)" />
                    <span>{{ s.enabled ? '已启用' : '已停用' }}</span>
                  </label>
                </div>
                <p class="m-src-api mono">{{ s.api }}</p>
                <div class="m-src-foot">
                  <span class="m-src-lat mono">视频 {{ s.videoCount != null ? s.videoCount.toLocaleString() : '—' }} · 延迟 {{ s.latencyMs != null ? `${s.latencyMs}ms` : '—' }}</span>
                  <div class="m-src-ops">
                    <button class="mini" @click="onTestSource(s.id)">测速</button>
                    <button class="mini danger" @click="onRemoveSource(s.id)">删除</button>
                  </div>
                </div>
              </article>
            </div>
            <div v-else-if="catalog.sources.length" class="table-wrap mt-3">
              <table>
                <thead>
                  <tr>
                    <th class="col-name">名称</th>
                    <th>API</th>
                    <th class="col-lat">视频数</th>
                    <th class="col-lat">延迟</th>
                    <th class="col-en">启用</th>
                    <th class="col-ops">操作</th>
                  </tr>
                </thead>
                <tbody>
                  <tr v-for="s in catalog.sources" :key="s.id">
                    <td :title="s.name">{{ s.name }}<span v-if="s.builtin" class="badge builtin-tag">内置</span></td>
                    <td class="mono" :title="s.api">{{ s.api }}</td>
                    <td class="mono">{{ s.videoCount != null ? s.videoCount.toLocaleString() : '—' }}</td>
                    <td class="mono">{{ s.latencyMs != null ? `${s.latencyMs}ms` : '—' }}</td>
                    <td>
                      <input type="checkbox" :checked="s.enabled" @change="onToggleSource(s.id, !s.enabled)" />
                    </td>
                    <td class="col-ops">
                      <div class="row-actions">
                        <button class="mini" @click="onTestSource(s.id)">测速</button>
                        <button class="mini danger" @click="onRemoveSource(s.id)">删除</button>
                      </div>
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
            <p v-else class="dim empty-hint">暂无源站（内核在线后载入）</p>
          </section>

          <!-- TMDB 评分增强：可选 Key，未配置时静默降级 -->
          <section class="card mt-3">
            <div class="card-head">
              <h3>TMDB 评分</h3>
            </div>
            <p class="note">
              可选。填 TMDB API Key 后，热榜与详情会带 TMDB 评分、人气；不填则完全不请求 TMDB，只用采集站自己的评分。
            </p>
            <div class="btn-row add-source">
              <input
                v-model="tmdbKeyInput"
                class="w-api grow"
                type="password"
                placeholder="TMDB API Key（v3 auth）"
              />
              <button class="primary" :disabled="tmdbSaving" @click="onSaveTmdbKey">
                {{ tmdbSaving ? '保存中…' : '保存' }}
              </button>
            </div>
          </section>

          <!-- P75 字幕自动下载：OpenSubtitles Key，未配置时播放页搜索入口置灰 -->
          <section class="card mt-3">
            <div class="card-head">
              <h3>字幕</h3>
            </div>
            <p class="note">
              可选。填 OpenSubtitles.com 的 API Key 后，播放页可按片名搜索并下载外挂字幕（免费档有每日下载配额）。
            </p>
            <div class="btn-row add-source">
              <input
                v-model="subtitleKeyInput"
                class="w-api grow"
                type="password"
                placeholder="OpenSubtitles API Key"
              />
              <button class="primary" :disabled="subtitleSaving" @click="onSaveSubtitleKey">
                {{ subtitleSaving ? '保存中…' : '保存' }}
              </button>
            </div>
          </section>
        </section>

        <!-- P11 弹幕 -->
        <section id="sec-danmaku" class="sec">
          <header class="sec-head">
            <h2>弹幕</h2>
            <p>显示效果、弹幕源凭据与本地缓存</p>
          </header>
          <div class="grid">
            <!-- 弹幕显示 -->
            <section class="card">
              <div class="card-head">
                <h3>弹幕显示</h3>
              </div>
              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">启用弹幕</p>
                    <p class="row-desc">libmpv 内核下弹幕由 mpv 以 ASS 字幕渲染。</p>
                  </div>
                  <div class="row-control">
                    <input type="checkbox" :checked="dm.settings.enabled" @change="onDmBool('enabled', $event)" />
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">显示发送栏</p>
                  </div>
                  <div class="row-control">
                    <input type="checkbox" :checked="dm.settings.showSendBar" @change="onDmBool('showSendBar', $event)" />
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">时间轴自动贴合</p>
                    <p class="row-desc">换片源时按比例缩放弹幕时间。</p>
                  </div>
                  <div class="row-control">
                    <input type="checkbox" :checked="dm.settings.autoScale" @change="onDmBool('autoScale', $event)" />
                  </div>
                </div>
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">高级特效弹幕</p>
                    <p class="row-desc">发光 / 渐变 / 图片弹幕；mpv 下改由透明覆盖层渲染。</p>
                  </div>
                  <div class="row-control">
                    <input type="checkbox" :checked="dm.settings.fxOverlay" @change="onDmBool('fxOverlay', $event)" />
                  </div>
                </div>
              </div>

              <div class="dm-sliders">
                <div class="dm-slider">
                  <span class="k">不透明度</span>
                  <input type="range" min="0.1" max="1" step="0.05" :value="dm.settings.opacity" @change="onDmNum('opacity', $event)" />
                  <span class="v mono">{{ Math.round(dm.settings.opacity * 100) }}%</span>
                </div>
                <div class="dm-slider">
                  <span class="k">字号</span>
                  <input type="range" min="0.6" max="1.8" step="0.05" :value="dm.settings.fontScale" @change="onDmNum('fontScale', $event)" />
                  <span class="v mono">{{ dm.settings.fontScale.toFixed(2) }}×</span>
                </div>
                <div class="dm-slider">
                  <span class="k">滚动时长</span>
                  <input type="range" min="0.5" max="1.5" step="0.05" :value="dm.settings.speed" @change="onDmNum('speed', $event)" />
                  <span class="v mono">{{ (8 * dm.settings.speed).toFixed(1) }}s</span>
                </div>
                <div class="dm-slider">
                  <span class="k">同屏密度</span>
                  <input type="range" min="0.1" max="1" step="0.05" :value="dm.settings.density" @change="onDmNum('density', $event)" />
                  <span class="v mono">{{ Math.round(dm.settings.density * 100) }}%</span>
                </div>
              </div>

              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">屏蔽类型</p>
                  </div>
                  <div class="row-control">
                    <label class="dm-switch sm">
                      <input type="checkbox" :checked="dm.settings.blockScroll" @change="onDmBool('blockScroll', $event)" />
                      <span>滚动</span>
                    </label>
                    <label class="dm-switch sm">
                      <input type="checkbox" :checked="dm.settings.blockTop" @change="onDmBool('blockTop', $event)" />
                      <span>顶部</span>
                    </label>
                    <label class="dm-switch sm">
                      <input type="checkbox" :checked="dm.settings.blockBottom" @change="onDmBool('blockBottom', $event)" />
                      <span>底部</span>
                    </label>
                  </div>
                </div>
              </div>
            </section>

            <!-- 弹幕源与凭据 -->
            <section class="card">
              <div class="card-head">
                <h3>弹幕源与凭据</h3>
              </div>
              <div class="rows">
                <div class="row">
                  <div class="row-main">
                    <p class="row-label">弹幕来源</p>
                    <p class="row-desc">
                      {{ dm.hasCredentials ? `已配置 ${dm.appIdMasked}` : '未配置凭据，仍可发送本地弹幕' }}
                    </p>
                  </div>
                  <div class="row-control">
                    <span class="sel-box">
                      <select class="mode-select" :value="dm.settings.provider" @change="onDmProvider">
                        <option value="dandanplay">弹弹play（在线弹幕库）</option>
                        <option value="local">仅本地弹幕</option>
                        <option value="off">关闭弹幕</option>
                      </select>
                    </span>
                  </div>
                </div>
              </div>

              <div class="dm-cred">
                <input v-model="dmAppId" placeholder="AppId" spellcheck="false" autocomplete="off" />
                <input
                  v-model="dmSecret"
                  type="password"
                  placeholder="AppSecret"
                  spellcheck="false"
                  autocomplete="off"
                />
              </div>
              <div class="btn-row">
                <button class="primary" :disabled="dmBusy" @click="onSaveCredentials">保存并测试</button>
                <button class="mini" :disabled="dmBusy" @click="onTestCredentials">仅测试</button>
                <button class="mini danger" :disabled="dmBusy" @click="onClearCredentials">清除</button>
              </div>
              <p v-if="dmTestMsg" class="dm-test" :class="dmTestOk === false ? 'bad' : dmTestOk ? 'good' : ''">
                {{ dmTestMsg }}
              </p>

              <!-- P15 屏蔽词 -->
              <p class="sub-title">屏蔽词</p>
              <textarea
                v-model="dmBlockedDraft"
                class="w-desc dm-blocked"
                rows="3"
                spellcheck="false"
                placeholder="每行一个关键词，命中（大小写不敏感）的弹幕将不显示"
                @blur="onSaveBlockedWords"
              ></textarea>
              <p class="note foot">
                {{ dmBlockedCount }} 个生效；改动失焦后保存，当前播放的频道会立即重新过滤。
              </p>

              <p class="note foot">
                申请地址：弹弹play 开放平台（<code>doc.dandanplay.com</code>）。免费额度按天计，超限时会在播放页角标提示。
              </p>
            </section>

            <!-- 弹幕缓存 -->
            <section class="card span-2">
              <h3>弹幕缓存</h3>
              <template v-if="dm.channels.length">
                <h4 class="sub-title lead">已缓存弹幕（{{ dm.channels.length }} 个频道）</h4>
                <div class="table-wrap">
                  <table>
                    <thead>
                      <tr>
                        <th class="col-name">剧集</th>
                        <th>来源</th>
                        <th class="col-lat">条数</th>
                        <th class="col-ops">操作</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr v-for="c in dm.channels" :key="c.id">
                        <td :title="`${c.title} ${c.episode ?? ''}`">{{ c.title }} {{ c.episode ?? '' }}</td>
                        <td class="mono">{{ c.provider }}</td>
                        <td class="mono">{{ c.itemCount }}</td>
                        <td class="col-ops">
                          <div class="row-actions">
                            <button class="mini danger" @click="dm.removeChannel(c.id)">删除</button>
                          </div>
                        </td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              </template>
              <p v-else class="dim empty-hint">还没有缓存的弹幕；播放剧集后会自动匹配并缓存。</p>

              <!-- P15 临时文件治理 -->
              <div class="dm-ass">
                <div class="dm-ass-info">
                  <span class="k">libmpv 弹幕字幕临时文件</span>
                  <span class="v mono">
                    {{ dm.assCache.files }} 个 · {{ assCacheSize }}
                  </span>
                </div>
                <button class="mini" :disabled="dmAssBusy || dm.assCache.files === 0" @click="onCleanAssCache">
                  {{ dmAssBusy ? '清理中…' : '立即清理' }}
                </button>
              </div>
              <p class="note foot">
                每次用 libmpv 播一集会生成一个 .ass 字幕文件。已按「保留最新 60 个 + 7 天」自动清理，这里可以立刻释放空间。
              </p>
              <p v-if="dmAssMsg" class="dm-test" :class="dmAssOk ? 'good' : 'bad'">{{ dmAssMsg }}</p>
            </section>
          </div>
        </section>

        <!-- 关于 -->
        <section id="sec-about" class="sec">
          <header class="sec-head">
            <h2>关于</h2>
            <p>版本信息与诊断日志</p>
          </header>
          <section class="card about">
            <h3>聚影播放器</h3>
            <p class="dim small">
              聚影播放器 v{{ upd.st.currentVersion || '0.1' }} · {{ isAndroid ? 'Android 端多源视频播放器 —— 进程内内核 + Media3 ExoPlayer（hls.js 兜底）' : 'Windows 桌面端多源视频播放器 —— 多镜像带宽聚合（P2SP）+ 分片级缓存与预取 + 双播放内核（hls.js / libmpv）' }}。
              本地 HTTP 代理是下载与播放的唯一边界（Stremio 模式），播放器只见 127.0.0.1 地址。
            </p>
            <div class="about-row">
              <div class="about-text">
                <p class="about-label">诊断日志</p>
                <p class="dim small">
                  播放失败的现场（内核 stderr + 界面报错）会写在同一份日志里。画面出不来时，
                  先点这里的目录，把当天那份 <code>app-*.log</code> 发出来就能定位。
                </p>
                <p v-if="diagPath" class="about-path mono">{{ diagPath }}</p>
              </div>
              <button class="about-btn" @click="openLogDir">打开日志目录</button>
            </div>
            <div class="about-row">
              <div class="about-text">
                <p class="about-label">项目主页</p>
                <p class="dim small">
                  源码、更新日志与问题反馈都在 GitHub；遇到用不了的情况，欢迎去仓库提 issue。
                </p>
                <p class="about-path mono">{{ upd.projectUrl }}</p>
              </div>
              <button class="about-btn" @click="upd.openProject()">前往项目</button>
            </div>
          </section>
        </section>
      </div>
    </div>

    <div v-if="settingToast" class="toast">{{ settingToast }}</div>
  </div>
</template>

<style scoped>
.settings-page {
  width: 100%;
  max-width: 1280px;
}

/* 目录（左）+ 内容（右）：目录粘在滚动容器顶部，滚动时始终可见 */
.settings-shell {
  display: grid;
  grid-template-columns: 180px minmax(0, 1fr);
  gap: var(--sp-5);
  align-items: start;
}
.settings-nav {
  position: sticky;
  top: var(--sp-3);
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: var(--sp-1) 0;
}
/* 目录项：单行 + 左侧强调条，激活态不再用整块底色，页面更安静 */
.settings-nav .nav-item {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: flex-start;
  min-height: 0;
  padding: 8px 12px;
  border: none;
  border-radius: var(--r-md);
  background: transparent;
  color: var(--text-dim);
  font-size: var(--fs-xs);
  line-height: 1.5;
  text-align: left;
  white-space: normal;
  transition: background var(--t-fast) var(--ease), color var(--t-fast) var(--ease);
}
.settings-nav .nav-item::before {
  content: '';
  position: absolute;
  left: 0;
  top: 50%;
  width: 2px;
  height: 14px;
  margin-top: -7px;
  border-radius: 2px;
  background: transparent;
  transition: background var(--t-fast) var(--ease);
}
.settings-nav .nav-item:hover:not(:disabled) {
  background: var(--panel);
  color: var(--text);
  transform: none;
}
.settings-nav .nav-item:active:not(:disabled) {
  background: var(--panel-2);
  transform: none;
}
.settings-nav .nav-item.active {
  background: var(--accent-soft);
  color: var(--accent-ink);
  font-weight: 600;
}
.settings-nav .nav-item.active::before {
  background: var(--accent);
}

.settings-view {
  display: flex;
  flex-direction: column;
  gap: var(--sp-6);
  min-width: 0;
}
/* 分区：标题带强调色短条；scroll-margin 让锚点跳转后标题不贴边 */
.sec {
  display: flex;
  flex-direction: column;
  gap: var(--sp-3);
  scroll-margin-top: var(--sp-3);
}
.sec-head {
  display: flex;
  align-items: baseline;
  gap: var(--sp-2);
  flex-wrap: wrap;
}
.sec-head h2 {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: var(--fs-md);
  font-weight: 600;
  color: var(--text);
}
.sec-head h2::before {
  content: '';
  width: 3px;
  height: 13px;
  border-radius: 2px;
  background: var(--accent);
}
.sec-head p {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
}
/* 卡片组：固定两列（同行等高），超宽卡片整行占满，避免三列时高矮参差 */
.grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--sp-4);
}
.span-2 {
  grid-column: 1 / -1;
}

/* 卡片头：标题 + 右侧动作，动作挪到头部后正文全是设置项 */
.card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sp-3);
  margin-bottom: var(--sp-2);
}
.card-head h3 {
  margin-bottom: 0;
}
.head-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

/*
 * 行式设置：左标签（可带一行说明）+ 右控件，行间用细线分隔。
 * 比「标签: 控件」散布更紧凑，控件列也对得齐。
 */
.rows {
  display: flex;
  flex-direction: column;
}
.row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: center;
  gap: var(--sp-4);
  padding: 9px 0;
  border-bottom: 1px solid color-mix(in srgb, var(--line) 55%, transparent);
}
.row:first-child {
  padding-top: 2px;
}
.row:last-child {
  padding-bottom: 0;
  border-bottom: none;
}
.row-main {
  min-width: 0;
}
.row-label {
  font-size: var(--fs-sm);
  font-weight: 500;
  color: var(--text);
}
.row-desc {
  margin-top: 2px;
  font-size: var(--fs-2xs);
  line-height: 1.55;
  color: var(--text-faint);
  overflow-wrap: anywhere;
}
.row-control {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
}
.row-control .mode-select {
  max-width: 200px;
}
/* 两列行组（TTL 这类短字段）：8 个字段收成 4 行 */
.rows.two-col {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  /* 两半之间留出呼吸位：左半的控件列贴着自己的右缘，不能让右半的标签顶上来 */
  gap: 0 var(--sp-8);
}
.rows.two-col .row {
  gap: var(--sp-3);
  /* 控件槽定宽：左半与右半的输入框、复选框因此落在同一条竖线上 */
  grid-template-columns: minmax(0, 1fr) 132px;
}
.rows.two-col .row-control {
  min-width: 0;
}
.rows.two-col .row:nth-last-child(-n + 2) {
  border-bottom: none;
}
.unit {
  flex: none;
  /* 单位字数不一样（天 / MB / 分钟）：定宽后输入框右缘才能在整列上对齐 */
  width: 2.4em;
  font-size: var(--fs-2xs);
  color: var(--text-faint);
}
.card h3 {
  font-size: var(--fs-md);
}
/* 说明文字：卡片内的次级段落，行距放宽到 1.7 便于连读 */
.note {
  margin: 0 0 var(--sp-3);
  font-size: var(--fs-2xs);
  line-height: 1.7;
  color: var(--text-faint);
}
.note.foot {
  margin: var(--sp-3) 0 0;
}
.mt-3 {
  margin-top: var(--sp-3);
}
.tight-top {
  margin-top: 0;
  margin-bottom: var(--sp-3);
}
.sub-title {
  margin-top: var(--sp-4);
  margin-bottom: var(--sp-2);
  font-size: var(--fs-sm);
  color: var(--text);
  font-weight: 600;
}
.sub-title.lead {
  margin-top: 0;
}
.builtin-tag {
  margin-left: 6px;
}
/* 数值输入：右对齐 + 等宽数字，一排看下来是齐的 */
.cap-input {
  flex: none;
  width: 92px;
  padding: 5px 8px;
  font-size: var(--fs-xs);
}
/* 设置行里的下拉：统一窄宽度，不随内容跳动 */
.kv .mode-select {
  max-width: 190px;
}
/* 统计条：片源缓存的四项指标，比一行文字更容易扫读 */
.stat-strip {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  gap: var(--sp-2) var(--sp-3);
  margin-bottom: var(--sp-1);
}
.stat {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2);
}
.stat-k {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
}
.stat-v {
  font-size: var(--fs-md);
  color: var(--text);
}
.stat-sub {
  font-size: var(--fs-2xs);
  color: var(--text-faint);
  overflow-wrap: anywhere;
}
.about p {
  margin: 0;
  font-size: var(--fs-xs);
  line-height: 1.75;
  color: var(--text-dim);
}
/* P37：诊断日志行 —— 左边说明 + 右边按钮，窄屏自动竖排 */
.about-row {
  display: flex;
  align-items: flex-start;
  gap: var(--sp-3);
  margin-top: var(--sp-2);
  padding-top: var(--sp-3);
  border-top: 1px solid var(--line-2);
}
.about-text {
  flex: 1;
  min-width: 0;
}
.about-label {
  font-weight: 600;
  color: var(--text);
}
.about-path {
  margin-top: 4px;
  font-size: var(--fs-2xs);
  color: var(--text-faint);
  overflow-wrap: anywhere;
}
.about-btn {
  flex: none;
  min-height: 28px;
  padding: 0 12px;
  border-radius: var(--r-sm);
  border: 1px solid var(--line-2);
  background: var(--btn-bg);
  color: var(--text-dim);
  font-size: var(--fs-2xs);
  cursor: pointer;
}
.about-btn:hover {
  border-color: var(--line-hover);
  background: var(--btn-hover);
  color: var(--text);
}
/* ---- P50 软件更新 ---- */
.upd-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px var(--sp-4);
  font-size: var(--fs-xs);
  color: var(--text-dim);
}
.upd-row .k {
  color: var(--text-faint);
}
.form-badge {
  padding: 1px 8px;
  border-radius: var(--r-pill);
  background: var(--accent-soft);
  color: var(--accent-ink);
  font-size: var(--fs-2xs);
}
.upd-status {
  display: flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: var(--sp-2);
  font-size: var(--fs-xs);
}
.upd-status .phase {
  font-weight: 600;
  color: var(--text);
}
.upd-status.bad .phase {
  color: var(--danger);
}
.upd-status .err {
  font-size: var(--fs-2xs);
  color: var(--danger);
  word-break: break-word;
}
.upd-progress {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-top: var(--sp-2);
}
.upd-progress .bar {
  flex: 1;
  min-width: 120px;
  height: 6px;
  border-radius: 3px;
  background: var(--panel-2);
  overflow: hidden;
}
.upd-progress .fill {
  height: 100%;
  border-radius: 3px;
  background: var(--accent);
  transition: width 0.4s var(--ease);
}
.upd-notes {
  margin-top: var(--sp-2);
  font-size: var(--fs-2xs);
  color: var(--text-dim);
}
.upd-notes summary {
  cursor: pointer;
  user-select: none;
}
.notes-body {
  margin: var(--sp-2) 0 0;
  padding: var(--sp-2) var(--sp-3);
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2);
  font-family: inherit;
  font-size: var(--fs-2xs);
  line-height: 1.7;
  color: var(--text-dim);
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 220px;
  overflow-y: auto;
}
.upd-src {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
  align-items: center;
}
.upd-src .w-repo {
  flex: 1 1 220px;
  min-width: 0;
}
.upd-extra {
  width: 100%;
  margin-top: var(--sp-2);
  min-height: 52px;
  font-size: var(--fs-xs);
  font-family: var(--mono, monospace);
}
.good-text {
  color: var(--ok);
}
.bad-text {
  color: var(--danger);
  word-break: break-word;
}

/* 源站表：固定列宽的可滚动区，窄屏横向滚动而不撑破页面 */
.table-wrap table {
  min-width: 420px;
  table-layout: fixed;
}
.table-wrap table.upd-probe-table {
  min-width: 680px;
}
.col-name {
  width: 130px;
}
.col-lat {
  width: 70px;
}
.col-en {
  width: 70px;
}
.col-ops {
  width: 120px;
  text-align: right;
}
.row-actions {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
}
/* 添加源站：名称定宽、API 撑满、按钮不压缩 */
.add-source {
  align-items: center;
  flex-wrap: wrap;
}
.add-source .w-name {
  flex: 0 1 150px;
  min-width: 110px;
}
.add-source .w-api {
  flex: 1 1 260px;
  min-width: 0;
}
.add-source .primary {
  flex: none;
}

/* 失效源站巡检结果：文案 + 一键停用，整行可读 */
.dead-row {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  flex-wrap: wrap;
  margin: var(--sp-2) 0 var(--sp-3);
  padding: 8px 10px;
  border: 1px solid var(--warn-line);
  border-radius: var(--r-md);
  background: var(--warn-bg);
  font-size: var(--fs-2xs);
  color: var(--warn);
}
.dead-row .dead-text {
  flex: 1 1 240px;
  min-width: 0;
}
.dead-row .mini {
  flex: none;
}
/* 批量导入：多行清单 + 订阅地址 */
.import-panel {
  margin: var(--sp-2) 0 var(--sp-3);
}
.import-text {
  width: 100%;
  min-height: 92px;
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2);
  color: var(--text);
  font-family: inherit;
  font-size: var(--fs-2xs);
  line-height: 1.6;
  resize: vertical;
}
.import-text:focus {
  border-color: var(--accent);
  outline: none;
}
.import-panel .btn-row {
  margin-top: var(--sp-2);
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  flex-wrap: wrap;
}

/* ---- 弹幕设置 ---- */
.dm-switch {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  flex: none;
  white-space: nowrap;
  font-size: var(--fs-xs);
  color: var(--text-dim);
  cursor: pointer;
  user-select: none;
}
.dm-switch:hover {
  color: var(--text);
}
.dm-switch.sm {
  font-size: var(--fs-2xs);
}
/* 滑块：标签/控件/数值三列对齐，拖动时数值不跳行 */
.dm-sliders {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(280px, 100%), 1fr));
  gap: 8px var(--sp-5);
  margin: var(--sp-2) 0 var(--sp-3);
}
/* 滑块组之后的「屏蔽类型」用一条细线接住，避免行组悬空 */
.dm-sliders + .rows {
  padding-top: var(--sp-1);
  border-top: 1px solid color-mix(in srgb, var(--line) 55%, transparent);
}
.dm-slider {
  display: grid;
  grid-template-columns: 62px 1fr 52px;
  align-items: center;
  gap: 10px;
  font-size: var(--fs-xs);
  color: var(--text-dim);
}
.dm-slider input[type='range'] {
  width: 100%;
}
.dm-slider .v {
  text-align: right;
  font-size: var(--fs-2xs);
  color: var(--text);
  font-variant-numeric: tabular-nums;
}
/* 凭据输入：AppId / AppSecret 并排一行，动作按钮统一落到下一行 */
.dm-cred {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--sp-2);
}
.dm-test {
  margin: var(--sp-2) 0 0;
  font-size: var(--fs-xs);
  color: var(--text-dim);
  word-break: break-word;
}
.dm-test.good {
  color: var(--ok);
}
.dm-test.bad {
  color: var(--danger);
}
/* ASS 临时文件治理：一行式摘要条 */
.dm-ass {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sp-3);
  margin-top: var(--sp-3);
  padding: 9px 12px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2);
}
.dm-ass-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.dm-ass-info .k {
  font-size: var(--fs-2xs);
  color: var(--text-dim);
}
.dm-ass-info .v {
  font-size: var(--fs-xs);
  color: var(--text);
}
.dm-blocked {
  width: 100%;
  min-height: 68px;
  font-size: var(--fs-xs);
  line-height: 1.6;
}

/* 窄屏：目录让位给内容（横向空间优先），卡片组退为单列 */
@media (max-width: 1120px) {
  .settings-shell {
    grid-template-columns: minmax(0, 1fr);
  }
  .settings-nav {
    display: none;
  }
}
@media (max-width: 900px) {
  .grid {
    grid-template-columns: minmax(0, 1fr);
  }
  .span-2 {
    grid-column: auto;
  }
}
@media (max-width: 640px) {
  .card-head {
    flex-wrap: wrap;
  }
  /* 窄屏行式设置改为上下堆叠，控件右对齐会让标签被压得太窄 */
  .row {
    grid-template-columns: minmax(0, 1fr);
    gap: 6px;
  }
  .row-control {
    justify-content: flex-start;
  }
  .rows.two-col {
    grid-template-columns: minmax(0, 1fr);
  }
  .rows.two-col .row {
    border-bottom: 1px solid color-mix(in srgb, var(--line) 55%, transparent);
  }
  .rows.two-col .row:last-child {
    border-bottom: none;
  }
  .about-row {
    flex-wrap: wrap;
  }
  .add-source .w-name,
  .add-source .w-api {
    flex: 1 1 100%;
  }
  .add-source .primary {
    width: 100%;
  }
  .dm-slider {
    grid-template-columns: 54px 1fr 44px;
  }
  .kv .mode-select {
    max-width: 150px;
  }
}

/* P61 设备与互联 */
.lan-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--sp-3);
}
.lan-badge {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  border: 1px solid var(--line);
  color: var(--text-dim);
  font-size: var(--fs-xs);
  line-height: 1.5;
}
.lan-badge.on {
  border-color: color-mix(in srgb, var(--accent) 50%, transparent);
  background: var(--accent-soft);
  color: var(--accent-ink);
}
.lan-badge.bad {
  border-color: color-mix(in srgb, #ef4444 55%, transparent);
  background: color-mix(in srgb, #ef4444 14%, transparent);
  color: #f87171;
}
.lan-approve-perms {
  display: flex;
  align-items: center;
  gap: var(--sp-4, 16px);
  flex-wrap: wrap;
  margin: 8px 0 12px;
}
.lan-code {
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 34px;
  font-weight: 700;
  letter-spacing: 0.28em;
  line-height: 1.15;
  color: var(--text);
}
.lan-actions {
  display: flex;
  gap: var(--sp-2);
  margin-top: var(--sp-2);
  flex-wrap: wrap;
}
.lan-primary {
  border-color: color-mix(in srgb, var(--accent) 55%, transparent) !important;
  background: var(--accent-soft) !important;
  color: var(--accent-ink) !important;
}
.lan-empty {
  padding: var(--sp-2) 0;
}
.lan-dot {
  display: inline-block;
  width: 7px;
  height: 7px;
  margin-right: 6px;
  border-radius: 50%;
  background: var(--line-strong, var(--line));
  vertical-align: middle;
}
.lan-dot.on {
  background: var(--success, #22c55e);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--success, #22c55e) 20%, transparent);
}
.lan-peer-actions {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  flex-wrap: wrap;
  justify-content: flex-end;
}
.lan-check {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  color: var(--text-dim);
  font-size: var(--fs-xs);
  white-space: nowrap;
  cursor: pointer;
}
.lan-host-list {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
  margin-top: var(--sp-2);
}
.lan-form {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
  align-items: center;
  padding: 0 var(--sp-1);
}
.lan-input {
  height: 32px;
  padding: 0 10px;
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2, var(--panel));
  color: var(--text);
  font-size: var(--fs-xs);
  outline: none;
}
.lan-input:focus {
  border-color: var(--accent);
}
.lan-input-host {
  flex: 1 1 190px;
  min-width: 140px;
}
.lan-input-port {
  width: 86px;
}
.lan-input-code {
  width: 120px;
  letter-spacing: 0.18em;
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}
.lan-incoming {
  border-color: color-mix(in srgb, var(--accent) 45%, transparent);
}
.lan-span {
  grid-column: 1 / -1;
}
.row-label .lan-badge {
  margin-left: 6px;
  vertical-align: middle;
}
@media (max-width: 1100px) {
  .lan-grid {
    grid-template-columns: minmax(0, 1fr);
  }
}

/* ---- P63 手机端设置：粘性分区胶片条 ---- */
.m-sec-strip {
  position: sticky;
  /* .m-content 有 12px 顶部内边距，向上偏移让粘性条贴住滚动视口顶边，不露出下层文字 */
  top: -12px;
  z-index: 14;
  display: flex;
  gap: 7px;
  margin: 0 -12px 14px;
  padding: 8px 12px;
  overflow-x: auto;
  scrollbar-width: none;
  -webkit-overflow-scrolling: touch;
  background: color-mix(in srgb, var(--bg) 86%, transparent);
  backdrop-filter: blur(16px) saturate(130%);
  border-bottom: 1px solid var(--line);
}
.m-sec-strip::-webkit-scrollbar {
  display: none;
}
.m-sec-chip {
  flex: none;
  min-height: 32px !important;
  height: 32px;
  padding: 0 13px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: color-mix(in srgb, var(--panel) 78%, transparent);
  color: var(--text-dim);
  font-size: 12.5px;
  font-weight: 600;
  box-shadow: none;
  transform: none !important;
}
.m-sec-chip.active {
  color: #fff;
  border-color: transparent;
  background: var(--accent);
}

/* ---- P63 手机端设备与互联：与 PC 端加速来源卡片同构 ---- */
.m-lan-card,
.m-lan-pair,
.m-lan-empty {
  padding: 16px;
}
.m-lan-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
}
.m-lan-peer {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  min-width: 0;
}
.m-lan-peer .lan-dot {
  flex: none;
  margin-top: 6px;
}
.m-lan-peer-text {
  min-width: 0;
}
.m-lan-peer-text h3 {
  margin: 0;
  font-size: 17px;
  font-weight: 700;
  letter-spacing: -0.01em;
  line-height: 1.3;
  overflow-wrap: anywhere;
}
.m-lan-peer-text p {
  margin: 3px 0 0;
  font-size: 11.5px;
  line-height: 1.45;
  color: var(--text-dim);
  overflow-wrap: anywhere;
}
.m-lan-peer-text p.mono {
  font-size: 11px;
  color: var(--text-faint);
}
.m-lan-head .lan-badge {
  flex: none;
}
.m-lan-card .lan-badge.on {
  color: #8ce8bd;
  border-color: color-mix(in srgb, var(--ok) 42%, transparent);
  background: color-mix(in srgb, var(--ok) 16%, transparent);
}
.m-lan-sync {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 12px;
  margin-top: 12px;
  padding-top: 10px;
  border-top: 1px dashed var(--line-2);
  font-size: 11.5px;
  color: var(--text-dim);
}
.m-lan-sync .pending {
  color: var(--warn);
  font-weight: 600;
}
.m-lan-stats {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
  margin-top: 12px;
}
.m-lan-stats > div {
  padding: 9px 10px;
  border-radius: 12px;
  background: color-mix(in srgb, var(--bg) 42%, transparent);
  border: 1px solid var(--line);
}
.m-lan-stats b {
  display: block;
  font-size: 16px;
  font-weight: 700;
  line-height: 1.25;
  font-variant-numeric: tabular-nums;
  color: var(--text);
}
.m-lan-stats span {
  display: block;
  margin-top: 2px;
  font-size: 10.5px;
  color: var(--text-faint);
}
.m-lan-actions {
  display: flex;
  gap: 9px;
  margin-top: 12px;
}
.m-lan-btn {
  flex: 1;
  min-height: 44px !important;
  justify-content: center;
  border-radius: 12px;
  font-weight: 600;
}
.m-lan-btn.danger {
  color: var(--danger);
}
.m-lan-others {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 12px;
  padding-top: 10px;
  border-top: 1px solid var(--line);
}
.m-lan-other {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.m-lan-other-main {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.m-lan-other-main b {
  display: block;
  font-size: 13px;
}
.m-lan-other-main p {
  margin: 1px 0 0;
  font-size: 11px;
  color: var(--text-faint);
  overflow-wrap: anywhere;
}
.m-lan-other .mini {
  flex: none;
}
.m-lan-switches {
  margin-top: 13px;
  border-top: 1px solid var(--line);
}
.m-switch-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 12px 0;
  border-bottom: 1px solid var(--line);
  cursor: pointer;
}
.m-switch-row:last-child {
  border-bottom: 0;
  padding-bottom: 2px;
}
.m-switch-copy {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}
.m-switch-copy b {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--text);
}
.m-switch-copy small {
  font-size: 11px;
  line-height: 1.5;
  color: var(--text-faint);
}
.m-switch {
  appearance: none;
  -webkit-appearance: none;
  flex: none;
  width: 46px !important;
  height: 27px !important;
  min-height: 0 !important;
  margin: 0;
  padding: 0;
  border-radius: 999px;
  border: 1px solid var(--line-2);
  /* 用径向渐变画滑块：input 是替换元素，::after 在 WebView 中不生效 */
  background:
    radial-gradient(circle at 12px 50%, #fff 0 10px, transparent 10.5px),
    var(--panel-3);
  cursor: pointer;
}
.m-switch:checked {
  background:
    radial-gradient(circle at 33px 50%, #fff 0 10px, transparent 10.5px),
    var(--accent);
  border-color: transparent;
}
.m-switch:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
.m-lan-empty-copy {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.65;
  color: var(--text-dim);
}
.m-pair-step-head {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  margin-bottom: 10px;
}
.m-step-no {
  flex: none;
  width: 22px;
  height: 22px;
  margin-top: 1px;
  display: grid;
  place-items: center;
  border-radius: 50%;
  border: 1px solid var(--accent-line);
  background: color-mix(in srgb, var(--accent) 18%, var(--panel-2));
  color: var(--accent-ink);
  font-size: 11px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
.m-pair-step-head b {
  display: block;
  font-size: 14px;
  font-weight: 700;
}
.m-pair-step-head p {
  margin: 3px 0 0;
  font-size: 11.5px;
  line-height: 1.55;
  color: var(--text-faint);
}
.m-pair-rule {
  height: 1px;
  margin: 15px 0;
  background: var(--line);
}
.m-scan-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  width: 100%;
  min-height: 44px !important;
  border-radius: 12px;
  border: 1px solid var(--line-2);
  background: var(--panel-2);
  color: var(--text);
  font-size: 13px;
  font-weight: 600;
  box-shadow: none;
  transform: none !important;
}
.m-scan-btn:active:not(:disabled) {
  background: var(--panel-3);
}
.m-scan-btn svg {
  color: var(--accent-ink);
}
.m-host-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 10px;
}
.m-host-row {
  display: flex;
  align-items: center;
  justify-content: flex-start;
  gap: 10px;
  width: 100%;
  min-height: 58px !important;
  padding: 10px 11px;
  border-radius: 13px;
  border: 1px solid var(--line);
  background: color-mix(in srgb, var(--panel-2) 70%, transparent);
  color: var(--text);
  text-align: left;
  box-shadow: none;
  transform: none !important;
}
.m-host-row.active {
  border-color: var(--accent);
  background: var(--accent-soft);
}
.m-host-ico {
  flex: none;
  width: 34px;
  height: 34px;
  display: grid;
  place-items: center;
  border-radius: 10px;
  background: var(--panel-3);
  color: var(--text-dim);
}
.m-host-row.active .m-host-ico {
  background: var(--accent);
  color: #fff;
}
.m-host-copy {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.m-host-copy b {
  font-size: 13.5px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.m-host-copy small {
  font-size: 11px;
  color: var(--text-faint);
  overflow-wrap: anywhere;
}
.m-host-pick {
  flex: none;
  font-size: 11px;
  font-weight: 600;
  color: var(--accent-ink);
}
.m-pair-hint {
  margin: 10px 0 0;
  font-size: 11.5px;
  color: var(--text-faint);
}
/* 自适应换行布局：宽屏上端口与配对码并排，窄屏（<约 290px 内容宽度）自动折成两行，
   避免手机端输入框被压缩到只剩两三个字符、端口与配对码占位符被截断。 */
.m-lan-form {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: 10px;
}
.m-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
  flex: 1 1 120px;
}
.m-field > span {
  padding-left: 2px;
  font-size: 11px;
  color: var(--text-faint);
}
.m-field-host {
  flex-basis: 100%;
}
.m-field-port {
  flex: 1 1 104px;
  min-width: 104px;
}
.m-field-code {
  flex: 1 1 156px;
  min-width: 156px;
}
.m-lan-form .lan-input {
  flex: none; /* 覆盖全局 input { flex: 1 }，否则在纵向 label 里会被拉高/压扁 */
  width: 100%;
  min-width: 0;
  height: 44px;
  padding: 0 12px;
  border-radius: 12px;
  font-size: 16px; /* 16px 避免 Android WebView 聚焦时自动放大 */
  background: var(--panel-2);
}
.m-lan-form .lan-input-code {
  letter-spacing: 0.22em;
}
/* 隐藏数字输入框的上下微调箭头：窄屏下它们会挤占输入区域，导致端口显示不全 */
.m-lan-form .lan-input[type='number'] {
  appearance: textfield;
  -moz-appearance: textfield;
}
.m-lan-form .lan-input[type='number']::-webkit-outer-spin-button,
.m-lan-form .lan-input[type='number']::-webkit-inner-spin-button {
  -webkit-appearance: none;
  margin: 0;
}
.m-pair-submit {
  flex: 1 1 100%;
  width: 100%;
  min-height: 44px !important;
  justify-content: center;
  border-radius: 12px;
  font-weight: 600;
}
.m-pair-wait {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  margin-top: 12px;
  padding: 11px 12px;
  border-radius: 12px;
  border: 1px solid var(--info-line);
  background: var(--info-bg);
  color: var(--text);
  font-size: 12px;
  line-height: 1.55;
}
.m-pair-wait .spinner {
  flex: none;
  margin-top: 3px;
}
.m-lan-error {
  margin: 10px 0 0;
  padding: 9px 11px;
  border-radius: 10px;
  border: 1px solid var(--danger-line);
  background: var(--danger-bg);
  color: var(--danger);
  font-size: 12px;
  line-height: 1.5;
  overflow-wrap: anywhere;
}

/* ---- P64 手机端内容源：卡片列表替代窄屏表格（API 可读、操作不挡） ---- */
.m-src-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.m-src-card {
  min-width: 0;
  padding: 12px 13px;
  border: 1px solid var(--line);
  border-radius: 14px;
  background: var(--panel-2);
}
.m-src-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
}
.m-src-title {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  min-width: 0;
}
.m-src-title b {
  font-size: 14px;
  font-weight: 700;
  line-height: 1.35;
  color: var(--text);
  overflow-wrap: anywhere;
}
.m-src-toggle {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--text-dim);
  white-space: nowrap;
}
.m-src-toggle input {
  width: 18px;
  height: 18px;
  accent-color: var(--accent);
}
.m-src-api {
  margin: 7px 0 0;
  padding: 7px 9px;
  border-radius: 9px;
  background: color-mix(in srgb, var(--bg) 55%, transparent);
  color: var(--text-dim);
  font-size: 11px;
  line-height: 1.5;
  overflow-wrap: anywhere;
  word-break: break-all;
  user-select: text;
  -webkit-user-select: text;
}
.m-src-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-top: 10px;
}
.m-src-lat {
  font-size: 11.5px;
  color: var(--text-faint);
}
.m-src-ops {
  display: flex;
  align-items: center;
  gap: 6px;
}
.m-src-ops .mini {
  min-height: 30px;
  padding: 0 12px;
}
@media (max-width: 640px) {
  .settings-page .sec {
    scroll-margin-top: 54px;
  }
  /* 窄窗口下 PC/通用表单也换行，避免端口与配对码输入框被压窄 */
  .lan-form:not(.m-lan-form) {
    flex-wrap: wrap;
  }
  .lan-form:not(.m-lan-form) .lan-input-host {
    flex: 1 1 100%;
  }
  .lan-form:not(.m-lan-form) .lan-input-port {
    flex: 1 1 92px;
    width: auto;
  }
  .lan-form:not(.m-lan-form) .lan-input-code {
    flex: 1 1 140px;
    width: auto;
  }
  .lan-form:not(.m-lan-form) .lan-primary {
    flex: 1 1 100%;
  }
}
</style>
