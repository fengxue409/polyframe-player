<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { Button as AButton, Progress as AProgress } from '@arco-design/web-vue'
import type {
  CacheMode,
  DanmakuSettings,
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
import type { UpdatePhase } from '../types'

const store = usePlayerStore()
const catalog = useCatalogStore()
const dm = useDanmakuStore()
const theme = useThemeStore()
const upd = useUpdateStore()
upd.init()

// ---- 设置分区目录（长页面锚点导航） ----
const SECTION_NAVS = [
  { id: 'sec-appearance', label: '外观' },
  { id: 'sec-runtime', label: '运行时与存储' },
  { id: 'sec-update', label: '软件更新' },
  { id: 'sec-sources', label: '内容源' },
  { id: 'sec-danmaku', label: '弹幕' },
  { id: 'sec-about', label: '关于' }
]
const pageEl = ref<HTMLElement | null>(null)
const activeSection = ref(SECTION_NAVS[0].id)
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

onMounted(() => {
  const host = pageEl.value?.closest('.content')
  scrollHost = host instanceof HTMLElement ? host : window
  scrollHost.addEventListener('scroll', trackSection, { passive: true })
  trackSection()
})

onBeforeUnmount(() => {
  scrollHost.removeEventListener('scroll', trackSection)
})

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

async function onOpenHistory(): Promise<void> {
  historyOpen.value = !historyOpen.value
  if (historyOpen.value && !upd.st.history.length) {
    try {
      await upd.loadHistory()
    } catch (e) {
      notify((e as Error).message)
    }
  }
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
type DownloadCfg = { connections: number; prefetchSlots: number }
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
      prefetchSlots: Math.min(4, Math.max(1, Math.round(downloadCfg.value.prefetchSlots || 1)))
    })) as DownloadCfg
    store.pushLog('info', `下载并发已保存：${downloadCfg.value.connections} 路（下一次起下载生效）`)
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
</script>

<template>
  <div ref="pageEl" class="settings-page">
    <div class="page-head">
      <div class="page-head-text">
        <h2>设置</h2>
        <p>外观、播放与缓存、更新通道、内容源与弹幕；左侧目录可直接跳到对应分区。</p>
      </div>
    </div>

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
              <div class="kv">
                <span class="k">libmpv</span>
                <span :class="store.mpvAvailable ? 'ok' : ''">{{ store.mpvDllPath || (store.mpvAvailable === false ? '不可用' : '未探测') }}</span>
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
              <div v-if="upd.st.phase === 'downloading' && upd.st.progress" class="upd-progress">
                <AProgress :percent="Math.max(0, upd.pct)" :show-text="false" :color="'var(--accent)'" />
                <span class="mono small">
                  {{ upd.pct >= 0 ? `${(upd.pct * 100).toFixed(0)}%` : '' }}
                  {{ (upd.st.progress.received / 1048576).toFixed(1) }}/{{ upd.st.progress.total ? (upd.st.progress.total / 1048576).toFixed(1) + ' MB' : '—' }}
                  · {{ fmtSpeed(upd.st.progress.speed) }}
                </span>
              </div>

              <details v-if="upd.st.latest && ['available', 'downloaded', 'restart-required'].includes(upd.st.phase) && upd.st.latest.notes" class="upd-notes">
                <summary>查看更新说明</summary>
                <pre class="notes-body">{{ upd.st.latest.notes }}</pre>
              </details>

              <div class="btn-row">
                <AButton size="small" :disabled="['checking', 'applying', 'restart-required'].includes(upd.st.phase) || upd.downloading" @click="upd.check()">
                  {{ upd.st.phase === 'checking' ? '检查中…' : '检查更新' }}
                </AButton>
                <AButton v-if="upd.st.phase === 'available'" size="small" @click="upd.download()">下载升级包</AButton>
                <button
                  v-if="upd.st.phase === 'downloaded'"
                  class="mini primary"
                  @click="upd.install()"
                >
                  一键升级到 {{ formatVersion(upd.st.pkg?.tag) }}
                </button>
                <button v-if="upd.st.phase === 'restart-required'" class="mini primary" @click="upd.install()">立即重启</button>
                <button v-if="upd.st.phase === 'error'" class="mini" @click="upd.st.pkg ? upd.install() : upd.st.error.includes('下载') ? upd.download() : upd.check()">
                  重试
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
                更新源为 GitHub Releases；直连不通时按下方通道逐个降级（镜像前缀 + 完整 GitHub URL），
                成功的通道会被记住、下次优先使用。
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
                <table>
                  <thead>
                    <tr>
                      <th>通道</th>
                      <th>前缀</th>
                      <th>延迟</th>
                      <th>结果</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-for="p in upd.probes" :key="p.id">
                      <td class="mono">{{ p.id }}</td>
                      <td class="mono dim small">{{ p.prefix || '（直连）' }}</td>
                      <td class="mono">{{ p.ok ? `${p.ms}ms` : '—' }}</td>
                      <td :class="p.ok ? 'good-text' : 'bad-text'">{{ p.ok ? '可用' : p.error ?? '不可用' }}</td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <h4 class="sub-title">历史版本（回退）</h4>
              <div class="btn-row tight-top">
                <button class="mini" :disabled="upd.historyLoading" @click="onOpenHistory">
                  {{ upd.historyLoading ? '加载中…' : historyOpen ? '收起' : '展开历史版本' }}
                </button>
              </div>
              <div v-if="historyOpen" class="table-wrap mt-3">
                <table>
                  <thead>
                    <tr>
                      <th>版本</th>
                      <th>发布时间</th>
                      <th class="col-ops">操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-for="r in upd.st.history" :key="r.tag">
                      <td class="mono">{{ formatVersion(r.tag) }}<span v-if="formatVersion(r.tag) === formatVersion(upd.st.currentVersion)" class="badge builtin-tag">当前</span></td>
                      <td class="mono">{{ fmtDate(r.publishedAt) }}</td>
                      <td class="col-ops">
                        <button class="mini danger" :disabled="['applying', 'restart-required'].includes(upd.st.phase) || upd.downloading" @click="upd.installVersion(r.tag)">下载此版本</button>
                      </td>
                    </tr>
                    <tr v-if="!upd.st.history.length">
                      <td colspan="3" class="dim small">没有可回退的版本（或加载失败）</td>
                    </tr>
                  </tbody>
                </table>
              </div>
              <p class="note foot">
                回退会把所选历史版本的{{ upd.formLabel === '便携版' ? '便携包替换当前程序' : '安装包静默重装' }}，用户数据不受影响。
              </p>
            </section>
          </div>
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
            <div v-if="catalog.sources.length" class="table-wrap mt-3">
              <table>
                <thead>
                  <tr>
                    <th class="col-name">名称</th>
                    <th>API</th>
                    <th class="col-lat">延迟</th>
                    <th class="col-en">启用</th>
                    <th class="col-ops">操作</th>
                  </tr>
                </thead>
                <tbody>
                  <tr v-for="s in catalog.sources" :key="s.id">
                    <td :title="s.name">{{ s.name }}<span v-if="s.builtin" class="badge builtin-tag">内置</span></td>
                    <td class="mono" :title="s.api">{{ s.api }}</td>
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
            <h3>PolyFrame Player</h3>
            <p class="dim small">
              PolyFrame Player v{{ upd.st.currentVersion || '0.1' }} · Windows 桌面端多源视频播放器 —— 多镜像带宽聚合（P2SP）+ 分片级缓存与预取 + 双播放内核（hls.js / libmpv）。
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
</style>
