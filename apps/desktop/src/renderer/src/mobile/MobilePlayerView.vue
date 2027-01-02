<script setup lang="ts">
/**
 * P60 Android 播放页：
 * - 竖屏：上方 16:9 舞台 + 下方影片信息/选集/片源；横屏：舞台铺满 + 覆盖控制条
 * - 主内核 exo：原生 Media3 ExoPlayer（SurfaceView 置于 WebView 下层，舞台区域透明）
 * - 兜底内核 hls：WebView 内 <video> + hls.js，解码失败/手动切换自动接管
 * - 弹幕层 DanmakuLayer 复用，exo 下由状态泵时钟驱动
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { DanmakuSettings } from '@polyframe/shared'
import { usePlayerStore } from '../stores/player'
import { useCatalogStore } from '../stores/catalog'
import { useHistoryStore } from '../stores/history'
import { useDanmakuStore } from '../stores/danmaku'
import { useLanStore } from '../stores/lan'
import {
  armSkipAuto,
  computeSkipPrompt,
  createSkipAutoState,
  nextAutoSkip,
  useSkipStore
} from '../stores/skip'
import DanmakuLayer from '../components/DanmakuLayer.vue'

const emit = defineEmits<{ (e: 'back'): void }>()

const store = usePlayerStore()
const catalog = useCatalogStore()
const history = useHistoryStore()
const dm = useDanmakuStore()
const lan = useLanStore()
const skip = useSkipStore()
/** 片头片尾自动跳过状态（每集起播重置，见 stores/skip.ts） */
const skipAuto = createSkipAutoState()

function fmtLanBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  let v = n
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i++
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`
}

/** 局域网加速提示：仅在本次运行确实命中过电脑缓存时出现，与设置页统计同源 */
const lanAccelNote = computed(() => {
  const cache = lan.status?.cache
  if (!cache || !lan.config?.autoCacheAccel || cache.hits <= 0) return ''
  return `局域网加速中 · 命中 ${cache.hits} 次 · 已省 ${fmtLanBytes(cache.bytesSaved)}`
})

const stageEl = ref<HTMLDivElement | null>(null)
const videoEl = ref<HTMLVideoElement | null>(null)
const dmLayer = ref<InstanceType<typeof DanmakuLayer> | null>(null)

const RATES = [0.5, 0.75, 1, 1.25, 1.5, 2, 2.5, 3]
const landscape = ref(window.innerWidth > window.innerHeight)
const controlsVisible = ref(true)
let controlsTimer: number | null = null
const sheet = ref<'episodes' | 'sources' | 'quality' | 'speed' | 'danmaku' | 'skip' | null>(null)
const switching = ref(false)
const actionError = ref('')
const seekFlash = ref('')
let seekFlashTimer: number | null = null
const tvHint = ref('')
let tvHintTimer: number | null = null
/** 打开播放页时在上方提示 5 秒：视频内的广告不可信 */
const AD_WARNING_MS = 5000
const adWarning = ref(false)
let adWarningTimer: number | null = null
function showAdWarning(): void {
  adWarning.value = true
  if (adWarningTimer !== null) window.clearTimeout(adWarningTimer)
  adWarningTimer = window.setTimeout(() => {
    adWarningTimer = null
    adWarning.value = false
  }, AD_WARNING_MS)
}

const ctx = computed(() => catalog.playCtx)
const queue = computed(() => catalog.queue)
const queueIndex = computed(() => catalog.queueIndex)
const currentEpName = computed(() => catalog.currentEpisode?.name ?? ctx.value?.subtitle ?? '')
const episodes = computed(() => queue.value)
const sources = computed(() => ctx.value?.sources ?? [])
const groups = computed(() => ctx.value?.groups ?? [])
const groupIndex = computed(() => ctx.value?.groupIndex ?? 0)
const exo = computed(() => store.exoState)
const isExo = computed(() => store.engine === 'exo')

const videoDuration = ref(0)
const playPos = ref(0)
const playDur = ref(0)
let pendingSeekUi: { pos: number; seekId: number } | null = null

const durationNow = computed(() => {
  if (isExo.value) {
    const d = exo.value?.duration ?? 0
    return Number.isFinite(d) && d > 0 ? d : playDur.value
  }
  return videoDuration.value || playDur.value
})

const posNow = computed(() => {
  if (isExo.value) {
    if (pendingSeekUi && (exo.value?.seekId ?? 0) === pendingSeekUi.seekId) return pendingSeekUi.pos
    return playPos.value
  }
  return playPos.value
})

const pausedNow = computed(() => {
  if (isExo.value) {
    const s = exo.value
    return !s || s.paused || !s.playing
  }
  const v = videoEl.value
  return !v || v.paused
})

const bufferingNow = computed(() => {
  if (isExo.value) return !!exo.value?.buffering || (store.playing && !exo.value?.playing && !exo.value?.paused)
  const v = videoEl.value
  return store.playing && !!v && v.readyState < 3 && !v.paused
})

const errorText = computed(() => store.playerError || actionError.value || exo.value?.error || '')

// 电视/投影仪：出错时把焦点落到错误面板的「重试」上，避免遥控器无处可点
watch(errorText, (msg) => {
  if (!msg || document.documentElement.dataset.tv !== '1' || sheet.value) return
  void nextTick(() => {
    const btn = document.querySelector<HTMLElement>('.m-player-error button')
    btn?.focus({ preventScroll: true })
  })
})

function fmtDur(sec: number): string {
  const s = Math.max(0, Math.floor(sec || 0))
  const h = Math.floor(s / 3600)
  const m = Math.floor((s % 3600) / 60)
  const ss = s % 60
  const mmss = `${String(m).padStart(2, '0')}:${String(ss).padStart(2, '0')}`
  return h > 0 ? `${h}:${mmss}` : mmss
}

// ---- 片头片尾跳过 ----
const skipSeriesTitle = computed(() => {
  const c = catalog.playCtx
  if (!c) return ''
  if (!catalog.queue.length && !c.api && !c.vodId && !c.historyKey) return ''
  return c.title || ''
})
const skipRule = computed(() => skip.ruleFor(skipSeriesTitle.value))
const skipPrompt = computed(() =>
  skip.settings.enabled ? computeSkipPrompt(posNow.value, durationNow.value, skipRule.value) : null
)
const skipActionLabel = computed(() => (skipPrompt.value?.kind === 'outro' ? '跳过片尾' : '跳过片头'))
const skipCanCaptureIntro = computed(() => {
  const dur = durationNow.value
  const pos = currentTimeNow()
  return dur > 0 && pos >= 1 && pos < dur - 1
})
const skipCanCaptureOutro = computed(() => {
  const dur = durationNow.value
  const pos = currentTimeNow()
  return dur > 0 && dur - pos >= 1 && dur - pos < dur
})

function resetSkipAuto(startAt: number): void {
  Object.assign(skipAuto, createSkipAutoState())
  armSkipAuto(skipAuto, startAt)
}

function onSkipInput(kind: 'intro' | 'outro', ev: Event): void {
  const raw = Number((ev.target as HTMLInputElement).value)
  const val = Number.isFinite(raw) ? Math.min(3600, Math.max(0, Math.round(raw))) : 0
  skip.setRule(skipSeriesTitle.value || undefined, { [kind]: val })
}

function onSkipToggle(key: 'enabled' | 'auto'): void {
  skip.saveGlobal({ [key]: !skip.settings[key] })
}

function captureSkip(kind: 'intro' | 'outro'): void {
  const dur = durationNow.value
  if (!(dur > 0)) return
  const pos = Math.max(0, currentTimeNow())
  if (kind === 'intro') {
    const v = Math.round(pos)
    if (v < 1 || v >= dur - 1) return
    skip.setRule(skipSeriesTitle.value || undefined, { intro: v })
    flashSeek(`片头结束已设为 ${fmtDur(v)}`)
  } else {
    const remain = Math.round(dur - pos)
    if (remain < 1 || remain >= dur) return
    skip.setRule(skipSeriesTitle.value || undefined, { outro: remain })
    flashSeek(`片尾时长已设为 ${fmtDur(remain)}`)
  }
}

async function performSkip(kind: 'intro' | 'outro'): Promise<void> {
  const dur = durationNow.value
  if (!(dur > 0)) return
  if (kind === 'intro') {
    const target = Math.min(skipRule.value.intro, Math.max(0, dur - 0.05))
    if (target <= 0) return
    await commitSeek(target)
    flashSeek(`已跳过片头 · ${fmtDur(target)}`)
    return
  }
  if (catalog.nextEpisode && !switching.value) {
    flashSeek('已跳过片尾 · 下一集')
    await onNext()
    return
  }
  await commitSeek(Math.max(0, dur - 0.05))
  flashSeek('已跳过片尾')
}

function onSkipClick(): void {
  const p = skipPrompt.value
  if (p) void performSkip(p.kind)
}

function runAutoSkip(pos: number, dur: number): void {
  if (!skip.settings.enabled || !skip.settings.auto) return
  const action = nextAutoSkip(skipAuto, pos, dur, skipRule.value)
  if (action) void performSkip(action.kind)
}

function flashSeek(text: string): void {
  seekFlash.value = text
  if (seekFlashTimer) window.clearTimeout(seekFlashTimer)
  seekFlashTimer = window.setTimeout(() => (seekFlash.value = ''), 900)
}

function seekBy(delta: number): void {
  flashSeek(`${delta > 0 ? '快进' : '快退'} ${Math.abs(delta)} 秒`)
  void commitSeek(currentTimeNow() + delta)
}

// ---- 进度上报与历史 ----
let lastReport = 0
function reportProgress(position: number, duration: number): void {
  void catalog.reportProgress(position, duration)
  void history.updateProgress(position, duration)
}

function flushProgress(): void {
  if (isExo.value) {
    const s = exo.value
    if (s && s.timePos != null && s.duration > 0) reportProgress(s.timePos, s.duration)
    return
  }
  const v = videoEl.value
  if (v && Number.isFinite(v.duration) && v.duration > 0) {
    lastReport = Date.now()
    reportProgress(v.currentTime, v.duration)
  }
}

function currentTimeNow(): number {
  if (isExo.value) return exo.value?.timePos ?? 0
  const t = videoEl.value?.currentTime ?? 0
  return Number.isFinite(t) ? t : 0
}

const dmContext = computed<{ title: string; episode: string } | null>(() => {
  if (catalog.queueTitle) {
    const ep = catalog.queue[catalog.queueIndex]
    return { title: catalog.queueTitle, episode: ep?.name ?? '' }
  }
  const t = store.tasks.find((x) => x.id === store.sourceTaskId)
  if (t?.title) return { title: t.title, episode: '' }
  return null
})

const mediaDuration = computed(() => {
  if (isExo.value) return exo.value?.duration && exo.value.duration > 0 ? exo.value.duration : 0
  return videoDuration.value
})

type DmStatus = { kind: 'info' | 'warn' | 'err' | 'busy'; text: string; action?: string; act?: 'settings' | 'picker' }
const dmStatus = computed<DmStatus | null>(() => {
  if (!dm.settings.enabled) return null
  if (dm.errorKind === 'no_credentials') {
    return { kind: 'warn', text: '未配置弹弹play 凭据，仅显示本地弹幕', action: '去配置', act: 'settings' }
  }
  if (dm.errorKind === 'no_match') {
    return { kind: 'warn', text: dm.error || '未匹配到弹幕库条目', action: '手动指定', act: 'picker' }
  }
  if (dm.errorKind) return { kind: 'err', text: dm.error || '弹幕加载失败' }
  if (dm.loading) return { kind: 'busy', text: '加载弹幕…' }
  if (dm.itemCount === 0) {
    return dm.hasCredentials
      ? { kind: 'info', text: '暂无弹幕' }
      : { kind: 'info', text: '暂无弹幕（未配置弹弹play 凭据）', action: '去配置', act: 'settings' }
  }
  return null
})

function onDmStatusAct(): void {
  if (dmStatus.value?.act === 'picker') {
    dmLayer.value?.openPicker()
    return
  }
  if (dmStatus.value?.act === 'settings') store.go('settings')
}

function dmActive(): boolean {
  return dm.settings.enabled
}

async function toggleDanmaku(): Promise<void> {
  await dm.saveSettings({ enabled: !dm.settings.enabled })
}

// 弹幕频道绑定（与桌面 PlayerView 同构）
watch(
  [dmContext, () => store.online, () => dm.settings.provider] as const,
  async ([c, online]) => {
    if (!c || !online) return
    await dm.openChannel(c.title, c.episode || undefined)
    if (dm.channelId) await dm.fetch(mediaDuration.value || undefined)
  },
  { immediate: true }
)

// 起播打点：记录历史（MobilePlayerView 是 v-if 挂载，必须 immediate 补一次）
watch(
  () => store.playSeq,
  () => {
    const lp = store.lastPlay
    if (!lp) return
    const t = store.tasks.find((x) => x.id === lp.taskId)
    const cur = catalog.currentEpisode
    if (cur?.url !== lp.url && (catalog.playCtx?.historyKey || catalog.playCtx?.title !== (t?.title || lp.title))) {
      catalog.setLooseContext(t?.title || lp.title || '', '本地任务')
    }
    const c = catalog.playCtx
    const resumedFromUrl = c?.resumedFromUrl
    if (c && resumedFromUrl) c.resumedFromUrl = undefined
    void history.record({
      title: c?.title || t?.title || lp.title || '未命名',
      episodeName: c?.subtitle ?? '',
      episodeUrl: lp.url,
      siteName: c?.siteName ?? '',
      api: c?.api,
      vodId: c?.vodId,
      historyKey: c?.historyKey,
      resumedFromUrl,
      poster: c?.poster,
      groups: c?.groups?.length ? c.groups : undefined,
      groupIndex: c?.groupIndex ?? 0
    })
    void catalog.syncPlaySources()
    void catalog.probePlaySources()
    void catalog.syncPlaySeasons()
  },
  { immediate: true, flush: 'post' }
)

// ---- ExoPlayer 表面矩形同步 ----
let rectRaf = 0
async function syncRectNow(): Promise<void> {
  if (!isExo.value || !stageEl.value) return
  const api = window.polyframe
  if (!api?.exoAttach) return
  const r = stageEl.value.getBoundingClientRect()
  if (r.width < 2 || r.height < 2) return
  await api
    .exoAttach({
      x: r.left,
      y: r.top,
      w: r.width,
      h: r.height,
      dpr: window.devicePixelRatio || 1
    })
    .catch((error) => console.warn('[exo-attach]', error))
}

function scheduleRect(): void {
  if (rectRaf) return
  rectRaf = requestAnimationFrame(() => {
    rectRaf = 0
    void syncRectNow()
  })
}

let stageRo: ResizeObserver | null = null
function onWindowResize(): void {
  landscape.value = window.innerWidth > window.innerHeight
  scheduleRect()
}

async function detachSurface(): Promise<void> {
  await window.polyframe?.exoDetach?.().catch(() => {})
}

// ---- 起播 / 换内核 ----
let starting = false
let exoFallbackUrl = ''

async function startPlayback(startAtOverride?: number): Promise<void> {
  if (starting) return
  if (!store.url.trim()) {
    store.playerError = '请输入播放地址'
    return
  }
  starting = true
  store.pendingPlay = false
  actionError.value = ''
  try {
    const pending = catalog.pendingSeek > 0 ? catalog.pendingSeek : 0
    const startAt = startAtOverride ?? pending
    resetSkipAuto(startAt)
    if (isExo.value) {
      catalog.pendingSeek = 0
      await nextTick()
      await syncRectNow()
      await store.playExo(store.url, startAt)
      if (startAt > 0) dmLayer.value?.seek(startAt)
      return
    }
    catalog.pendingSeek = 0
    await nextTick()
    const v = videoEl.value
    if (!v) {
      store.playerError = '视频元素尚未就绪'
      return
    }
    await store.play(v, 0)
    try {
      v.playbackRate = store.playbackRate
    } catch {
      /* ignore */
    }
    if (startAt > 0 && Number.isFinite(v.duration) && startAt < v.duration) {
      v.currentTime = startAt
      dmLayer.value?.seek(startAt)
    }
  } finally {
    starting = false
  }
}

async function switchEngineAndResume(target: 'exo' | 'hls', persist = true): Promise<void> {
  if (store.engine === target) return
  const pos = currentTimeNow()
  actionError.value = ''
  sheet.value = null
  flushProgress()
  await store.switchEngine(target, videoEl.value ?? undefined, persist)
  await nextTick()
  if (target === 'exo') {
    await syncRectNow()
  } else {
    await detachSurface()
  }
  await startPlayback(pos > 1 ? pos : 0)
}

// 跨页起播：pendingPlay 置位时启动（含首次挂载）
watch(
  () => store.pendingPlay,
  (pending) => {
    if (pending) void startPlayback()
  },
  { immediate: true, flush: 'post' }
)

// ---- Exo 状态泵：进度、连播、进度上报、失败回退 hls ----
watch(
  () => store.exoState,
  (s, prev) => {
    if (!s || !isExo.value) return
    if (pendingSeekUi && s.seekId !== pendingSeekUi.seekId) pendingSeekUi = null
    if (!s.seeking) playPos.value = s.timePos
    if (s.duration > 0) playDur.value = s.duration
    if (s.playing && !s.paused && !s.eof) store.notifyPlaybackStarted()
    if (s.eof && (prev?.loadId !== s.loadId || !prev?.eof)) {
      flushProgress()
      store.endPlayback()
      if (catalog.nextEpisode) void catalog.playNext().catch(() => {})
      return
    }
    if (s.playing && !s.paused && !s.seeking && !s.eof) runAutoSkip(s.timePos, s.duration)
    if (s.error && exoFallbackUrl !== store.url) {
      exoFallbackUrl = store.url
      store.pushLog('warn', `ExoPlayer 播放失败（${s.error}），自动回退 hls.js 内核`)
      void switchEngineAndResume('hls', false)
      return
    }
    const now = Date.now()
    if (now - lastReport >= 5000 && s.playing && !s.paused && !s.seeking) {
      lastReport = now
      reportProgress(s.timePos, s.duration)
    }
  }
)

// 手动回退/切换后清掉 exo 错误，避免下次起播立刻误判
watch(
  () => store.url,
  () => {
    actionError.value = ''
    exoFallbackUrl = ''
  }
)

// hls 倍速跟随
watch(
  () => store.playbackRate,
  (rate) => {
    const v = videoEl.value
    if (!isExo.value && v) {
      try {
        v.playbackRate = rate
      } catch {
        /* ignore */
      }
    }
  }
)

// 弹幕/进度 UI 同步（hls）
function onTimeUpdate(ev: Event): void {
  if (isExo.value) return
  const v = ev.target as HTMLVideoElement
  playPos.value = Number.isFinite(v.currentTime) ? v.currentTime : 0
  if (Number.isFinite(v.duration) && v.duration > 0) {
    playDur.value = v.duration
    videoDuration.value = v.duration
  }
  if (!v.paused && !v.seeking) runAutoSkip(v.currentTime, v.duration)
  store.flushWatchProgress(false)
  const now = Date.now()
  if (now - lastReport >= 5000 && !v.paused) {
    lastReport = now
    reportProgress(v.currentTime, v.duration)
  }
}

function onCanPlay(): void {
  const v = videoEl.value
  if (!v) return
  if (store.playbackRate !== 1) {
    try {
      v.playbackRate = store.playbackRate
    } catch {
      /* ignore */
    }
  }
  videoDuration.value = Number.isFinite(v.duration) && v.duration > 0 ? v.duration : 0
}

function onPlaying(): void {
  store.notifyPlaybackStarted()
}

function onEnded(): void {
  if (isExo.value) return
  flushProgress()
  store.endPlayback()
  if (catalog.nextEpisode) void catalog.playNext().catch(() => {})
}

function onVideoError(): void {
  if (isExo.value) return
  const v = videoEl.value
  const err = v?.error
  if (err && err.code !== MediaError.MEDIA_ERR_ABORTED) {
    actionError.value = `hls.js 播放失败：${err.message || '无法解码当前片源'}，可切换回 ExoPlayer 重试`
  }
}

function onSeeking(ev: Event): void {
  if (isExo.value) return
  const v = ev.target as HTMLVideoElement
  dmLayer.value?.seek(v.currentTime)
}

// 重新上屏 / 切页回来时刷新舞台矩形
watch(
  () => store.route,
  (r) => {
    if (r === 'player') {
      void nextTick(syncRectNow)
      void catalog.syncPlaySources()
      void catalog.syncPlaySeasons()
    }
  }
)

watch(
  () => store.engine,
  () => {
    void nextTick(() => {
      scheduleRect()
      if (isExo.value) void syncRectNow()
    })
  }
)

// ---- 控制条自动隐藏 ----
function showControls(): void {
  controlsVisible.value = true
  if (controlsTimer) window.clearTimeout(controlsTimer)
  const tick = (): void => {
    if (pausedNow.value || sheet.value) return
    controlsVisible.value = false
    // 隐藏时释放控制条内焦点，避免下一次遥控按键仍落在不可见控件上
    const active = document.activeElement as HTMLElement | null
    if (active && active.closest('.m-player-controls')) active.blur()
  }
  controlsTimer = window.setTimeout(tick, 3600)
}

function toggleControls(): void {
  controlsVisible.value = !controlsVisible.value
  if (controlsVisible.value) showControls()
  else if (controlsTimer) window.clearTimeout(controlsTimer)
}

// ---- 播放控制 ----
async function togglePlay(): Promise<void> {
  actionError.value = ''
  if (isExo.value) {
    await store.exoTogglePause()
    return
  }
  const v = videoEl.value
  if (!v) {
    await startPlayback()
    return
  }
  if (v.paused) await v.play().catch((e: Error) => (actionError.value = `播放失败：${e.message}`))
  else v.pause()
  showControls()
}

async function commitSeek(target: number): Promise<void> {
  const dur = durationNow.value
  if (!(dur > 0)) return
  const t = Math.min(Math.max(0, target), Math.max(0, dur - 0.05))
  if (isExo.value) {
    const seekId = exo.value?.seekId ?? 0
    pendingSeekUi = { pos: t, seekId }
    playPos.value = t
    dmLayer.value?.seek(t)
    await store.exoSeekTo(t)
  } else {
    const v = videoEl.value
    if (v) v.currentTime = t
    playPos.value = t
    dmLayer.value?.seek(t)
  }
  showControls()
}

function onSeekChange(ev: Event): void {
  const val = Number((ev.target as HTMLInputElement).value)
  if (Number.isFinite(val)) void commitSeek(val)
}

function onSeekInput(ev: Event): void {
  const val = Number((ev.target as HTMLInputElement).value)
  if (Number.isFinite(val)) playPos.value = val
}

async function onPrev(): Promise<void> {
  if (queueIndex.value <= 0) return
  flushProgress()
  switching.value = true
  actionError.value = ''
  try {
    await catalog.playAt(queueIndex.value - 1, true)
  } catch (e) {
    actionError.value = (e as Error).message
  } finally {
    switching.value = false
    showControls()
  }
}

async function onNext(): Promise<void> {
  if (!catalog.nextEpisode) return
  flushProgress()
  switching.value = true
  actionError.value = ''
  try {
    await catalog.playNext()
  } catch (e) {
    actionError.value = (e as Error).message
  } finally {
    switching.value = false
    showControls()
  }
}

/** 结束播放：落进度 → 停播 → 清空播放上下文 → 返回来源页 */
function onEndPlayback(): void {
  flushProgress()
  store.stop()
  catalog.clearQueue()
  store.playerError = ''
  store.sourceTaskId = ''
  store.lastPlay = null
  store.url = ''
  emit('back')
}

async function pickEpisode(i: number): Promise<void> {
  if (switching.value || i < 0 || i >= episodes.value.length) return
  flushProgress()
  switching.value = true
  actionError.value = ''
  try {
    const started = await catalog.playAt(i, true)
    if (!started) {
      // 同一集停住：直接续播
      if (isExo.value) {
        if (exo.value?.paused) await store.exoTogglePause()
      } else if (videoEl.value?.paused) await videoEl.value.play().catch(() => {})
    }
    sheet.value = null
  } catch (e) {
    actionError.value = (e as Error).message
  } finally {
    switching.value = false
  }
}

/** 片源上的视频数量标签（探测到的该片源剧集/视频数） */
function sourceEpisodeLabel(src: { api: string; vodId: string }): string {
  const p = catalog.sourceProbes[`${src.api}|${src.vodId}`]
  if (!p?.ok || !p.episodeCount) return ''
  return `${p.episodeCount} 集`
}

async function pickSource(idx: number): Promise<void> {
  if (idx === (ctx.value?.sourceIndex ?? 0) || switching.value) return
  flushProgress()
  switching.value = true
  actionError.value = ''
  try {
    await catalog.switchPlaySource(idx)
    void catalog.probePlaySources()
    sheet.value = null
  } catch (e) {
    actionError.value = (e as Error).message
  } finally {
    switching.value = false
  }
}

async function pickGroup(gi: number): Promise<void> {
  if (gi === groupIndex.value || switching.value) return
  flushProgress()
  switching.value = true
  actionError.value = ''
  try {
    await catalog.switchPlayGroup(gi)
    sheet.value = null
  } catch (e) {
    actionError.value = (e as Error).message
  } finally {
    switching.value = false
  }
}

async function pickRate(rate: number): Promise<void> {
  await store.setPlaybackRate(rate)
  if (!isExo.value && videoEl.value) {
    try {
      videoEl.value.playbackRate = rate
    } catch {
      /* ignore */
    }
  }
  sheet.value = null
}

// 轨道/清晰度（exo）
interface TrackRow {
  id: string
  label: string
  selected: boolean
}
function tracksOf(kind: 'video' | 'audio' | 'text'): TrackRow[] {
  const list = (exo.value?.tracks ?? []).filter((t) => t.kind === kind)
  return list.map((t) => ({ id: t.id, label: t.label, selected: t.selected }))
}
const videoTracks = computed(() => tracksOf('video'))
const audioTracks = computed(() => tracksOf('audio'))
const textTracks = computed(() => tracksOf('text'))

async function selectTrack(kind: 'video' | 'audio' | 'text', id: string): Promise<void> {
  await store.exoSelectTrack(kind, id).catch((e: Error) => (actionError.value = e.message))
}

const rateLabel = computed(() => `${store.playbackRate}x`)
const qualityLabel = computed(() => {
  if (!isExo.value) return '自适应'
  const sel = videoTracks.value.find((t) => t.selected)
  return sel?.label || (videoTracks.value.length > 1 ? '自动' : '原画')
})

function openDmPicker(): void {
  dmLayer.value?.openPicker()
}

// PiP / 横屏
async function onEnterPip(): Promise<void> {
  const ok = await window.polyframe?.enterPip?.().catch(() => false)
  if (!ok) actionError.value = '当前设备不支持画中画'
}

async function toggleOrientation(): Promise<void> {
  const target: 'portrait' | 'landscape' = landscape.value ? 'portrait' : 'landscape'
  await window.polyframe?.setOrientation?.(target).catch(() => {})
  // 部分 ROM 需要等待旋转完成；这里主动重算一次兜底
  window.setTimeout(() => {
    landscape.value = window.innerWidth > window.innerHeight
    scheduleRect()
  }, 260)
}

// ---- 手势：单击显隐控制、双击播放/暂停、横滑快进快退 ----
let tapTimer: number | null = null
let lastTapAt = 0
let pointerState: { x: number; y: number; at: number } | null = null

function onPointerDown(ev: PointerEvent): void {
  pointerState = { x: ev.clientX, y: ev.clientY, at: performance.now() }
}

function onPointerUp(ev: PointerEvent): void {
  const start = pointerState
  pointerState = null
  if (!start) return
  const dx = ev.clientX - start.x
  const dy = ev.clientY - start.y
  const dt = performance.now() - start.at
  if (Math.abs(dx) > 44 && Math.abs(dx) > Math.abs(dy)) {
    const dur = durationNow.value
    if (dur > 0) {
      const delta = (dx / Math.max(1, stageEl.value?.clientWidth ?? window.innerWidth)) * Math.min(dur, 600)
      const target = currentTimeNow() + delta
      flashSeek(`${delta > 0 ? '快进' : '快退'} ${Math.abs(Math.round(delta))}s`)
      void commitSeek(target)
    }
    return
  }
  if (Math.abs(dx) < 12 && Math.abs(dy) < 12 && dt < 350) {
    const now = performance.now()
    if (now - lastTapAt < 300) {
      lastTapAt = 0
      if (tapTimer) {
        window.clearTimeout(tapTimer)
        tapTimer = null
      }
      void togglePlay()
      return
    }
    lastTapAt = now
    if (tapTimer) window.clearTimeout(tapTimer)
    tapTimer = window.setTimeout(() => {
      tapTimer = null
      toggleControls()
    }, 280)
  }
}

// ---- 弹幕发送 ----
const dmInput = ref('')
const dmMode = ref<'scroll' | 'top' | 'bottom'>('scroll')
const dmColor = ref('#FFFFFF')
const dmSending = ref(false)
const dmQuick = ref(false)

watch(sheet, (s) => {
  if (s !== 'danmaku') dmQuick.value = false
})

function setDmNum(key: 'opacity' | 'fontScale' | 'speed' | 'density', ev: Event): void {
  const v = Number((ev.target as HTMLInputElement).value)
  if (Number.isFinite(v)) void dm.saveSettings({ [key]: v } as Partial<DanmakuSettings>)
}

function toggleDmField(key: 'showSendBar' | 'blockScroll' | 'blockTop' | 'blockBottom'): void {
  void dm.saveSettings({ [key]: !dm.settings[key] } as Partial<DanmakuSettings>)
}

async function onSendDanmaku(): Promise<void> {
  const text = dmInput.value.trim()
  if (!text || dmSending.value) return
  dmSending.value = true
  dm.sendFeedback = ''
  try {
    const item = await dm.send(text, currentTimeNow(), dmMode.value, dmColor.value, null)
    if (item) {
      dmLayer.value?.push(item)
      dmInput.value = ''
    } else {
      actionError.value = `弹幕未发送：${dm.sendFeedback}`
    }
  } finally {
    dmSending.value = false
  }
}

// 画中画退出后重新对齐原生表面
function onPipEvent(ev: Event): void {
  const inPip = !!(ev as CustomEvent<boolean>).detail
  if (!inPip) {
    landscape.value = window.innerWidth > window.innerHeight
    window.setTimeout(() => void syncRectNow(), 120)
  }
}

let pipListener: ((ev: Event) => void) | null = null
let tvKeyListener: ((ev: Event) => void) | null = null
let tvBackListener: ((ev: Event) => void) | null = null
let tvActivityListener: (() => void) | null = null

/** P76：遥控器按键（非控制条聚焦态）——左右快进快退、OK 播放/暂停、上下唤出控制条 */
function onTvKey(ev: Event): void {
  const key = (ev as CustomEvent<{ key?: string }>).detail?.key
  if (!key) return
  if (key === 'left' || key === 'right') {
    tvHint.value = ''
    seekBy(key === 'left' ? -10 : 10)
    return
  }
  if (key === 'ok' || key === 'playpause') {
    void togglePlay()
    return
  }
  if (key === 'play') {
    if (pausedNow.value) void togglePlay()
    return
  }
  if (key === 'pause') {
    if (!pausedNow.value) void togglePlay()
    return
  }
  if (key === 'next') {
    void onNext()
    return
  }
  if (key === 'prev') {
    void onPrev()
    return
  }
  if (key === 'up' || key === 'down') {
    tvHint.value = ''
    showControls()
    void nextTick(() => {
      const root = document.querySelector('.m-player-controls')
      root?.querySelector<HTMLElement>('.m-big-btn')?.focus()
    })
  }
}

/** 返回键：先收起选集/片源弹层，再收起控制条，最后才退出播放 */
function onTvBack(ev: Event): void {
  if (sheet.value) {
    sheet.value = null
    ev.preventDefault()
    return
  }
  if (document.documentElement.dataset.tv !== '1') return
  const active = document.activeElement as HTMLElement | null
  if (controlsVisible.value || (active && active.closest('.m-player-controls'))) {
    controlsVisible.value = false
    if (controlsTimer) {
      window.clearTimeout(controlsTimer)
      controlsTimer = null
    }
    if (active && active.closest('.m-player-controls')) active.blur()
    ev.preventDefault()
  }
}

onMounted(() => {
  document.documentElement.dataset.route = 'player'
  lan.init()
  landscape.value = window.innerWidth > window.innerHeight
  window.addEventListener('resize', onWindowResize)
  window.addEventListener('orientationchange', onWindowResize)
  if (stageEl.value) {
    stageRo = new ResizeObserver(scheduleRect)
    stageRo.observe(stageEl.value)
  }
  pipListener = onPipEvent
  window.addEventListener('pf-pip', pipListener)
  tvKeyListener = onTvKey
  window.addEventListener('pf-tv-key', tvKeyListener)
  tvBackListener = onTvBack
  window.addEventListener('pf-back-request', tvBackListener)
  // 遥控焦点在控制条内操作时持续重置自动隐藏计时
  tvActivityListener = () => {
    if (controlsVisible.value) showControls()
  }
  window.addEventListener('pf-player-activity', tvActivityListener)
  void nextTick(() => {
    scheduleRect()
    if (isExo.value) void syncRectNow()
  })
  if (store.engine === 'exo') void syncRectNow()
  showAdWarning()
  showControls()
  landscape.value = window.innerWidth > window.innerHeight
  if (document.documentElement.dataset.tv === '1') {
    tvHint.value = '左右键快进 / 快退 10 秒 · OK 播放 / 暂停 · 上下键呼出控制条'
    tvHintTimer = window.setTimeout(() => (tvHint.value = ''), 4500)
  }
})

onBeforeUnmount(() => {
  lan.stop()
  window.removeEventListener('resize', onWindowResize)
  window.removeEventListener('orientationchange', onWindowResize)
  if (pipListener) window.removeEventListener('pf-pip', pipListener)
  if (tvKeyListener) window.removeEventListener('pf-tv-key', tvKeyListener)
  if (tvBackListener) window.removeEventListener('pf-back-request', tvBackListener)
  if (tvActivityListener) window.removeEventListener('pf-player-activity', tvActivityListener)
  stageRo?.disconnect()
  stageRo = null
  if (rectRaf) cancelAnimationFrame(rectRaf)
  if (controlsTimer) window.clearTimeout(controlsTimer)
  if (tapTimer) window.clearTimeout(tapTimer)
  if (seekFlashTimer) window.clearTimeout(seekFlashTimer)
  if (tvHintTimer) window.clearTimeout(tvHintTimer)
  if (adWarningTimer !== null) window.clearTimeout(adWarningTimer)
  flushProgress()
  store.stop()
  void detachSurface()
  window.polyframe?.setOrientation?.('auto').catch(() => {})
  dmLayer.value?.reset()
  if (document.documentElement.dataset.route === 'player') delete document.documentElement.dataset.route
})
</script>

<template>
  <div class="m-player" :class="{ 'is-landscape': landscape }">
    <!-- 舞台：exo 模式下保持透明，让下层原生 SurfaceView 透出 -->
    <div ref="stageEl" class="m-player-stage" :class="{ 'is-hls': !isExo }">
      <video
        v-if="!isExo"
        ref="videoEl"
        class="m-player-video"
        playsinline
        webkit-playsinline
        preload="metadata"
        @timeupdate="onTimeUpdate"
        @durationchange="onCanPlay"
        @canplay="onCanPlay"
        @playing="onPlaying"
        @ended="onEnded"
        @error="onVideoError"
        @seeking="onSeeking"
      ></video>

      <DanmakuLayer ref="dmLayer" :video="isExo ? null : videoEl" :duration="mediaDuration" />

      <!-- 打开播放页时在上方提示 5 秒：视频内的广告不可信 -->
      <div v-if="adWarning" class="m-ad-warning" role="alert">
        <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true">
          <path d="M12 2.6 2.2 20.2h19.6L12 2.6Z" fill="currentColor" />
          <path d="M12 9v5.2" stroke="#2b1b00" stroke-width="2.2" stroke-linecap="round" />
          <circle cx="12" cy="17.1" r="1.2" fill="#2b1b00" />
        </svg>
        <span>视频内所有广告均不可信，请勿轻信</span>
      </div>

      <!-- 手势层 -->
      <div class="m-tap-layer" @pointerdown="onPointerDown" @pointerup="onPointerUp"></div>

      <!-- 缓冲/切换提示 -->
      <div v-if="bufferingNow || switching" class="m-stage-hint">
        <span class="spinner" aria-hidden="true"></span>
        <span>{{ switching ? '正在切换…' : '缓冲中…' }}</span>
      </div>
      <div v-else-if="seekFlash" class="m-stage-hint">{{ seekFlash }}</div>
      <div v-else-if="tvHint" class="m-stage-hint is-tv-hint">{{ tvHint }}</div>

      <!-- 片头/片尾跳过：手动模式在片头/片尾区间显示；自动模式会直接跳过 -->
      <button
        v-if="skipPrompt && !errorText"
        class="m-skip-prompt"
        :class="skipPrompt.kind"
        @pointerdown.stop
        @click.stop="onSkipClick"
      >
        <span>{{ skipActionLabel }}</span>
        <b>{{ fmtDur(skipPrompt.remain) }}</b>
      </button>

      <!-- 出错面板：横屏/电视下 .m-player-body 被隐藏，错误与重试必须在舞台上可见 -->
      <div v-if="errorText" class="m-player-error" role="alert">
        <strong>播放遇到问题</strong>
        <p>{{ errorText }}</p>
        <div class="m-player-error-ops">
          <button class="btn sm primary" data-tv-autofocus="1" @click="startPlayback(currentTimeNow())">重试</button>
          <button class="btn sm ghost" @click="switchEngineAndResume(isExo ? 'hls' : 'exo')">
            {{ isExo ? '改用 hls.js' : '改用 ExoPlayer' }}
          </button>
          <button class="btn sm ghost" @click="emit('back')">返回</button>
        </div>
      </div>

      <!-- 覆盖控制层 -->
      <div
        class="m-player-controls"
        :class="{ 'hidden-ui': !controlsVisible || sheet }"
        @focusin="showControls"
        @click="showControls"
      >
        <div class="m-stage-top">
          <button class="m-icon-btn" aria-label="返回" @click="emit('back')">
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M15 5l-7 7 7 7" />
            </svg>
          </button>
          <div class="m-stage-title">
            {{ ctx?.title || store.lastPlay?.title || store.url }}
            <span v-if="currentEpName" class="dim" style="font-weight: 400"> · {{ currentEpName }}</span>
          </div>
          <button class="m-icon-btn" aria-label="画中画" title="画中画" @click="onEnterPip">
            <svg viewBox="0 0 24 24" width="19" height="19" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
              <rect x="3" y="5" width="18" height="14" rx="2" />
              <rect x="12" y="11" width="7" height="6" rx="1" fill="currentColor" stroke="none" />
            </svg>
          </button>
        </div>

        <div class="m-stage-center">
          <button class="m-side-btn m-skip-btn" aria-label="快退 10 秒" title="快退 10 秒" @click="seekBy(-10)">
            <svg viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
              <path d="M4 10a8 8 0 1 1 2 8" />
              <path d="M4 4v6h6" />
              <text x="12" y="15" text-anchor="middle" font-size="7.5" font-weight="700" fill="currentColor" stroke="none">10</text>
            </svg>
          </button>
          <button class="m-side-btn" :disabled="!catalog.prevEpisode || switching" aria-label="上一集" @click="onPrev">
            <svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor">
              <path d="M7 6h2v12H7zM19 6v12l-9-6z" />
            </svg>
          </button>
          <button class="m-big-btn play" :aria-label="pausedNow ? '播放' : '暂停'" @click="togglePlay">
            <svg v-if="pausedNow" viewBox="0 0 24 24" width="30" height="30" fill="currentColor">
              <path d="M8 5v14l11-7z" />
            </svg>
            <svg v-else viewBox="0 0 24 24" width="30" height="30" fill="currentColor">
              <path d="M7 5h3.5v14H7zM13.5 5H17v14h-3.5z" />
            </svg>
          </button>
          <button class="m-side-btn" :disabled="!catalog.nextEpisode || switching" aria-label="下一集" @click="onNext">
            <svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor">
              <path d="M15 6h2v12h-2zM5 6v12l9-6z" />
            </svg>
          </button>
          <button class="m-side-btn m-skip-btn" aria-label="快进 10 秒" title="快进 10 秒" @click="seekBy(10)">
            <svg viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
              <path d="M20 10a8 8 0 1 0-2 8" />
              <path d="M20 4v6h-6" />
              <text x="12" y="15" text-anchor="middle" font-size="7.5" font-weight="700" fill="currentColor" stroke="none">10</text>
            </svg>
          </button>
        </div>

        <div class="m-stage-bottom">
          <div class="m-progress-row">
            <span class="m-time">{{ fmtDur(posNow) }}</span>
            <input
              type="range"
              min="0"
              :max="Math.max(1, durationNow)"
              step="0.1"
              data-tv-step="10"
              :value="posNow"
              :disabled="!(durationNow > 0)"
              aria-label="播放进度"
              @input="onSeekInput"
              @change="onSeekChange"
            />
            <span class="m-time">{{ durationNow > 0 ? fmtDur(durationNow) : '--:--' }}</span>
          </div>
          <div class="m-stage-actions">
            <button class="m-chip-btn" :class="{ on: dmActive() }" @click="toggleDanmaku">
              弹幕{{ dmActive() ? '开' : '关' }}
            </button>
            <button class="m-chip-btn" :class="{ on: store.privateMode }" @click="store.togglePrivateMode()">
              私密{{ store.privateMode ? '开' : '关' }}
            </button>
            <button class="m-chip-btn" @click="sheet = 'episodes'">选集</button>
            <button class="m-chip-btn" @click="sheet = 'sources'">片源/线路</button>
            <button class="m-chip-btn" @click="sheet = 'quality'">{{ qualityLabel }}</button>
            <button class="m-chip-btn" @click="sheet = 'speed'">{{ rateLabel }}</button>
            <button
              class="m-chip-btn"
              :class="{ on: skip.settings.enabled && (skipRule.intro > 0 || skipRule.outro > 0) }"
              @click="sheet = 'skip'"
            >
              跳过片头尾
            </button>
            <button class="m-chip-btn" @click="sheet = 'danmaku'">弹幕设置</button>
            <button class="m-chip-btn" @click="toggleOrientation">{{ landscape ? '竖屏' : '全屏' }}</button>
            <button class="m-chip-btn" @click="onEndPlayback">结束播放</button>
          </div>
        </div>
      </div>
    </div>

    <!-- 竖屏信息与选集区 -->
    <div class="m-player-body">
      <div class="m-player-meta">
        <h2>{{ ctx?.title || store.lastPlay?.title || '正在播放' }}</h2>
        <p>
          {{ [currentEpName, ctx?.siteName, ctx?.year].filter(Boolean).join(' · ') || '直链播放' }}
        </p>
        <p v-if="lanAccelNote" class="m-lan-note">
          <span class="m-lan-note-dot" aria-hidden="true"></span>
          {{ lanAccelNote }}
        </p>
      </div>

      <div v-if="errorText" class="alert" style="margin-top: 10px">
        <div>{{ errorText }}</div>
        <div class="btn-row" style="margin-top: 8px">
          <button class="btn sm" @click="startPlayback(currentTimeNow())">重试</button>
          <button v-if="isExo" class="btn sm ghost" @click="switchEngineAndResume('hls')">改用 hls.js</button>
          <button v-else class="btn sm ghost" @click="switchEngineAndResume('exo')">改用 ExoPlayer</button>
        </div>
      </div>

      <div class="m-player-actions">
        <button class="btn sm" :class="{ active: sheet === 'episodes' }" @click="sheet = 'episodes'">
          选集{{ episodes.length ? `（${episodes.length}）` : '' }}
        </button>
        <button class="btn sm ghost" @click="sheet = 'sources'">片源 / 线路</button>
        <button class="btn sm ghost" @click="sheet = 'quality'">{{ qualityLabel }}</button>
        <button class="btn sm ghost" @click="sheet = 'speed'">{{ rateLabel }}</button>
        <button class="btn sm ghost" @click="sheet = 'skip'">跳过片头尾</button>
        <button class="btn sm ghost" @click="sheet = 'danmaku'">弹幕</button>
        <button class="btn sm ghost" :class="{ active: store.privateMode }" @click="store.togglePrivateMode()">
          私密{{ store.privateMode ? '·开' : '播放' }}
        </button>
        <button class="btn sm ghost" @click="onEndPlayback">结束播放</button>
      </div>

      <div v-if="dmStatus" class="m-dm-status" :class="dmStatus.kind">
        <span>{{ dmStatus.text }}</span>
        <button v-if="dmStatus.action" class="btn xs ghost" @click="onDmStatusAct">{{ dmStatus.action }}</button>
      </div>

      <section v-if="episodes.length" class="m-player-section">
        <h3>选集（当前：{{ currentEpName || `第 ${queueIndex + 1} 集` }}）</h3>
        <div class="m-player-eplist">
          <button
            v-for="(ep, i) in episodes"
            :key="ep.url"
            :class="{ active: i === queueIndex }"
            :disabled="switching"
            @click="pickEpisode(i)"
          >
            {{ ep.name || `第 ${i + 1} 集` }}
          </button>
        </div>
      </section>

      <section v-if="sources.length > 1 || groups.length > 1" class="m-player-section">
        <h3>片源与线路</h3>
        <div class="m-player-chips">
          <button
            v-for="(g, gi) in groups"
            :key="g.from || gi"
            class="chip"
            :class="{ active: gi === groupIndex }"
            :disabled="switching"
            @click="pickGroup(gi)"
          >
            {{ g.from || `线路 ${gi + 1}` }}
          </button>
          <button
            v-for="(src, si) in sources"
            :key="`${src.api}|${src.vodId}`"
            class="chip"
            :class="{ active: si === (ctx?.sourceIndex ?? 0) }"
            :disabled="switching"
            @click="pickSource(si)"
          >
            {{ src.siteName || `片源 ${si + 1}` }}{{ sourceEpisodeLabel(src) ? ` · ${sourceEpisodeLabel(src)}` : '' }}
          </button>
        </div>
      </section>

      <section class="m-player-section">
        <h3>播放内核</h3>
        <div class="m-player-chips">
          <button class="chip" :class="{ active: isExo }" :disabled="isExo" @click="switchEngineAndResume('exo')">
            ExoPlayer（硬解）
          </button>
          <button class="chip" :class="{ active: !isExo }" :disabled="!isExo" @click="switchEngineAndResume('hls')">
            hls.js（兜底）
          </button>
        </div>
      </section>
    </div>

    <!-- 底部面板：选集 / 片源线路 / 清晰度音频字幕 / 倍速 / 弹幕 -->
    <div v-if="sheet" class="m-sheet-mask" @click.self="sheet = null">
      <div class="m-sheet" role="dialog" aria-modal="true">
        <template v-if="sheet === 'episodes'">
          <div class="m-sheet-head">
            <h3>选集（{{ episodes.length }}）</h3>
            <button class="btn xs ghost" @click="sheet = null">关闭</button>
          </div>
          <div v-if="episodes.length" class="m-sheet-list">
            <button
              v-for="(ep, i) in episodes"
              :key="ep.url"
              :class="{ active: i === queueIndex }"
              :data-tv-autofocus="i === queueIndex ? '1' : undefined"
              :disabled="switching"
              @click="pickEpisode(i)"
            >
              {{ ep.name || `第 ${i + 1} 集` }}
            </button>
          </div>
          <div v-else class="empty-hint">暂无剧集信息（直链播放）</div>
        </template>

        <template v-else-if="sheet === 'sources'">
          <div class="m-sheet-head">
            <h3>片源与线路</h3>
            <button class="btn xs ghost" @click="sheet = null">关闭</button>
          </div>
          <template v-if="groups.length > 1">
            <h4 style="margin: 6px 0 8px">线路</h4>
            <div class="m-sheet-list">
              <button
                v-for="(g, gi) in groups"
                :key="g.from || gi"
                :class="{ active: gi === groupIndex }"
                :data-tv-autofocus="gi === groupIndex ? '1' : undefined"
                :disabled="switching"
                @click="pickGroup(gi)"
              >
                {{ g.from || `线路 ${gi + 1}` }}
              </button>
            </div>
          </template>
          <template v-if="sources.length">
            <h4 style="margin: 12px 0 8px">片源</h4>
            <div class="m-sheet-list">
              <button
                v-for="(src, si) in sources"
                :key="`${src.api}|${src.vodId}`"
                :class="{ active: si === (ctx?.sourceIndex ?? 0) }"
                :data-tv-autofocus="si === (ctx?.sourceIndex ?? 0) ? '1' : undefined"
                :disabled="switching"
                @click="pickSource(si)"
              >
                {{ src.siteName || `片源 ${si + 1}` }}{{ sourceEpisodeLabel(src) ? ` · ${sourceEpisodeLabel(src)}` : '' }}
              </button>
            </div>
          </template>
          <div v-if="!groups.length && !sources.length" class="empty-hint">当前为直链播放，无其它片源</div>
        </template>

        <template v-else-if="sheet === 'quality'">
          <div class="m-sheet-head">
            <h3>清晰度 / 音轨 / 字幕</h3>
            <button class="btn xs ghost" @click="sheet = null">关闭</button>
          </div>
          <template v-if="isExo">
            <template v-if="videoTracks.length">
              <h4 style="margin: 6px 0 8px">清晰度</h4>
              <div class="m-sheet-list">
                <button class="auto" :class="{ active: !videoTracks.some((t) => t.selected) }" :data-tv-autofocus="!videoTracks.some((t) => t.selected) ? '1' : undefined" @click="selectTrack('video', 'auto')">
                  自动
                </button>
                <button
                  v-for="t in videoTracks"
                  :key="t.id"
                  :class="{ active: t.selected }"
                  :data-tv-autofocus="t.selected ? '1' : undefined"
                  @click="selectTrack('video', t.id)"
                >
                  {{ t.label }}
                </button>
              </div>
            </template>
            <template v-if="audioTracks.length">
              <h4 style="margin: 12px 0 8px">音轨</h4>
              <div class="m-sheet-list">
                <button class="auto" :class="{ active: !audioTracks.some((t) => t.selected) }" :data-tv-autofocus="!audioTracks.some((t) => t.selected) ? '1' : undefined" @click="selectTrack('audio', 'auto')">
                  自动
                </button>
                <button
                  v-for="t in audioTracks"
                  :key="t.id"
                  :class="{ active: t.selected }"
                  :data-tv-autofocus="t.selected ? '1' : undefined"
                  @click="selectTrack('audio', t.id)"
                >
                  {{ t.label }}
                </button>
              </div>
            </template>
            <template v-if="textTracks.length">
              <h4 style="margin: 12px 0 8px">字幕</h4>
              <div class="m-sheet-list">
                <button class="auto" :class="{ active: !textTracks.some((t) => t.selected) }" :data-tv-autofocus="!textTracks.some((t) => t.selected) ? '1' : undefined" @click="selectTrack('text', 'auto')">
                  关闭
                </button>
                <button
                  v-for="t in textTracks"
                  :key="t.id"
                  :class="{ active: t.selected }"
                  :data-tv-autofocus="t.selected ? '1' : undefined"
                  @click="selectTrack('text', t.id)"
                >
                  {{ t.label }}
                </button>
              </div>
            </template>
            <div v-if="!videoTracks.length && !audioTracks.length && !textTracks.length" class="empty-hint">
              当前片源未提供可选轨道（或尚未解析完成）
            </div>
          </template>
          <div v-else class="empty-hint">hls.js 内核自适应清晰度；切换 ExoPlayer 后可按轨道选择</div>
        </template>

        <template v-else-if="sheet === 'speed'">
          <div class="m-sheet-head">
            <h3>播放倍速</h3>
            <button class="btn xs ghost" @click="sheet = null">关闭</button>
          </div>
          <div class="m-sheet-list">
            <button
              v-for="r in RATES"
              :key="r"
              :class="{ active: Math.abs(store.playbackRate - r) < 0.01 }"
              :data-tv-autofocus="Math.abs(store.playbackRate - r) < 0.01 ? '1' : undefined"
              @click="pickRate(r)"
            >
              {{ r }}x
            </button>
          </div>
        </template>

        <template v-else-if="sheet === 'danmaku'">
          <div class="m-sheet-head">
            <h3>弹幕</h3>
            <button class="btn xs ghost" @click="sheet = null">关闭</button>
          </div>
          <div class="m-sheet-row" style="margin-top: 0">
            <button class="btn sm" :class="{ primary: dmActive() }" data-tv-autofocus="1" @click="toggleDanmaku">
              {{ dmActive() ? '弹幕已开启' : '弹幕已关闭' }}
            </button>
            <button class="btn sm ghost" @click="openDmPicker">弹幕源</button>
            <button class="btn sm ghost" @click="dmQuick = !dmQuick">{{ dmQuick ? '收起设置' : '弹幕设置' }}</button>
          </div>
          <div v-if="dmQuick" class="m-dm-quick">
            <label class="m-dm-quick-row">
              <span>不透明度</span>
              <input type="range" min="0.1" max="1" step="0.05" data-tv-step="0.05" :value="dm.settings.opacity" @change="setDmNum('opacity', $event)" />
              <b>{{ Math.round(dm.settings.opacity * 100) }}%</b>
            </label>
            <label class="m-dm-quick-row">
              <span>字号</span>
              <input type="range" min="0.6" max="1.8" step="0.05" data-tv-step="0.05" :value="dm.settings.fontScale" @change="setDmNum('fontScale', $event)" />
              <b>{{ dm.settings.fontScale.toFixed(2) }}×</b>
            </label>
            <label class="m-dm-quick-row">
              <span>滚动时长</span>
              <input type="range" min="0.5" max="1.5" step="0.05" data-tv-step="0.05" :value="dm.settings.speed" @change="setDmNum('speed', $event)" />
              <b>{{ (8 * dm.settings.speed).toFixed(1) }}s</b>
            </label>
            <label class="m-dm-quick-row">
              <span>同屏密度</span>
              <input type="range" min="0.1" max="1" step="0.05" data-tv-step="0.05" :value="dm.settings.density" @change="setDmNum('density', $event)" />
              <b>{{ Math.round(dm.settings.density * 100) }}%</b>
            </label>
            <div class="m-dm-quick-chips">
              <button class="chip" :class="{ active: dm.settings.showSendBar }" @click="toggleDmField('showSendBar')">
                发送栏{{ dm.settings.showSendBar ? '开' : '关' }}
              </button>
              <button class="chip" :class="{ active: dm.settings.blockScroll }" @click="toggleDmField('blockScroll')">
                {{ dm.settings.blockScroll ? '已屏蔽滚动' : '屏蔽滚动' }}
              </button>
              <button class="chip" :class="{ active: dm.settings.blockTop }" @click="toggleDmField('blockTop')">
                {{ dm.settings.blockTop ? '已屏蔽顶部' : '屏蔽顶部' }}
              </button>
              <button class="chip" :class="{ active: dm.settings.blockBottom }" @click="toggleDmField('blockBottom')">
                {{ dm.settings.blockBottom ? '已屏蔽底部' : '屏蔽底部' }}
              </button>
            </div>
          </div>
          <div class="m-sheet-row">
            <input v-model="dmInput" placeholder="发一条弹幕…" maxlength="100" @keyup.enter="onSendDanmaku" />
            <button class="btn sm primary" :disabled="dmSending || !dmInput.trim()" @click="onSendDanmaku">发送</button>
          </div>
          <div class="m-sheet-row">
            <select v-model="dmMode" class="mode-select" style="flex: 1">
              <option value="scroll">滚动</option>
              <option value="top">顶部</option>
              <option value="bottom">底部</option>
            </select>
            <input v-model="dmColor" type="color" style="flex: none; width: 46px" aria-label="弹幕颜色" />
          </div>
          <p v-if="dmStatus" class="small dim" style="margin-top: 8px">{{ dmStatus.text }}</p>
        </template>

        <template v-else-if="sheet === 'skip'">
          <div class="m-sheet-head">
            <h3>跳过片头片尾</h3>
            <button class="btn xs ghost" @click="sheet = null">关闭</button>
          </div>
          <div class="m-sheet-row" style="margin-top: 0">
            <button
              class="btn sm"
              :class="{ primary: skip.settings.enabled }"
              data-tv-autofocus="1"
              @click="onSkipToggle('enabled')"
            >
              {{ skip.settings.enabled ? '跳过已开启' : '跳过已关闭' }}
            </button>
            <button
              class="btn sm"
              :class="{ primary: skip.settings.auto }"
              :disabled="!skip.settings.enabled"
              @click="onSkipToggle('auto')"
            >
              {{ skip.settings.auto ? '自动跳过：开' : '自动跳过：关' }}
            </button>
          </div>
          <div class="m-skip-row">
            <span>片头结束</span>
            <input
              type="number"
              inputmode="numeric"
              min="0"
              max="3600"
              step="1"
              placeholder="0"
              :disabled="!skip.settings.enabled"
              :value="skipRule.intro"
              @change="onSkipInput('intro', $event)"
            />
            <span class="m-skip-unit">秒</span>
            <button
              class="btn xs ghost"
              :disabled="!skip.settings.enabled || !skipCanCaptureIntro"
              @click="captureSkip('intro')"
            >
              取当前
            </button>
          </div>
          <div class="m-skip-row">
            <span>片尾时长</span>
            <input
              type="number"
              inputmode="numeric"
              min="0"
              max="3600"
              step="1"
              placeholder="0"
              :disabled="!skip.settings.enabled"
              :value="skipRule.outro"
              @change="onSkipInput('outro', $event)"
            />
            <span class="m-skip-unit">秒</span>
            <button
              class="btn xs ghost"
              :disabled="!skip.settings.enabled || !skipCanCaptureOutro"
              @click="captureSkip('outro')"
            >
              取当前
            </button>
          </div>
          <p class="small dim" style="margin-top: 8px">
            {{ skipSeriesTitle ? '按剧名记住，换集 / 换源自动沿用；' : '当前为直链播放，使用全局默认值；' }}
            片头结束 = 开始播放后跳到的时间；片尾时长 = 距结束多少秒算片尾。关闭「自动跳过」时，片头/片尾区间会显示跳过按钮。
          </p>
          <div v-if="skip.hasSeries(skipSeriesTitle)" class="m-sheet-row">
            <button class="btn sm ghost" @click="skip.resetSeries(skipSeriesTitle)">清除本剧设置</button>
          </div>
        </template>
      </div>
    </div>
  </div>
</template>
