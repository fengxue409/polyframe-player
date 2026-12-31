<script setup lang="ts">
/**
 * P60 Android 移动壳：
 * - 底部导航：首页 / 历史 / 任务 / 我的（设置 + 解析/网盘/磁力）
 * - 复用桌面视图（HomeView/HistoryView/TasksView/SettingsView/ParseView/NetdiskView/MagnetView）
 *   与全部 Pinia stores；桌面专属能力在移动端由 Android 桥降级/替换
 * - 播放页独立为 MobilePlayerView（ExoPlayer 原生表面 + 弹幕/控制层）
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { ConfigProvider as AConfigProvider } from '@arco-design/web-vue'
import zhCN from '@arco-design/web-vue/es/locale/lang/zh-cn'
import { exit, onBackButtonPress } from '@tauri-apps/api/app'
import { usePlayerStore, type AppRoute } from '../stores/player'
import { useCatalogStore } from '../stores/catalog'
import { useDanmakuStore } from '../stores/danmaku'
import { useParseStore } from '../stores/parse'
import { useUpdateStore } from '../stores/update'
import HomeView from '../components/HomeView.vue'
import HistoryView from '../components/HistoryView.vue'
import TasksView from '../components/TasksView.vue'
import SettingsView from '../components/SettingsView.vue'
import ParseView from '../components/ParseView.vue'
import NetdiskView from '../components/NetdiskView.vue'
import MagnetView from '../components/MagnetView.vue'
import CatalogDetailModal from '../components/CatalogDetailModal.vue'
import UpdateReadyModal from '../components/UpdateReadyModal.vue'
import MobilePlayerView from './MobilePlayerView.vue'
import MobileMeView from './MobileMeView.vue'
import TvSettingsView from './TvSettingsView.vue'
import { tvState } from './tv-nav'
import appIcon from '../assets/icon.png'

const store = usePlayerStore()
const isTv = tvState
const catalog = useCatalogStore()
const dm = useDanmakuStore()
const parse = useParseStore()
const update = useUpdateStore()
update.init()

type Tab = 'home' | 'history' | 'tasks' | 'me'
const meRoutes: AppRoute[] = ['settings', 'parse', 'netdisk', 'magnet']
const isMe = computed(() => meRoutes.includes(store.route))
const activeTab = computed<Tab>(() => {
  if (store.route === 'home' || store.route === 'player') return 'home'
  if (store.route === 'history') return 'history'
  if (store.route === 'tasks') return 'tasks'
  return 'me'
})

const downloadingCount = computed(
  () => store.tasks.filter((t) => t.status === 'downloading' && t.cacheMode !== 'online').length
)

/** 「我的」先进入放映厅首页；设置/解析/网盘/磁力作为二级子页 */
const meHub = ref(true)
const settingsInitial = ref<string | undefined>(undefined)

function pickTab(tab: Tab): void {
  if (tab === 'me') {
    settingsInitial.value = undefined
    meHub.value = true
    if (store.route !== 'settings') store.go('settings')
    return
  }
  meHub.value = false
  store.go(tab)
}

function openMe(pane: 'settings' | 'parse' | 'netdisk' | 'magnet', section?: string): void {
  meHub.value = false
  settingsInitial.value = section
  if (pane === 'settings') {
    if (store.route !== 'settings') store.go('settings')
    return
  }
  store.go(pane)
}

/** 播放页返回目标：从哪个 Tab 进播放就回哪个 Tab */
const returnRoute = ref<AppRoute>('home')
let lastNonPlayer: AppRoute = 'home'
let exitArmed = false
watch(
  () => store.route,
  (next: AppRoute, prev: AppRoute | undefined) => {
    document.documentElement.dataset.route = next
    exitArmed = false
    if (next === 'player') {
      if (prev && prev !== 'player') {
        lastNonPlayer = prev
        returnRoute.value = prev
      }
    } else if (prev === 'player') {
      if (meRoutes.includes(next)) lastNonPlayer = next
    } else {
      lastNonPlayer = next
    }
  },
  { immediate: true }
)

function leavePlayer(): void {
  const target = returnRoute.value && returnRoute.value !== 'player' ? returnRoute.value : lastNonPlayer
  store.go(target || 'home')
}

const detailToast = ref('')
let detailToastTimer: ReturnType<typeof setTimeout> | null = null
function onDetailToast(msg: string): void {
  detailToast.value = msg
  if (detailToastTimer) clearTimeout(detailToastTimer)
  detailToastTimer = setTimeout(() => (detailToast.value = ''), 2600)
}

function armExit(): void {
  if (exitArmed) {
    exitArmed = false
    if (detailToastTimer) clearTimeout(detailToastTimer)
    detailToast.value = ''
    void exit(0).catch(() => {})
    return
  }
  exitArmed = true
  detailToast.value = '再按一次返回键退出应用'
  if (detailToastTimer) clearTimeout(detailToastTimer)
  detailToastTimer = setTimeout(() => {
    detailToast.value = ''
    exitArmed = false
  }, 2200)
}

async function handleBack(): Promise<void> {
  // 0) 子视图先拦截（如播放页内的选集/片源弹层）
  const req = new CustomEvent('pf-back-request', { cancelable: true })
  window.dispatchEvent(req)
  if (req.defaultPrevented) return
  // 1) 详情弹层优先关闭
  if (catalog.detail || catalog.detailLoading) {
    catalog.closeDetail()
    return
  }
  const r = store.route
  // 2) 播放页：退出播放返回来源页（组件卸载时停播并落进度）
  if (r === 'player') {
    leavePlayer()
    return
  }
  // 3) 我的二级子页 → 回放映厅首页；「我的」首页或其它非首页 → 回首页
  if (meRoutes.includes(r)) {
    if (r !== 'settings') {
      settingsInitial.value = undefined
      meHub.value = true
      store.go('settings')
      return
    }
    if (!meHub.value) {
      settingsInitial.value = undefined
      meHub.value = true
      return
    }
    store.go('home')
    return
  }
  if (r !== 'home') {
    store.go('home')
    return
  }
  // 4) 首页再按返回：电视/投影仪需连续两次返回才退出，避免误触直接退出
  if (isTv.value) {
    armExit()
    return
  }
  void exit(0).catch(() => {})
}

// 浏览器预览自测入口：模拟 Android 系统返回键（仅开发模式 ?uitest 可用）
if (import.meta.env.DEV && location.search.includes('uitest')) {
  ;(window as unknown as Record<string, unknown>).__pfBack = () => {
    void handleBack()
  }
}

// 后台下载保活：有任务下载时启动前台服务 + 常驻通知
let lastKeepAlive = ''
let keepAliveTimer: ReturnType<typeof setTimeout> | null = null
const keepAliveText = computed(() => {
  const t = store.tasks.find((x) => x.status === 'downloading' && x.cacheMode !== 'online')
  return t ? `正在缓存：${t.title || t.url}` : ''
})
// 起停都做防抖：避免任务状态在极短时间内抖动导致前台服务「刚 start 就 stop」被系统判罚
watch(
  [downloadingCount, keepAliveText] as const,
  ([count, text]) => {
    const active = count > 0
    const signature = active ? `1|${text}` : '0'
    if (signature === lastKeepAlive) return
    lastKeepAlive = signature
    if (keepAliveTimer) clearTimeout(keepAliveTimer)
    keepAliveTimer = setTimeout(
      () => {
        keepAliveTimer = null
        void window.polyframe
          ?.keepAlive?.({ active, title: '聚影播放器', text: text || '后台缓存中' })
          ?.catch(() => {})
      },
      active ? 900 : 2600
    )
  },
  { immediate: true }
)

const unsubs: Array<() => void> = []
onMounted(() => {
  void store.init()
  void dm.init()

  // 通知栏/锁屏媒体控制
  unsubs.push(
    window.polyframe?.onRemote?.((payload) => {
      if (payload.action === 'toggle') {
        if (store.engine === 'exo') void store.exoTogglePause()
        return
      }
      if (payload.action === 'stop') {
        store.stop()
        return
      }
      if (payload.action === 'next') {
        if (catalog.nextEpisode) void catalog.playNext().catch(() => {})
        return
      }
      if (payload.action === 'prev') {
        if (catalog.queueIndex > 0) void catalog.playAt(catalog.queueIndex - 1, true).catch(() => {})
      }
    }) ?? (() => {})
  )

  // 应用内解析页捕获到媒体地址 → 直接起播
  unsubs.push(
    window.polyframe?.onParseFound?.((payload) => {
      const url = payload?.url
      if (!url) return
      detailToast.value = '已捕获媒体地址，开始播放'
      void parse.play(url, '解析播放').catch((e: Error) => {
        detailToast.value = `播放失败：${e.message}`
      })
    }) ?? (() => {})
  )

  // 画中画态：交给 CSS 隐藏控制层
  unsubs.push(
    window.polyframe?.onPip?.((inPip) => {
      document.documentElement.dataset.pip = inPip ? '1' : '0'
      window.dispatchEvent(new CustomEvent('pf-pip', { detail: inPip }))
    }) ?? (() => {})
  )

  // 系统返回键 / 手势
  void onBackButtonPress(() => {
    void handleBack()
  })
    .then((listener) => {
      unsubs.push(() => void listener.unregister().catch(() => {}))
    })
    .catch((error) => console.warn('[back]', error))
})

onBeforeUnmount(() => {
  for (const off of unsubs) off()
  if (detailToastTimer) clearTimeout(detailToastTimer)
  if (keepAliveTimer) clearTimeout(keepAliveTimer)
})
</script>

<template>
  <AConfigProvider :locale="zhCN">
    <div class="mobile-app">
      <main v-show="store.route !== 'player'" class="content m-content">
        <!-- 首页保活：从播放页返回保留滚动位置与筛选状态 -->
        <HomeView v-show="store.route === 'home'" />
        <HistoryView v-if="store.route === 'history'" />
        <TasksView v-if="store.route === 'tasks'" />
        <template v-if="isMe">
          <MobileMeView v-if="meHub" @open="openMe" />
          <TvSettingsView
            v-else-if="store.route === 'settings' && isTv"
            :initial-section="settingsInitial"
          />
          <SettingsView
            v-else-if="store.route === 'settings'"
            :initial-section="settingsInitial"
          />
          <ParseView v-else-if="store.route === 'parse'" />
          <NetdiskView v-else-if="store.route === 'netdisk'" />
          <MagnetView v-else-if="store.route === 'magnet'" />
        </template>
      </main>

      <MobilePlayerView v-if="store.route === 'player'" @back="handleBack" />

      <nav v-if="store.route !== 'player'" class="m-nav" aria-label="主导航">
        <div v-if="isTv" class="m-nav-brand" aria-hidden="true">
          <img :src="appIcon" alt="" />
          <span>聚影</span>
        </div>
        <button :class="{ active: activeTab === 'home' }" :aria-current="activeTab === 'home' ? 'page' : undefined" @click="pickTab('home')">
          <span class="m-nav-ico">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
              <path d="M3 10.5 12 3l9 7.5" /><path d="M5 9.5V21h14V9.5" /><path d="M9.5 21v-6h5v6" />
            </svg>
          </span>
          <span class="m-nav-label">首页</span>
        </button>
        <button :class="{ active: activeTab === 'history' }" :aria-current="activeTab === 'history' ? 'page' : undefined" @click="pickTab('history')">
          <span class="m-nav-ico">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
              <circle cx="12" cy="12" r="9" /><path d="M12 7v5l3.2 2" />
            </svg>
          </span>
          <span class="m-nav-label">历史</span>
        </button>
        <button :class="{ active: activeTab === 'tasks' }" :aria-current="activeTab === 'tasks' ? 'page' : undefined" @click="pickTab('tasks')">
          <span class="m-nav-ico">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
              <path d="M12 3v11" /><path d="m7.5 10 4.5 4.5L16.5 10" /><path d="M4 17.5V20h16v-2.5" />
            </svg>
          </span>
          <span class="m-nav-label">任务</span>
          <i v-if="downloadingCount > 0" class="m-nav-dot">{{ downloadingCount > 99 ? '99+' : downloadingCount }}</i>
        </button>
        <button :class="{ active: activeTab === 'me' }" :aria-current="activeTab === 'me' ? 'page' : undefined" @click="pickTab('me')">
          <span class="m-nav-ico">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
              <circle cx="12" cy="8" r="4" /><path d="M4 21c0-4 3.6-6.5 8-6.5s8 2.5 8 6.5" />
            </svg>
          </span>
          <span class="m-nav-label">我的</span>
        </button>
        <div v-if="isTv" class="m-nav-tips" aria-hidden="true">
          <span><b>OK</b> 确认</span>
          <span><b>返回</b> 返回</span>
        </div>
      </nav>

      <CatalogDetailModal @toast="onDetailToast" />
      <UpdateReadyModal />
      <Transition name="pf-toast">
        <div v-if="detailToast" class="toast" role="status">{{ detailToast }}</div>
      </Transition>
    </div>
  </AConfigProvider>
</template>
