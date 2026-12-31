/**
 * P76 电视 / 投影仪遥控器空间导航。
 *
 * 按键来源（两者兼容，互不重复）：
 * - 原生转发：MainActivity.dispatchKeyEvent 把遥控器按键转成 `pf-remote` 自定义事件
 *   （软键盘弹出时原生不拦截，方向键交给输入法）；
 * - 兜底：WebView 直接把方向键投递成 keydown（USB 键盘 / 部分不拦截的设备）。
 *
 * 职责：方向键在可聚焦元素间做几何空间移动、OK 激活、聚焦高亮类、播放页按键转交，
 * 以及弹层打开/关闭时的焦点收拢与还原、range/select 控件的左右键直接调节。
 */
import { ref } from 'vue'

/** 当前是否处于电视 / 投影仪模式（由 main.ts 检测后写入，组件可响应式读取） */
export const tvState = ref(false)

interface RemoteDetail {
  key: string
  repeat?: number
}

type Dir = 'up' | 'down' | 'left' | 'right'

const FOCUSABLE = [
  'button:not([disabled])',
  'a[href]',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[role="button"]:not([aria-disabled="true"])',
  '[tabindex]:not([tabindex="-1"])'
].join(',')

const MASK_SELECTOR = '.m-sheet-mask, .modal-mask, .tv-mask, .c-menu'

const KEYCODE_MAP: Record<number, string> = {
  19: 'up',
  20: 'down',
  21: 'left',
  22: 'right',
  23: 'ok',
  13: 'ok',
  66: 'ok',
  32: 'ok',
  38: 'up',
  40: 'down',
  37: 'left',
  39: 'right',
  179: 'playpause',
  85: 'playpause',
  126: 'play',
  127: 'pause',
  176: 'next',
  208: 'next',
  177: 'prev',
  209: 'prev',
  82: 'menu'
}

const FOCUS_CLASS = 'tv-focused'

function isVisible(el: HTMLElement): boolean {
  if (!el.isConnected) return false
  if (el.closest('[hidden]')) return false
  // 播放页控制条隐藏时，内部按钮仍然有尺寸，但不应被当成可聚焦目标
  if (el.closest('.hidden-ui')) return false
  if (el.closest('[aria-hidden="true"]')) return false
  const anyEl = el as HTMLElement & {
    checkVisibility?: (options?: Record<string, boolean>) => boolean
  }
  if (typeof anyEl.checkVisibility === 'function') {
    if (!anyEl.checkVisibility({ opacityProperty: true, visibilityProperty: true })) return false
  }
  const rect = el.getBoundingClientRect()
  if (rect.width < 2 || rect.height < 2) return false
  const style = getComputedStyle(el)
  if (style.visibility === 'hidden' || style.display === 'none' || style.opacity === '0') return false
  return true
}

/** 弹层打开时，把导航范围限制在最上层弹层内 */
function scopeRoot(): ParentNode {
  const masks = document.querySelectorAll<HTMLElement>(MASK_SELECTOR)
  for (let i = masks.length - 1; i >= 0; i--) {
    if (isVisible(masks[i])) return masks[i]
  }
  return document
}

function focusables(root: ParentNode): HTMLElement[] {
  const list: HTMLElement[] = []
  root.querySelectorAll<HTMLElement>(FOCUSABLE).forEach((el) => {
    if (el.dataset.tvSkip === '1') return
    if (isVisible(el)) list.push(el)
  })
  return list
}

function markFocused(el: HTMLElement | null): void {
  document.querySelectorAll(`.${FOCUS_CLASS}`).forEach((old) => old.classList.remove(FOCUS_CLASS))
  el?.classList.add(FOCUS_CLASS)
}

function focusEl(el: HTMLElement | null): void {
  if (!el) return
  markFocused(el)
  el.focus({ preventScroll: true })
  try {
    el.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'auto' })
  } catch {
    el.scrollIntoView()
  }
}

/** 聚焦弹层内首选目标：优先 data-tv-autofocus，其次第一个可聚焦元素；整页优先落在左侧主导航 */
function focusInitial(root: ParentNode): void {
  const list = focusables(root)
  if (!list.length) return
  const preferred = list.find((el) => el.dataset.tvAutofocus === '1')
  if (preferred) {
    focusEl(preferred)
    return
  }
  if (root === document) {
    const navBtn = list.find((el) => el.closest('.m-nav'))
    if (navBtn) {
      focusEl(navBtn)
      return
    }
  }
  focusEl(list[0])
}

function overlapRatio(a1: number, a2: number, b1: number, b2: number): number {
  const overlap = Math.min(a2, b2) - Math.max(a1, b1)
  if (overlap <= 0) return 0
  const minLen = Math.min(a2 - a1, b2 - b1)
  return minLen > 0 ? overlap / minLen : 0
}

function move(dir: Dir): void {
  const root = scopeRoot()
  const list = focusables(root)
  if (!list.length) return
  const active = document.activeElement as HTMLElement | null
  const cur =
    active && active !== document.body && isVisible(active) && (root === document || root.contains(active))
      ? active
      : null
  if (!cur) {
    focusInitial(root)
    return
  }
  const cr = cur.getBoundingClientRect()
  const cx = cr.left + cr.width / 2
  const cy = cr.top + cr.height / 2
  let best: HTMLElement | null = null
  let bestScore = Number.POSITIVE_INFINITY
  for (const el of list) {
    if (el === cur || cur.contains(el) || el.contains(cur)) continue
    const r = el.getBoundingClientRect()
    const ex = r.left + r.width / 2
    const ey = r.top + r.height / 2
    let primary = 0
    let cross = 0
    let align = 0
    if (dir === 'right') {
      if (ex <= cx + 4) continue
      primary = Math.max(0, r.left - cr.right)
      cross = Math.abs(ey - cy)
      align = overlapRatio(r.top, r.bottom, cr.top, cr.bottom)
    } else if (dir === 'left') {
      if (ex >= cx - 4) continue
      primary = Math.max(0, cr.left - r.right)
      cross = Math.abs(ey - cy)
      align = overlapRatio(r.top, r.bottom, cr.top, cr.bottom)
    } else if (dir === 'down') {
      if (ey <= cy + 4) continue
      primary = Math.max(0, r.top - cr.bottom)
      cross = Math.abs(ex - cx)
      align = overlapRatio(r.left, r.right, cr.left, cr.right)
    } else {
      if (ey >= cy - 4) continue
      primary = Math.max(0, cr.top - r.bottom)
      cross = Math.abs(ex - cx)
      align = overlapRatio(r.left, r.right, cr.left, cr.right)
    }
    const score = primary + cross * 2.2 - align * 160
    if (score < bestScore) {
      bestScore = score
      best = el
    }
  }
  if (best) focusEl(best)
}

/** 遥控器左右键直接调节进度条 / 滑块，不移动焦点 */
function adjustRange(el: HTMLInputElement, dir: 1 | -1): void {
  const min = Number(el.min || 0)
  const max = Number(el.max || 100)
  const rawStep = el.dataset.tvStep || el.step
  let step = Number(rawStep)
  if (!Number.isFinite(step) || step <= 0) step = (max - min) / 20 || 1
  const cur = Number(el.value || 0)
  const next = Math.min(max, Math.max(min, Number((cur + dir * step).toFixed(6))))
  if (next === cur) return
  el.value = String(next)
  el.dispatchEvent(new Event('input', { bubbles: true }))
  el.dispatchEvent(new Event('change', { bubbles: true }))
}

/** 原生 select 没有自定义弹层时，左右键直接切换选项 */
function adjustSelect(el: HTMLSelectElement, dir: 1 | -1): void {
  if (el.disabled) return
  const opts = Array.from(el.options)
  if (!opts.length) return
  let next = el.selectedIndex + dir
  while (next >= 0 && next < opts.length && opts[next].disabled) next += dir
  if (next < 0 || next >= opts.length) return
  el.selectedIndex = next
  el.dispatchEvent(new Event('change', { bubbles: true }))
}

/** 无法拉起系统选择器时，OK 循环切换到下一个可用选项 */
function cycleSelect(el: HTMLSelectElement): void {
  if (el.disabled) return
  const opts = Array.from(el.options)
  if (opts.length < 2) return
  let next = el.selectedIndex + 1
  for (let i = 0; i < opts.length; i++) {
    if (next >= opts.length) next = 0
    if (!opts[next].disabled) break
    next++
  }
  if (next === el.selectedIndex) return
  el.selectedIndex = next
  el.dispatchEvent(new Event('change', { bubbles: true }))
}

function activate(): void {
  const root = scopeRoot()
  const active = document.activeElement as HTMLElement | null
  if (
    !active ||
    active === document.body ||
    !isVisible(active) ||
    (root !== document && !root.contains(active))
  ) {
    focusInitial(root)
    return
  }
  if (active instanceof HTMLInputElement) {
    if (active.type === 'range') return
    if (active.type === 'checkbox' || active.type === 'radio') {
      active.click()
      return
    }
    active.focus()
    void window.polyframe?.showKeyboard?.().catch(() => {})
    return
  }
  if (active.tagName === 'TEXTAREA') {
    active.focus()
    void window.polyframe?.showKeyboard?.().catch(() => {})
    return
  }
  if (active instanceof HTMLSelectElement) {
    const picker = active as HTMLSelectElement & { showPicker?: () => void }
    try {
      if (typeof picker.showPicker === 'function') {
        picker.showPicker()
        return
      }
    } catch {
      /* 不支持 showPicker 或被拒时退回循环切换 */
    }
    cycleSelect(active)
    return
  }
  active.click()
}

function dispatchMenuKey(active: HTMLElement): void {
  const rect = active.getBoundingClientRect()
  active.dispatchEvent(
    new MouseEvent('contextmenu', {
      bubbles: true,
      cancelable: true,
      clientX: rect.left + 12,
      clientY: rect.top + 12
    })
  )
}

function handleKey(key: string, repeat: number): void {
  const route = document.documentElement.dataset.route
  const root = scopeRoot()
  const active = document.activeElement as HTMLElement | null
  const activeOk =
    !!active &&
    active !== document.body &&
    isVisible(active) &&
    (root === document || root.contains(active))
  if (activeOk && !active!.classList.contains(FOCUS_CLASS)) markFocused(active)

  // 通用控件：左右键直接调整 range / select
  if (activeOk && (key === 'left' || key === 'right')) {
    if (active instanceof HTMLInputElement && active.type === 'range') {
      adjustRange(active, key === 'right' ? 1 : -1)
      return
    }
    if (active instanceof HTMLSelectElement) {
      adjustSelect(active, key === 'right' ? 1 : -1)
      return
    }
  }

  if (key === 'menu') {
    if (activeOk) dispatchMenuKey(active)
    return
  }

  const modalOpen = root !== document

  if (route === 'player' && !modalOpen) {
    const inControls = activeOk && !!active!.closest('.m-player-controls')
    if (inControls) {
      if (key === 'up' || key === 'down' || key === 'left' || key === 'right') {
        move(key)
        return
      }
      if (key === 'ok') {
        activate()
        return
      }
    }
    // 其余按键交给播放页（左右快进快退、OK 播放/暂停、上下唤出控制条）
    window.dispatchEvent(new CustomEvent('pf-tv-key', { detail: { key, repeat } }))
    return
  }

  if (key === 'up' || key === 'down' || key === 'left' || key === 'right') {
    move(key)
  } else if (key === 'ok') {
    activate()
  }
}

function onRemoteEvent(ev: Event): void {
  const detail = (ev as CustomEvent<RemoteDetail>).detail
  if (!detail?.key) return
  handleKey(detail.key, detail.repeat ?? 0)
}

function onKeyDown(ev: KeyboardEvent): void {
  const target = ev.target as HTMLElement | null
  const tag = target?.tagName
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target?.isContentEditable) return
  const key = KEYCODE_MAP[ev.keyCode]
  if (!key) return
  ev.preventDefault()
  ev.stopPropagation()
  handleKey(key, ev.repeat ? 1 : 0)
}

// 弹层打开时记住原来的焦点，关闭后还原；弹层内容变化时把焦点收拢到弹层内
let lastOutsideFocus: HTMLElement | null = null
let wasInMask = false
let focusCheckTimer = 0

function syncFocusScope(): void {
  const root = scopeRoot()
  const active = document.activeElement as HTMLElement | null
  if (root !== document) {
    const inside = !!active && active !== root && root.contains(active) && isVisible(active)
    if (!inside) {
      if (!wasInMask) {
        if (active && active !== document.body && isVisible(active)) lastOutsideFocus = active
      }
      wasInMask = true
      focusInitial(root)
      return
    }
    wasInMask = true
    return
  }
  if (wasInMask) {
    wasInMask = false
    if (lastOutsideFocus && lastOutsideFocus.isConnected && isVisible(lastOutsideFocus)) {
      focusEl(lastOutsideFocus)
      lastOutsideFocus = null
      return
    }
    lastOutsideFocus = null
  }
  if (document.documentElement.dataset.route === 'player') return
  if (!active || active === document.body || !isVisible(active)) {
    focusInitial(document)
    return
  }
  // Vue 更新 :class 时会重写 class 属性，把 tv-focused 擦掉；这里补回
  if (!active.classList.contains(FOCUS_CLASS)) markFocused(active)
}

function scheduleFocusCheck(): void {
  if (focusCheckTimer) return
  focusCheckTimer = window.setTimeout(() => {
    focusCheckTimer = 0
    syncFocusScope()
  }, 60)
}

export function initTvNav(): void {
  window.addEventListener('pf-remote', onRemoteEvent)
  window.addEventListener('keydown', onKeyDown, true)
  document.addEventListener('focusin', (ev) => {
    const el = ev.target as HTMLElement | null
    if (el && el !== document.body) markFocused(el)
  })

  // 弹层/弹窗出现或消失时收拢、还原焦点
  const bodyObserver = new MutationObserver(scheduleFocusCheck)
  bodyObserver.observe(document.body, { childList: true, subtree: true })

  // 路由切换后把焦点拉回当前页面的第一个可聚焦元素（播放页自己管理焦点）
  const routeObserver = new MutationObserver(() => {
    window.setTimeout(() => {
      if (document.documentElement.dataset.route === 'player') return
      // 播放页退出时会把方向锁恢复 auto，电视/投影仪始终锁横屏
      void window.polyframe?.setOrientation?.('landscape').catch(() => {})
      wasInMask = false
      lastOutsideFocus = null
      const active = document.activeElement as HTMLElement | null
      if (!active || active === document.body || !isVisible(active)) {
        focusInitial(document)
      } else if (!active.classList.contains(FOCUS_CLASS)) {
        markFocused(active)
      }
    }, 120)
  })
  routeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['data-route'] })
  window.setTimeout(() => {
    if (document.documentElement.dataset.route !== 'player') focusInitial(document)
  }, 700)
}
