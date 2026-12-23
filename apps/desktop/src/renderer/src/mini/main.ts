/**
 * 独立小窗渲染页（播放页「小窗」）。
 *
 * 两条内核路径：
 *  - hls：本页用 hls.js 直接播主窗口交过来的代理地址（主窗口那边已交棒并停止解码），
 *    播放状态每 500ms 回报一次，主窗口据此写观看进度；
 *  - libmpv：本页只画 UI，视频是 Rust 侧换挂到本窗口的 Win32 子窗口。播放控制在主窗口，
 *    这里发出的暂停/跳转命令经事件交给主窗口执行，状态由主窗口推回来。
 */

import Hls from 'hls.js'
import { emitTo, listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import type { MiniAction, MiniCommand, MiniEngine, MiniInit } from './protocol'

const $ = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T

const stageEl = $<HTMLDivElement>('stage')
const titleEl = $<HTMLSpanElement>('title')
const hintEl = $<HTMLDivElement>('hint')
const toggleEl = $<HTMLButtonElement>('toggle')
const toggleIcoEl = $<HTMLSpanElement>('toggle-ico')
const prevEl = $<HTMLButtonElement>('prev')
const trackEl = $<HTMLDivElement>('track')
const fillEl = $<HTMLDivElement>('fill')
const bufEl = $<HTMLDivElement>('buf')
const knobEl = $<HTMLDivElement>('knob')
const tipEl = $<HTMLSpanElement>('tip')
const timeEl = $<HTMLSpanElement>('time')
const returnEl = $<HTMLButtonElement>('return')
const miniBtnEl = $<HTMLButtonElement>('mini-btn')
const fullscreenEl = $<HTMLButtonElement>('fullscreen')
const maximizeEl = $<HTMLButtonElement>('maximize')
const nextEl = $<HTMLButtonElement>('next')
const volBtnEl = $<HTMLButtonElement>('vol-btn')
const volCardEl = $<HTMLDivElement>('vol-card')
const volTrackEl = $<HTMLDivElement>('vol-track')
const volFillEl = $<HTMLDivElement>('vol-fill')
const volKnobEl = $<HTMLDivElement>('vol-knob')
const volValEl = $<HTMLSpanElement>('vol-val')
const volMuteEl = $<HTMLButtonElement>('vol-mute')
const rateEl = $<HTMLButtonElement>('rate')
const clarityEl = $<HTMLButtonElement>('clarity')
const episodesEl = $<HTMLButtonElement>('episodes')
const menuSpaceEl = $<HTMLDivElement>('menu-space')
const menuLayerEl = $<HTMLDivElement>('menu-layer')
const menuCardEl = $<HTMLDivElement>('menu-card')
const menuTitleEl = $<HTMLSpanElement>('menu-title')
const menuCountEl = $<HTMLElement>('menu-count')
const menuCloseEl = $<HTMLButtonElement>('menu-close')
const menuBodyEl = $<HTMLDivElement>('menu-body')

let engine: MiniEngine = 'mpv'
let video: HTMLVideoElement | null = null
let hls: Hls | null = null
let position = 0
let duration = 0
let paused = true
let volume = 1
let muted = false
let rate = 1
/** 拖动中：进度条与大屏一致，游标跟着手指走，不等内核回推 */
let scrubbing = false
let scrubPosition = 0
/** 选集 / 清晰度 */
let episodes: string[] = []
let episodeIndex = -1
let qualityItems: { id: number; label: string; meta?: string; disabled?: boolean }[] = []
let activeQuality = -1
/** 二级菜单：倍速 / 清晰度 / 选集 / 音量，全部是浮在控制条上方的卡片 */
type MenuKind = 'none' | 'speed' | 'quality' | 'episodes' | 'volume'
let menuKind: MenuKind = 'none'
let rectRaf = 0

function fmt(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '00:00'
  const total = Math.floor(seconds)
  const s = total % 60
  const m = Math.floor(total / 60) % 60
  const h = Math.floor(total / 3600)
  const mm = String(m).padStart(2, '0')
  const ss = String(s).padStart(2, '0')
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`
}

/** 已缓冲终点（与大屏 syncBuffered 完全一致：取覆盖播放位置的那段，否则取最远段） */
function bufferedEnd(): number {
  if (!video || duration <= 0) return 0
  const b = video.buffered
  if (!b || b.length === 0) return 0
  const t = video.currentTime
  let end = 0
  for (let i = 0; i < b.length; i += 1) {
    if (b.start(i) <= t + 0.5 && b.end(i) >= t) {
      end = b.end(i)
      break
    }
    end = Math.max(end, b.end(i))
  }
  return Number.isFinite(end) ? end : 0
}

function fmtRate(r: number): string {
  return `${Number.isInteger(r) ? r.toFixed(1) : r}×`
}

function paint(): void {
  const shown = scrubbing ? scrubPosition : position
  timeEl.textContent = `${fmt(shown)} / ${duration > 0 ? fmt(duration) : '--:--'}`
  const pct = duration > 0 ? Math.min(100, Math.max(0, (shown / duration) * 100)) : 0
  fillEl.style.width = `${pct}%`
  bufEl.style.width = duration > 0 ? `${Math.min(100, (bufferedEnd() / duration) * 100)}%` : '0%'
  knobEl.style.left = `${pct}%`
  trackEl.classList.toggle('idle', duration <= 0)
  toggleIcoEl.className = paused ? 'ico-play' : 'ico-pause'
  toggleEl.setAttribute('aria-label', paused ? '播放' : '暂停')
  volBtnEl.classList.toggle('muted', muted || volume <= 0)
  volBtnEl.classList.toggle('low', !muted && volume > 0 && volume < 0.45)
  volBtnEl.setAttribute('aria-label', muted ? '已静音' : '音量')
  volValEl.textContent = muted ? '静音' : `${Math.round(volume * 100)}%`
  volFillEl.style.height = `${Math.round(volume * 100)}%`
  volKnobEl.style.bottom = `${Math.round(volume * 100)}%`
  volTrackEl.classList.toggle('muted', muted)
  volMuteEl.classList.toggle('active', muted)
  volMuteEl.textContent = muted ? '取消静音' : '静音'
  rateEl.textContent = fmtRate(rate)
  // 清晰度：单档显示真实档位（与大屏胶囊一致），多档显示当前播放档
  clarityEl.textContent =
    qualityItems.find((q) => q.id === activeQuality)?.label ?? (qualityItems.length > 1 ? '清晰度' : '原画')
  clarityEl.disabled = qualityItems.length === 0
  episodesEl.textContent = episodes.length ? `选集 ${episodeIndex + 1}/${episodes.length}` : '选集'
  episodesEl.disabled = episodes.length === 0
  // 与大屏 fs-transport 一致：没有上一集/下一集时置灰，避免点了没反应
  const canPrev = episodeIndex > 0
  const canNext = episodeIndex >= 0 && episodeIndex < episodes.length - 1
  prevEl.disabled = !canPrev
  nextEl.disabled = !canNext
  prevEl.title = canPrev ? `上一集 · ${episodes[episodeIndex - 1]}` : '已是第一集'
  nextEl.title = canNext ? `下一集 · ${episodes[episodeIndex + 1]}` : '已是最后一集'
  trackEl.setAttribute('aria-valuemin', '0')
  trackEl.setAttribute('aria-valuemax', String(Math.round(duration)))
  trackEl.setAttribute('aria-valuenow', String(Math.round(shown)))
}

function send(action: MiniAction): void {
  void emitTo('main', 'pf-mini-action', action).catch(() => {})
}

function showHint(text: string): void {
  hintEl.textContent = text
  hintEl.style.display = 'flex'
}

function hideHint(): void {
  hintEl.style.display = 'none'
}

function pushHlsState(): void {
  if (engine !== 'hls' || !video || scrubbing) return
  position = Number.isFinite(video.currentTime) ? video.currentTime : 0
  duration = Number.isFinite(video.duration) ? video.duration : duration
  paused = video.paused
  paint()
  send({ type: 'state', position, duration, paused, rate, volume, muted })
}

/** 上报视频区矩形（物理像素，mpv.move 坐标系 = 小窗客户区）。 */
function reportRect(): void {
  if (engine !== 'mpv') return
  const r = stageEl.getBoundingClientRect()
  if (r.width < 2 || r.height < 2) return
  const dpr = window.devicePixelRatio || 1
  send({
    type: 'rect',
    rect: {
      x: Math.round(r.left * dpr),
      y: Math.round(r.top * dpr),
      w: Math.round(r.width * dpr),
      h: Math.round(r.height * dpr),
      clipBottom: 0
    }
  })
}

function queueRect(): void {
  if (rectRaf) return
  rectRaf = requestAnimationFrame(() => {
    rectRaf = 0
    reportRect()
  })
}

function togglePlay(): void {
  if (engine === 'hls' && video) {
    if (video.paused) void video.play().catch(() => {})
    else video.pause()
    return
  }
  send({ type: 'cmd', cmd: 'toggle' })
}

/** 与大屏 commitSeek 一致：延迟到松手才真正 seek，尾部留 0.05s 防越界 */
const SEEK_TAIL_GUARD = 0.05
/** 松手后短暂冻结内核回推的位置，避免游标回跳一下 */
let seekHoldUntil = 0

function seekTo(seconds: number): void {
  if (!Number.isFinite(seconds) || seconds < 0 || duration <= 0) return
  const target = Math.min(Math.max(0, seconds), Math.max(0, duration - SEEK_TAIL_GUARD))
  position = target
  if (engine === 'hls' && video) {
    video.currentTime = target
  } else {
    send({ type: 'cmd', cmd: 'seek', value: target })
  }
  seekHoldUntil = performance.now() + 800
  paint()
}

/** 松手 seek 后内核回推的旧位置不采用，直到它追上落点或冻结期结束 */
function acceptStatePosition(p: number): boolean {
  if (performance.now() >= seekHoldUntil) return true
  if (Math.abs(p - position) < 1.5) {
    seekHoldUntil = 0
    return true
  }
  return false
}

function goBack(): void {
  send({ type: 'close' })
}

// ---- 音量（浮动卡片：竖向滑杆 + 静音，与大屏 vc-vol-pop 一致） ----
let volDragging = false

function setVolume(v: number): void {
  const wasMuted = muted
  volume = Math.min(1, Math.max(0, v))
  if (volume > 0) muted = false
  if (engine === 'hls' && video) {
    video.volume = volume
    video.muted = muted
  } else {
    send({ type: 'cmd', cmd: 'volume', value: volume })
    if (wasMuted && !muted) send({ type: 'cmd', cmd: 'mute', value: false })
  }
  paint()
  pushHlsState()
}

function volFromEvent(ev: PointerEvent): number {
  const rect = volTrackEl.getBoundingClientRect()
  return 1 - (ev.clientY - rect.top) / rect.height
}

// ---- 全屏（作用于小窗自身） ----
let fullscreen = false

function syncFullscreenIcon(): void {
  document.body.classList.toggle('fullscreen', fullscreen)
  fullscreenEl.classList.toggle('active', fullscreen)
  fullscreenEl.title = fullscreen ? '退出全屏（Esc）' : '全屏'
  fullscreenEl.setAttribute('aria-label', fullscreen ? '退出全屏' : '全屏')
  // 全屏已经接管整屏，「放大」这一档无从谈起
  maximizeEl.hidden = fullscreen
}

async function setMiniFullscreen(next: boolean): Promise<void> {
  fullscreen = next
  syncFullscreenIcon()
  try {
    await getCurrentWindow().setFullscreen(next)
  } catch {
    fullscreen = !next
    syncFullscreenIcon()
  }
  queueRect()
  window.setTimeout(reportRect, 120)
  window.setTimeout(reportRect, 360)
}

// ---- 放大（窗口最大化，不是全屏）----
/** 小窗是否处于最大化：只影响按钮图标与提示，画面尺寸由窗口自己决定 */
let maximized = false

function syncMaximizeIcon(): void {
  maximizeEl.classList.toggle('maximized', maximized)
  maximizeEl.title = maximized ? '还原窗口' : '放大（窗口最大化，保留任务栏）'
  maximizeEl.setAttribute('aria-label', maximized ? '还原窗口' : '放大窗口')
}

/**
 * 放大 = 窗口最大化，与全屏的差别是标题栏和 Windows 任务栏都保留。
 * 尺寸变化由 stageEl 的 ResizeObserver 接手（mpv 子窗口会跟着重新上报矩形）。
 */
async function toggleMiniMaximize(): Promise<void> {
  if (fullscreen) return
  try {
    await getCurrentWindow().toggleMaximize()
    maximized = await getCurrentWindow().isMaximized()
  } catch {
    /* 窗口 API 不可用时保持原状 */
  }
  syncMaximizeIcon()
}

/** 换集/重发 init 时清掉旧管线（hls 实例 + video 元素） */
function teardownVideo(): void {
  hls?.destroy()
  hls = null
  if (video) {
    try {
      video.pause()
      video.removeAttribute('src')
      video.load()
    } catch {
      /* 元素可能已被移除 */
    }
    video.remove()
    video = null
  }
}

function setupHls(init: MiniInit): void {
  const el = document.createElement('video')
  el.playsInline = true
  el.preload = 'auto'
  el.autoplay = false
  stageEl.appendChild(el)
  video = el

  for (const event of ['timeupdate', 'durationchange', 'play', 'pause', 'seeking', 'seeked']) {
    el.addEventListener(event, pushHlsState)
  }
  el.addEventListener('error', () => {
    showHint('无法播放：该地址可能已失效，请返回大屏后换源')
  })
  el.addEventListener('ended', () => {
    pushHlsState()
    // 交给主窗口按既有连播逻辑推进下一集（小窗自身不保存剧集上下文）
    send({ type: 'ended' })
  })

  if (Hls.isSupported()) {
    const instance = new Hls({ enableWorker: true })
    hls = instance
    instance.on(Hls.Events.MANIFEST_PARSED, () => {
      hideHint()
      if (init.position > 0.5) el.currentTime = init.position
      if (!init.paused) void el.play().catch(() => {})
      buildHlsQualities()
      pushHlsState()
    })
    instance.on(Hls.Events.LEVEL_SWITCHED, (_event, data) => {
      if (!hls) return
      activeQuality = (hls.levels?.length ?? 0) > 1 ? data.level : -1
      paint()
      if (menuKind === 'quality') refreshMenu()
    })
    instance.on(Hls.Events.ERROR, (_event, data) => {
      if (!data.fatal) return
      showHint(`播放失败：${data.details}`)
    })
    instance.loadSource(init.url)
    instance.attachMedia(el)
  } else if (el.canPlayType('application/vnd.apple.mpegurl')) {
    el.src = init.url
    el.addEventListener('loadedmetadata', () => {
      hideHint()
      if (init.position > 0.5) el.currentTime = init.position
      if (!init.paused) void el.play().catch(() => {})
    })
  } else {
    showHint('当前环境不支持 HLS 播放')
  }
  if (rate !== 1) {
    try {
      el.playbackRate = rate
    } catch {
      /* 个别容器拒绝极端倍速，忽略 */
    }
  }
  el.volume = volume
  el.muted = muted
}

function applyInit(init: MiniInit): void {
  engine = init.engine
  titleEl.textContent = init.title || 'PolyFrame 小窗'
  position = init.position || 0
  duration = init.duration || 0
  paused = init.paused
  rate = init.rate && init.rate > 0 ? init.rate : 1
  volume = Number.isFinite(init.volume) ? Math.min(1, Math.max(0, init.volume)) : 1
  muted = !!init.muted
  episodes = []
  episodeIndex = -1
  qualityItems = []
  activeQuality = -1
  closeMenu()
  paint()
  if (engine === 'hls') {
    teardownVideo()
    setupHls(init)
  } else {
    // mpv：本页只是外壳，画面由主窗口换挂过来的子窗口提供
    teardownVideo()
    hideHint()
    queueRect()
    window.setTimeout(reportRect, 120)
    window.setTimeout(reportRect, 400)
  }
  // 选集数据由主窗口回推；mpv 的清晰度 = 视频轨道，也要问主窗口
  send({ type: 'cmd', cmd: 'episodes' })
  if (engine === 'mpv') send({ type: 'cmd', cmd: 'qualities' })
}

function applyState(state: {
  position: number
  duration: number
  paused: boolean
  rate?: number
  volume?: number
  muted?: boolean
}): void {
  if (engine !== 'mpv') return
  if (!scrubbing && acceptStatePosition(state.position || 0)) {
    position = state.position || 0
  }
  duration = state.duration || 0
  paused = !!state.paused
  if (typeof state.rate === 'number' && state.rate > 0) rate = state.rate
  if (typeof state.volume === 'number') volume = Math.min(1, Math.max(0, state.volume))
  if (typeof state.muted === 'boolean') muted = state.muted
  paint()
}

// ---- 二级菜单（倍速 / 清晰度 / 选集 / 音量）----

function buildHlsQualities(): void {
  if (!hls) return
  const levels = hls.levels ?? []
  if (levels.length <= 1) {
    const h = levels[0]?.height
    qualityItems = [{ id: -1, label: h ? `${h}P` : '原画', meta: '源仅一档', disabled: true }]
    activeQuality = -1
  } else {
    qualityItems = levels.map((l, i) => ({
      id: i,
      label: l.height ? `${l.height}P` : `${Math.round((l.bitrate || 0) / 1000)} kbps`,
      meta: `${((l.bitrate || 0) / 1_000_000).toFixed(1)} Mbps`
    }))
    // 与大屏一致：没有「自动」项，高亮当前实际解码档
    activeQuality = hls.currentLevel >= 0 ? hls.currentLevel : Math.max(0, hls.loadLevel)
  }
  paint()
  if (menuKind === 'quality') refreshMenu()
}

function chooseQuality(id: number): void {
  const hit = qualityItems.find((q) => q.id === id)
  if (!hit || hit.disabled) return
  if (engine === 'hls' && hls) {
    hls.currentLevel = id
    activeQuality = id
  } else {
    send({ type: 'cmd', cmd: 'quality', value: id })
    activeQuality = id
  }
  closeMenu()
  paint()
}

function menuTrigger(kind: MenuKind): HTMLElement | null {
  if (kind === 'speed') return rateEl
  if (kind === 'quality') return clarityEl
  if (kind === 'episodes') return episodesEl
  if (kind === 'volume') return volBtnEl
  return null
}

/** 浮动卡片右缘对齐触发按钮（越界时贴窗边），底部始终浮在控制条上方 */
function placeCard(card: HTMLElement): void {
  const trigger = menuTrigger(menuKind)
  if (!trigger) return
  const vw = window.innerWidth
  const tr = trigger.getBoundingClientRect()
  const maxRight = Math.max(12, vw - card.offsetWidth - 12)
  card.style.right = `${Math.min(Math.max(12, vw - tr.right), maxRight)}px`
}

/** 
 * 菜单占位高度：
 *  - hls：画面是普通 DOM 视频，菜单直接浮在画面上（与大屏完全一致）；
 *  - mpv：视频是原生子窗口，会盖住 DOM，必须让出一块空白带，子窗口靠 rect 回报收缩。
 */
function syncMenuSpace(): void {
  if (menuKind === 'none' || engine !== 'mpv') {
    menuSpaceEl.style.height = '0px'
    return
  }
  const card = menuKind === 'volume' ? volCardEl : menuCardEl
  menuSpaceEl.style.height = `${card.offsetHeight + 14}px`
}

function closeMenu(): void {
  if (menuKind === 'none') return
  menuKind = 'none'
  menuLayerEl.hidden = true
  menuCardEl.hidden = true
  volCardEl.hidden = true
  menuSpaceEl.style.height = '0px'
  rateEl.classList.remove('open')
  clarityEl.classList.remove('open')
  episodesEl.classList.remove('open')
  volBtnEl.setAttribute('aria-expanded', 'false')
  queueRect()
  window.setTimeout(reportRect, 120)
  window.setTimeout(reportRect, 260)
}

function openMenu(kind: MenuKind): void {
  if (menuKind === kind) {
    closeMenu()
    return
  }
  menuKind = kind
  menuLayerEl.hidden = false
  menuCardEl.hidden = kind === 'volume'
  volCardEl.hidden = kind !== 'volume'
  rateEl.classList.toggle('open', kind === 'speed')
  clarityEl.classList.toggle('open', kind === 'quality')
  episodesEl.classList.toggle('open', kind === 'episodes')
  volBtnEl.setAttribute('aria-expanded', String(kind === 'volume'))
  if (kind === 'episodes') send({ type: 'cmd', cmd: 'episodes' })
  else if (kind === 'quality' && engine === 'mpv') send({ type: 'cmd', cmd: 'qualities' })
  if (kind !== 'volume') renderMenu()
  placeCard(kind === 'volume' ? volCardEl : menuCardEl)
  syncMenuSpace()
  queueRect()
  window.setTimeout(reportRect, 120)
  window.setTimeout(reportRect, 320)
}

function refreshMenu(): void {
  if (menuKind === 'none' || menuKind === 'volume') return
  renderMenu()
  placeCard(menuCardEl)
  syncMenuSpace()
  queueRect()
  window.setTimeout(reportRect, 120)
}

function emptyRow(text: string): HTMLElement {
  const p = document.createElement('p')
  p.className = 'menu-empty'
  p.textContent = text
  return p
}

function menuItem(
  label: string,
  active: boolean,
  meta: string,
  disabled: boolean,
  onPick: () => void
): HTMLButtonElement {
  const btn = document.createElement('button')
  btn.type = 'button'
  btn.className = `menu-item${active ? ' active' : ''}`
  btn.disabled = disabled
  const text = document.createElement('span')
  text.textContent = label
  if (meta) {
    const em = document.createElement('em')
    em.className = 'menu-meta'
    em.textContent = meta
    text.appendChild(em)
  }
  btn.appendChild(text)
  if (active) {
    const check = document.createElement('span')
    check.className = 'check'
    check.textContent = '✓'
    btn.appendChild(check)
  }
  btn.addEventListener('click', onPick)
  return btn
}

function renderMenu(): void {
  if (menuKind === 'none' || menuKind === 'volume') return
  menuCardEl.classList.toggle('episodes', menuKind === 'episodes')
  menuBodyEl.textContent = ''
  menuBodyEl.className = 'menu-body'
  menuCountEl.hidden = true
  menuCountEl.textContent = ''
  menuCloseEl.hidden = true
  if (menuKind === 'speed') {
    menuTitleEl.textContent = '播放速度'
    for (const r of RATES) {
      menuBodyEl.appendChild(
        menuItem(r === 1 ? '1.0× 正常' : `${r}×`, r === rate, '', false, () => {
          rate = r
          if (engine === 'hls' && video) video.playbackRate = rate
          else send({ type: 'cmd', cmd: 'rate', value: rate })
          paint()
          pushHlsState()
          closeMenu()
        })
      )
    }
    return
  }
  if (menuKind === 'quality') {
    menuTitleEl.textContent = '清晰度'
    if (!qualityItems.length) {
      menuBodyEl.appendChild(emptyRow('当前没有可切换的清晰度'))
      return
    }
    for (const q of qualityItems) {
      const active = q.id === activeQuality
      // 与大屏 fsQualityOpts 同文案：单档「源仅一档」，多档「当前 / X.X Mbps」
      const meta = q.disabled ? q.meta ?? '' : active ? '当前' : q.meta ?? ''
      menuBodyEl.appendChild(menuItem(q.label, active, meta, !!q.disabled, () => chooseQuality(q.id)))
    }
    return
  }
  menuTitleEl.textContent = '选集'
  menuCountEl.textContent = episodes.length ? `共 ${episodes.length} 集` : ''
  menuCountEl.hidden = !episodes.length
  menuCloseEl.hidden = false
  menuBodyEl.className = 'menu-body grid'
  if (!episodes.length) {
    menuBodyEl.classList.remove('grid')
    menuBodyEl.appendChild(emptyRow('当前不是剧集播放，没有可切换的选集'))
    return
  }
  episodes.forEach((name, i) => {
    const btn = document.createElement('button')
    btn.type = 'button'
    btn.className = `ep-btn${i === episodeIndex ? ' active' : ''}`
    btn.textContent = `${i + 1}. ${name}`
    btn.title = name
    btn.addEventListener('click', () => {
      send({ type: 'cmd', cmd: 'episode', value: i })
      closeMenu()
    })
    menuBodyEl.appendChild(btn)
  })
  // 与大屏一致：打开时把当前集滚进可视区
  window.requestAnimationFrame(() => {
    menuBodyEl.querySelector('.ep-btn.active')?.scrollIntoView({ block: 'nearest' })
  })
}

// ---- 交互 ----
toggleEl.addEventListener('click', togglePlay)
returnEl.addEventListener('click', goBack)
miniBtnEl.addEventListener('click', goBack)
fullscreenEl.addEventListener('click', () => void setMiniFullscreen(!fullscreen))
maximizeEl.addEventListener('click', () => void toggleMiniMaximize())
volBtnEl.addEventListener('click', () => openMenu('volume'))
menuCloseEl.addEventListener('click', closeMenu)
volMuteEl.addEventListener('click', () => {
  muted = !muted
  if (engine === 'hls' && video) video.muted = muted
  else send({ type: 'cmd', cmd: 'mute', value: muted })
  paint()
  pushHlsState()
})
volTrackEl.addEventListener('pointerdown', (ev) => {
  if (ev.button !== 0) return
  ev.preventDefault()
  volDragging = true
  volTrackEl.setPointerCapture(ev.pointerId)
  setVolume(volFromEvent(ev))
})
volTrackEl.addEventListener('pointermove', (ev) => {
  if (volDragging) setVolume(volFromEvent(ev))
})
volTrackEl.addEventListener('pointerup', (ev) => {
  if (!volDragging) return
  volDragging = false
  if (volTrackEl.hasPointerCapture(ev.pointerId)) volTrackEl.releasePointerCapture(ev.pointerId)
})
volTrackEl.addEventListener('pointercancel', () => {
  volDragging = false
})
stageEl.addEventListener('dblclick', goBack)

// 下一集 / 音量 / 倍速
const RATES = [0.5, 0.75, 1, 1.25, 1.5, 2, 2.5, 3]
prevEl.addEventListener('click', () => send({ type: 'cmd', cmd: 'prev' }))
nextEl.addEventListener('click', () => send({ type: 'cmd', cmd: 'next' }))
rateEl.addEventListener('click', () => openMenu('speed'))
clarityEl.addEventListener('click', () => {
  if (!qualityItems.length) return
  openMenu('quality')
})
episodesEl.addEventListener('click', () => {
  if (!episodes.length) return
  openMenu('episodes')
})

// 点菜单/触发按钮之外任意位置收起（与大屏点空白收起一致）
document.addEventListener(
  'pointerdown',
  (ev) => {
    if (menuKind === 'none') return
    const target = ev.target as Node
    if (menuLayerEl.contains(target) || target === rateEl || target === clarityEl || target === episodesEl || target === volBtnEl) return
    closeMenu()
  },
  true
)

function ratioFromEvent(ev: PointerEvent): number {
  const r = trackEl.getBoundingClientRect()
  return Math.min(1, Math.max(0, (ev.clientX - r.left) / Math.max(1, r.width)))
}

/** 悬停/拖动气泡：与大屏一致，显示指针处对应的时间 */
function showTip(ratio: number): void {
  if (duration <= 0) return
  tipEl.textContent = fmt(ratio * duration)
  tipEl.style.left = `${ratio * 100}%`
  tipEl.style.display = 'block'
}

trackEl.addEventListener('pointerdown', (ev) => {
  if (duration <= 0 || ev.button !== 0) return
  ev.preventDefault()
  scrubbing = true
  trackEl.classList.add('scrubbing')
  trackEl.setPointerCapture(ev.pointerId)
  const ratio = ratioFromEvent(ev)
  scrubPosition = ratio * duration
  showTip(ratio)
  paint()
})
trackEl.addEventListener('pointermove', (ev) => {
  if (duration <= 0) return
  const ratio = ratioFromEvent(ev)
  showTip(ratio)
  // 拖动过程只更新游标/气泡，零请求 —— 与大屏 onTrackMove 一致
  if (scrubbing) {
    scrubPosition = ratio * duration
    paint()
  }
})
trackEl.addEventListener('pointerup', (ev) => {
  if (!scrubbing) return
  if (trackEl.hasPointerCapture(ev.pointerId)) trackEl.releasePointerCapture(ev.pointerId)
  const target = scrubPosition
  scrubbing = false
  trackEl.classList.remove('scrubbing')
  seekTo(target)
})
trackEl.addEventListener('pointercancel', () => {
  scrubbing = false
  trackEl.classList.remove('scrubbing')
  paint()
})
trackEl.addEventListener('pointerleave', () => {
  if (!scrubbing) tipEl.style.display = 'none'
})

// ---- 视频区拖动窗口 ----
// hls：DOM 指针事件里做 5px 阈值判定后调用系统拖窗；
// mpv：画面是原生子窗口，DOM 收不到事件，由 Rust 侧把表面设为 HTCAPTION 完成拖动。
let dragOrigin: { x: number; y: number } | null = null
stageEl.addEventListener('pointerdown', (ev) => {
  if (ev.button !== 0) return
  dragOrigin = { x: ev.clientX, y: ev.clientY }
})
stageEl.addEventListener('pointermove', (ev) => {
  if (!dragOrigin) return
  if (Math.hypot(ev.clientX - dragOrigin.x, ev.clientY - dragOrigin.y) < 5) return
  dragOrigin = null
  void getCurrentWindow().startDragging().catch(() => {})
})
stageEl.addEventListener('pointerup', () => {
  dragOrigin = null
})
stageEl.addEventListener('pointercancel', () => {
  dragOrigin = null
})

window.addEventListener('keydown', (ev) => {
  if (ev.key === 'Escape') {
    if (fullscreen) {
      ev.preventDefault()
      void setMiniFullscreen(false)
    } else if (menuKind !== 'none') {
      closeMenu()
    } else {
      goBack()
    }
  } else if (ev.key === ' ' || ev.key === 'Spacebar') {
    ev.preventDefault()
    togglePlay()
  } else if (ev.key === 'ArrowLeft') seekTo(Math.max(0, position - 5))
  else if (ev.key === 'ArrowRight') seekTo(position + 5)
})

new ResizeObserver(() => queueRect()).observe(stageEl)
window.addEventListener('resize', () => {
  queueRect()
  // 系统层面改了窗口状态（F11 全屏 / Win+↑ 最大化）时把图标状态同步回来
  void getCurrentWindow()
    .isFullscreen()
    .then((v) => {
      if (typeof v === 'boolean' && v !== fullscreen) {
        fullscreen = v
        syncFullscreenIcon()
      }
    })
    .catch(() => {})
  void getCurrentWindow()
    .isMaximized()
    .then((v) => {
      if (typeof v === 'boolean' && v !== maximized) {
        maximized = v
        syncMaximizeIcon()
      }
    })
    .catch(() => {})
})
window.addEventListener('beforeunload', () => {
  hls?.destroy()
  hls = null
})

// 小窗自己的 hls 播放状态：500ms 一拍回报（timeupdate 在部分流上不够密）
window.setInterval(() => {
  if (engine === 'hls' && video && !video.paused) pushHlsState()
}, 500)

void listen<MiniCommand>('pf-mini-cmd', (event) => {
  const payload = event.payload
  if (payload.type === 'init') applyInit(payload)
  else if (payload.type === 'episodes') {
    episodes = payload.names.slice()
    episodeIndex = payload.index
    paint()
    if (menuKind === 'episodes') refreshMenu()
  } else if (payload.type === 'qualities') {
    qualityItems = payload.items.map((q) => ({
      ...q,
      meta: payload.items.length === 1 ? '源仅一档' : '',
      disabled: payload.items.length === 1
    }))
    activeQuality = payload.active
    paint()
    if (menuKind === 'quality') refreshMenu()
  } else applyState(payload)
})
  .then(() => {
    // 监听就绪后再握手：否则主窗口回的 init 可能早于订阅而丢失
    send({ type: 'ready' })
  })
  .catch((error) => {
    showHint(`小窗通信失败：${String(error)}`)
  })
