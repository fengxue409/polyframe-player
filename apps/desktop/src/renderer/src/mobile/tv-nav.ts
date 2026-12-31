/**
 * P76 电视 / 投影仪遥控器空间导航。
 *
 * 按键来源（两者兼容，互不重复）：
 * - 原生转发：MainActivity.dispatchKeyEvent 把遥控器按键转成 `pf-remote` 自定义事件
 *   （软键盘弹出时原生不拦截，方向键交给输入法）；
 * - 兜底：WebView 直接把方向键投递成 keydown（USB 键盘 / 部分不拦截的设备）。
 *
 * 职责：方向键在可聚焦元素间做几何空间移动、OK 激活、聚焦高亮类、播放页按键转交。
 */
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

const KEYCODE_MAP: Record<number, string> = {
  19: 'up',
  20: 'down',
  21: 'left',
  22: 'right',
  23: 'ok',
  13: 'ok',
  66: 'ok',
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
  const anyEl = el as HTMLElement & {
    checkVisibility?: (options?: Record<string, boolean>) => boolean
  }
  if (typeof anyEl.checkVisibility === 'function') {
    if (!anyEl.checkVisibility({ opacityProperty: true, visibilityProperty: true })) return false
  }
  const rect = el.getBoundingClientRect()
  if (rect.width < 2 || rect.height < 2) return false
  const style = getComputedStyle(el)
  if (style.visibility === 'hidden' || style.display === 'none') return false
  return true
}

/** 弹层打开时，把导航范围限制在最上层弹层内 */
function scopeRoot(): ParentNode {
  const masks = document.querySelectorAll<HTMLElement>('.m-sheet-mask, .modal-mask')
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
    el.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'smooth' })
  } catch {
    el.scrollIntoView()
  }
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
    focusEl(list[0])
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

function activate(): void {
  const root = scopeRoot()
  const active = document.activeElement as HTMLElement | null
  if (
    !active ||
    active === document.body ||
    !isVisible(active) ||
    (root !== document && !root.contains(active))
  ) {
    const first = focusables(root)[0]
    if (first) focusEl(first)
    return
  }
  const tag = active.tagName
  if (tag === 'INPUT' || tag === 'TEXTAREA') {
    active.focus()
    void window.polyframe?.showKeyboard?.().catch(() => {})
    return
  }
  active.click()
}

function focusFirst(): void {
  const root = scopeRoot()
  const list = focusables(root)
  if (!list.length) return
  focusEl(list[0])
}

function handleKey(key: string, repeat: number): void {
  const route = document.documentElement.dataset.route
  if (route === 'player') {
    const active = document.activeElement as HTMLElement | null
    const inControls =
      !!active && active !== document.body && !!active.closest('.m-player-controls') && isVisible(active)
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

export function initTvNav(): void {
  window.addEventListener('pf-remote', onRemoteEvent)
  window.addEventListener('keydown', onKeyDown, true)
  document.addEventListener('focusin', (ev) => {
    const el = ev.target as HTMLElement | null
    if (el && el !== document.body) markFocused(el)
  })
  // 路由切换后把焦点拉回当前页面的第一个可聚焦元素（播放页自己管理焦点）
  const observer = new MutationObserver(() => {
    window.setTimeout(() => {
      if (document.documentElement.dataset.route === 'player') return
      // 播放页退出时会把方向锁恢复 auto，电视/投影仪始终锁横屏
      void window.polyframe?.setOrientation?.('landscape').catch(() => {})
      const active = document.activeElement as HTMLElement | null
      if (!active || active === document.body || !isVisible(active)) focusFirst()
    }, 120)
  })
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-route'] })
  window.setTimeout(() => {
    if (document.documentElement.dataset.route !== 'player') focusFirst()
  }, 700)
}
