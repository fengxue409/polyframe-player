/**
 * P76 电视 / 投影仪遥控器空间导航。
 *
 * 按键来源（两者兼容，互不重复）：
 * - 原生转发：MainActivity.dispatchKeyEvent 把遥控器按键转成 `pf-remote` 自定义事件
 *   （软键盘弹出时原生不拦截，方向键交给输入法）；
 * - 兜底：WebView 直接把方向键投递成 keydown（USB 键盘 / 部分不拦截的设备）。
 *
 * 职责：方向键在可聚焦元素间做几何空间移动、OK 激活、聚焦高亮类、播放页按键转交，
 * 以及弹层打开/关闭时的焦点收拢与还原、range 控件的左右键直接调节、select 的 OK 循环切换。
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

/** 被 overflow:hidden / clip 祖先裁掉的元素（如轮播里未显示的其它 slide）不算可聚焦 */
function isClippedOut(el: HTMLElement): boolean {
  const rect = el.getBoundingClientRect()
  let parent = el.parentElement
  while (parent && parent !== document.body && parent !== document.documentElement) {
    // 应用外壳本身是 overflow:hidden，但内容区可滚动，不能把视口外的列表项当成被裁掉
    if (parent.classList.contains('mobile-app')) break
    const style = getComputedStyle(parent)
    const clipX = style.overflowX === 'hidden' || style.overflowX === 'clip'
    const clipY = style.overflowY === 'hidden' || style.overflowY === 'clip'
    if (clipX || clipY) {
      const pr = parent.getBoundingClientRect()
      const visibleX = !clipX || (rect.right > pr.left + 1 && rect.left < pr.right - 1)
      const visibleY = !clipY || (rect.bottom > pr.top + 1 && rect.top < pr.bottom - 1)
      if (!visibleX || !visibleY) return true
    }
    parent = parent.parentElement
  }
  return false
}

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
  if (isClippedOut(el)) return false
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
    const navBtns = list.filter((el) => el.closest('.m-nav'))
    const activeNav = navBtns.find((el) => el.classList.contains('active'))
    if (activeNav ?? navBtns[0]) {
      focusEl(activeNav ?? navBtns[0])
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

function move(dir: Dir, rootOverride?: HTMLElement): void {
  const root = rootOverride ?? scopeRoot()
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
  // 优先选择与当前元素在垂直方向有重叠的目标（同一行/列），避免斜向跳到更近但不同行的控件
  let lineBest: HTMLElement | null = null
  let lineScore = Number.POSITIVE_INFINITY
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
      // 水平移动用纵向区间距离，避免同一行里又高又宽的元素因中心点偏差被跳过
      cross = Math.max(0, Math.max(cr.top, r.top) - Math.min(cr.bottom, r.bottom))
      align = overlapRatio(r.top, r.bottom, cr.top, cr.bottom)
    } else if (dir === 'left') {
      if (ex >= cx - 4) continue
      primary = Math.max(0, cr.left - r.right)
      cross = Math.max(0, Math.max(cr.top, r.top) - Math.min(cr.bottom, r.bottom))
      align = overlapRatio(r.top, r.bottom, cr.top, cr.bottom)
    } else if (dir === 'down') {
      if (ey <= cy + 4) continue
      primary = Math.max(0, r.top - cr.bottom)
      // 纵向移动用横向区间距离：整行滑块/输入框虽然中心很偏，只要在正下方就优先命中
      cross = Math.max(0, Math.max(cr.left, r.left) - Math.min(cr.right, r.right))
      align = overlapRatio(r.left, r.right, cr.left, cr.right)
    } else {
      if (ey >= cy - 4) continue
      primary = Math.max(0, cr.top - r.bottom)
      cross = Math.max(0, Math.max(cr.left, r.left) - Math.min(cr.right, r.right))
      align = overlapRatio(r.left, r.right, cr.left, cr.right)
    }
    if (align > 0.05 && primary < lineScore) {
      lineScore = primary
      lineBest = el
    }
    const score = primary + cross * 2.2 - align * 160
    if (score < bestScore) {
      bestScore = score
      best = el
    }
  }
  const target = lineBest ?? best
  if (target) focusEl(target)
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

/** 原生 select：OK 循环切换到下一个可用选项（不占用左右键，保持遥控空间移动） */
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
  el.dispatchEvent(new Event('input', { bubbles: true }))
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
    if (['button', 'submit', 'reset', 'color', 'file'].includes(active.type)) {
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

  // 首页推荐位：焦点在推荐卡片上时，左右键直接切换轮播，而不是跳到其它控件
  if (activeOk && (key === 'left' || key === 'right')) {
    const hero = active!.closest<HTMLElement>('.hero')
    if (hero && !active!.closest('.dots') && !active!.closest('.car-btn')) {
      const arrow = hero.querySelector<HTMLElement>(key === 'left' ? '.car-btn.prev' : '.car-btn.next')
      if (arrow) {
        arrow.click()
        focusHoldUntil = performance.now() + 520
        window.setTimeout(() => {
          const live = hero.querySelector<HTMLElement>('.slide-live')
          const play = live?.parentElement?.querySelector<HTMLElement>('.slide-play')
          if (play && isVisible(play)) focusEl(play)
        }, 420)
        return
      }
    }
  }

  // 通用控件：左右键直接调整 range（select 不拦截方向键，保持遥控空间移动）
  if (activeOk && (key === 'left' || key === 'right')) {
    if (active instanceof HTMLInputElement && active.type === 'range') {
      adjustRange(active, key === 'right' ? 1 : -1)
      return
    }
  }

  if (key === 'menu') {
    if (activeOk) dispatchMenuKey(active)
    return
  }

  const modalOpen = root !== document

  // 设置页：分类与右侧面板之间左右切换时始终对齐当前分类，避免焦点落到其它分类
  if (!modalOpen && activeOk) {
    if (key === 'left' && active!.closest('.tv-set-panel')) {
      const cat = document.querySelector<HTMLElement>('.tv-set-cat.active')
      if (cat) {
        focusEl(cat)
        return
      }
    }
    if (key === 'right' && active!.classList.contains('tv-set-cat')) {
      active!.click()
      return
    }
  }

  // 设置页右侧面板内上下移动时限制在面板里，避免按到底部跳到左侧分类
  if (!modalOpen && activeOk && (key === 'up' || key === 'down')) {
    const panel = active!.closest<HTMLElement>('.tv-set-panel')
    if (panel) {
      move(key, panel)
      return
    }
  }

  if (route === 'player' && !modalOpen) {
    const errorPanel = activeOk ? active!.closest<HTMLElement>('.m-player-error') : null
    if (errorPanel) {
      if (key === 'up' || key === 'down' || key === 'left' || key === 'right') {
        move(key, errorPanel)
        return
      }
      if (key === 'ok') {
        activate()
        return
      }
    }
    const inControls = activeOk && !!active!.closest('.m-player-controls')
    if (inControls) {
      // 通知播放页重置控制条自动隐藏计时
      window.dispatchEvent(new CustomEvent('pf-player-activity'))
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

/** 仅文本录入控件需要把按键留给输入法；复选框、滑块、下拉框等仍由遥控导航接管 */
function isTextEntry(target: HTMLElement | null): boolean {
  if (!target) return false
  if (target.isContentEditable || target.tagName === 'TEXTAREA') return true
  if (target instanceof HTMLInputElement) {
    return !['checkbox', 'radio', 'range', 'color', 'button', 'submit', 'reset', 'file'].includes(target.type)
  }
  return false
}

function onKeyDown(ev: KeyboardEvent): void {
  const target = ev.target as HTMLElement | null
  if (isTextEntry(target)) return
  const key = KEYCODE_MAP[ev.keyCode]
  if (!key) return
  ev.preventDefault()
  ev.stopPropagation()
  handleKey(key, ev.repeat ? 1 : 0)
}

// 弹层打开时记住原来的焦点，关闭后还原；弹层内容变化时把焦点收拢到弹层内
let lastOutsideFocus: HTMLElement | null = null
let lastPageFocus: HTMLElement | null = null
let lastPageKey = ''
let wasInMask = false
let focusCheckTimer = 0
let focusHoldUntil = 0

/** 解析上次页面焦点：节点被列表重排/重建替换时，按 data-tv-focus-key 找回同一控件 */
function resolveLastFocus(): HTMLElement | null {
  if (lastPageKey) {
    const byKey = document.querySelector<HTMLElement>(
      `[data-tv-focus-key="${CSS.escape(lastPageKey)}"]`
    )
    if (byKey && isVisible(byKey)) return byKey
  }
  if (lastPageFocus && lastPageFocus.isConnected && isVisible(lastPageFocus)) return lastPageFocus
  return null
}

function restorePageFocus(): boolean {
  const el = resolveLastFocus()
  if (!el || el.matches(':disabled')) return false
  focusEl(el)
  return document.activeElement === el
}

/** 操作触发的异步请求会让控件短暂 disabled，此时先保持焦点不跳走，等恢复后再还回去 */
function waitingForDisabledRestore(): boolean {
  const el = resolveLastFocus()
  return !!el && el.matches(':disabled')
}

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
    if (restorePageFocus()) return
    focusInitial(document)
    return
  }
  if (document.documentElement.dataset.route === 'player') return
  if (!active || active === document.body || !isVisible(active)) {
    // 异步操作期间控件暂时 disabled：保持现状，等 disabled 移除后再还原焦点
    if (waitingForDisabledRestore()) return
    // 页面内操作导致节点重建时，优先回到操作前的控件，避免每次都被拉回左侧导航
    if (!restorePageFocus()) focusInitial(document)
    return
  }
  // Vue 更新 :class 时会重写 class 属性，把 tv-focused 擦掉；这里补回
  if (!active.classList.contains(FOCUS_CLASS)) markFocused(active)
}

function scheduleFocusCheck(): void {
  if (focusCheckTimer) return
  const wait = focusHoldUntil > performance.now() ? Math.max(60, focusHoldUntil - performance.now()) : 60
  focusCheckTimer = window.setTimeout(() => {
    focusCheckTimer = 0
    if (focusHoldUntil > performance.now()) {
      scheduleFocusCheck()
      return
    }
    syncFocusScope()
  }, wait)
}

export function initTvNav(): void {
  window.addEventListener('pf-remote', onRemoteEvent)
  window.addEventListener('keydown', onKeyDown, true)
  document.addEventListener('focusin', (ev) => {
    const el = ev.target as HTMLElement | null
    if (!el || el === document.body) return
    markFocused(el)
    if (!el.closest(MASK_SELECTOR)) {
      lastPageFocus = el
      lastPageKey = el.dataset.tvFocusKey || ''
    }
  })

  // 弹层/弹窗出现或消失时收拢、还原焦点；disabled 变化用于等待异步操作结束后还原焦点
  const bodyObserver = new MutationObserver(scheduleFocusCheck)
  bodyObserver.observe(document.body, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ['disabled']
  })

  // 路由切换后把焦点拉回当前页面的第一个可聚焦元素（播放页自己管理焦点）
  const routeObserver = new MutationObserver(() => {
    window.setTimeout(() => {
      if (document.documentElement.dataset.route === 'player') return
      // 播放页退出时会把方向锁恢复 auto，电视/投影仪始终锁横屏
      void window.polyframe?.setOrientation?.('landscape').catch(() => {})
      wasInMask = false
      lastOutsideFocus = null
      lastPageFocus = null
      lastPageKey = ''
      focusHoldUntil = 0
      const active = document.activeElement as HTMLElement | null
      const route = document.documentElement.dataset.route
      const content = document.querySelector<HTMLElement>('.m-content')
      const list = content ? focusables(content) : []
      const isSubpage =
        ['settings', 'parse', 'netdisk', 'magnet'].includes(route ?? '') && !document.querySelector('.me-view')
      // 从「我的」进入设置/解析/网盘/磁力等二级页时，焦点直接落在页面内容里，不用再按一次右键
      if (isSubpage && list.length && (!active || active === document.body || active.closest('.m-nav') || !isVisible(active))) {
        focusEl(list[0])
        return
      }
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
