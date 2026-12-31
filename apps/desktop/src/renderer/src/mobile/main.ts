import { createApp } from 'vue'
import { createPinia } from 'pinia'
import '@arco-design/web-vue/es/button/style/css.js'
import '@arco-design/web-vue/es/input/style/css.js'
import '@arco-design/web-vue/es/progress/style/css.js'
import '@arco-design/web-vue/es/spin/style/css.js'
import '@arco-design/web-vue/es/tooltip/style/css.js'
import '../styles/global.css'
import './mobile.css'
import './tv.css'
import { initTvNav, tvState } from './tv-nav'
import { connectDesktop } from '../lib/desktop'
import MobileApp from './MobileApp.vue'
import { useCatalogStore } from '../stores/catalog'
import { useHistoryStore } from '../stores/history'
import { useMagnetStore } from '../stores/magnet'
import { usePlayerStore } from '../stores/player'

document.documentElement.dataset.platform = 'android'
connectDesktop()
const pinia = createPinia()
createApp(MobileApp).use(pinia).mount('#app')

/** P76：电视 / 投影仪检测（无触摸屏或 TV UI 模式），启用遥控器空间导航与横屏大屏布局 */
function applyTvZoom(): void {
  // 以 1280×720 为逻辑设计稿：1080p 放大 1.5，720p 保持 1，4K 放大到 3
  const zoom = Math.min(3, Math.max(1, Math.min(window.innerWidth / 1280, window.innerHeight / 720)))
  document.documentElement.style.setProperty('--tv-zoom', zoom.toFixed(2))
}

function detectTv(): void {
  const enable = (tv: boolean): void => {
    document.documentElement.dataset.tv = tv ? '1' : '0'
    tvState.value = tv
    if (!tv) return
    applyTvZoom()
    window.addEventListener('resize', applyTvZoom)
    initTvNav()
    void window.polyframe?.setOrientation?.('landscape').catch(() => {})
  }
  void (async () => {
    let tv = navigator.maxTouchPoints === 0
    try {
      const info = await window.polyframe?.tvInfo?.()
      if (info) tv = !!info.tv
    } catch {
      // 原生不可用时按无触摸点兜底
    }
    enable(tv)
  })()
}
detectTv()

// 诊断：与桌面端同口径，把渲染层异常落盘到应用私有目录日志
const diag = (tag: string, msg: string): void => window.polyframe?.diag?.(tag, msg)
const NOISE = /ResizeObserver loop/i
window.addEventListener('error', (e) => {
  if (NOISE.test(e.message)) return
  diag('ui-error', `${e.message} @${e.filename}:${e.lineno}:${e.colno}`)
})
window.addEventListener('unhandledrejection', (e) => {
  const r = e.reason as { message?: string } | string | undefined
  const text = String(typeof r === 'object' ? (r?.message ?? JSON.stringify(r)) : r)
  if (NOISE.test(text)) return
  diag('ui-reject', text)
})

if (import.meta.env.DEV && location.search.includes('uitest')) {
  const w = window as unknown as Record<string, unknown>
  w.__pfCatalog = useCatalogStore(pinia)
  w.__pfMagnet = useMagnetStore(pinia)
  w.__pfPlayer = usePlayerStore(pinia)
  w.__pfHistory = useHistoryStore(pinia)
}

requestAnimationFrame(() => {
  const p = usePlayerStore(pinia)
  diag(
    'ui-env',
    `platform=android viewport=${window.innerWidth}x${window.innerHeight} dpr=${window.devicePixelRatio} ` +
      `theme=${document.documentElement.dataset.theme ?? '-'} engine=${p.engine} ` +
      `ua="${navigator.userAgent.slice(0, 120)}"`
  )
})
