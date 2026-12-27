import { createApp } from 'vue'
import { createPinia } from 'pinia'
import '@arco-design/web-vue/es/button/style/css.js'
import '@arco-design/web-vue/es/input/style/css.js'
import '@arco-design/web-vue/es/progress/style/css.js'
import '@arco-design/web-vue/es/spin/style/css.js'
import '@arco-design/web-vue/es/tooltip/style/css.js'
import '../styles/global.css'
import './mobile.css'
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
