<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { ConfigProvider as AConfigProvider } from '@arco-design/web-vue'
import zhCN from '@arco-design/web-vue/es/locale/lang/zh-cn'
import { usePlayerStore } from './stores/player'
import { useDanmakuStore } from './stores/danmaku'
import SideNav from './components/SideNav.vue'
import PlayerView from './components/PlayerView.vue'
import ParseView from './components/ParseView.vue'
import NetdiskView from './components/NetdiskView.vue'
import MagnetView from './components/MagnetView.vue'
import HomeView from './components/HomeView.vue'
import CatalogDetailModal from './components/CatalogDetailModal.vue'
import TasksView from './components/TasksView.vue'
import HistoryView from './components/HistoryView.vue'
import SettingsView from './components/SettingsView.vue'
import TitleBar from './components/TitleBar.vue'
import UpdateReadyModal from './components/UpdateReadyModal.vue'

const store = usePlayerStore()
const dm = useDanmakuStore()

/** 播放页弹幕角标点击 → 跳到设置页弹幕区块（避免 DanmakuLayer 直接耦合路由） */
function onOpenDanmakuSettings(): void {
  store.go('settings')
}

onMounted(() => {
  void store.init()
  void dm.init()
  window.addEventListener('pf:open-danmaku-settings', onOpenDanmakuSettings)
})

onBeforeUnmount(() => {
  window.removeEventListener('pf:open-danmaku-settings', onOpenDanmakuSettings)
})

// 详情弹层（全局单例）的轻提示
const detailToast = ref('')
let detailToastTimer: ReturnType<typeof setTimeout> | null = null
function onDetailToast(msg: string) {
  detailToast.value = msg
  if (detailToastTimer) clearTimeout(detailToastTimer)
  detailToastTimer = setTimeout(() => (detailToast.value = ''), 2600)
}
</script>

<template>
  <AConfigProvider :locale="zhCN">
    <div class="app">
      <TitleBar />
      <div class="app-body">
        <SideNav />
        <div class="main">
          <main class="content">
            <!-- 首页已合并「发现」：在线搜索、分类浏览都在 HomeView 内，不再单独一页 -->
            <HomeView v-show="store.route === 'home'" />
            <!-- 播放页 v-show 保活：切页不打断播放 / video 元素常驻 -->
            <PlayerView v-show="store.route === 'player'" />
            <!-- 解析页 v-show 保活：保留内嵌播放页与解析结果（切走再回来不重载） -->
            <ParseView v-show="store.route === 'parse'" />
            <!-- 网盘页 v-show 保活：保留目录位置/分页游标与账号表单 -->
            <NetdiskView v-show="store.route === 'netdisk'" />
            <!-- 磁力页 v-show 保活：保留输入与轮询状态 -->
            <MagnetView v-show="store.route === 'magnet'" />
            <TasksView v-if="store.route === 'tasks'" />
            <!-- 历史页 v-if：每次进来都重查，避免看到上一轮的旧列表 -->
            <HistoryView v-if="store.route === 'history'" />
            <SettingsView v-if="store.route === 'settings'" />
          </main>
        </div>
      </div>

      <!-- 影视详情弹层（全局单例）：首页/发现页点卡片就地弹出，不切页面 -->
      <CatalogDetailModal @toast="onDetailToast" />
      <!-- 新版本就绪提醒（全局单例）：升级包下载完成后弹出，展示本次更新内容 -->
      <UpdateReadyModal />
      <Transition name="pf-toast">
        <div v-if="detailToast" class="toast" role="status">{{ detailToast }}</div>
      </Transition>
    </div>
  </AConfigProvider>
</template>

<style>
@import './styles/global.css';
</style>

<style scoped>
.app {
  height: 100vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: var(--bg);
}
/* 标题栏之下才是「侧栏 + 内容」的双栏，标题栏因此能横贯整窗 */
.app-body {
  flex: 1;
  min-height: 0;
  display: flex;
}
.main {
  --content-padding-inline: var(--sp-6);
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  background: radial-gradient(ellipse 75% 360px at 68% 0%, color-mix(in srgb, var(--accent) 5%, transparent), transparent);
}
/* 全应用唯一的纵向滚动容器：任何视图内部都不再各自开滚动条 */
.content {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  /* 有无滚动条时都不抖宽度（切页不再横向跳动） */
  scrollbar-gutter: stable;
  overscroll-behavior: contain;
  /* 顶部留白：标题栏紧贴着内容太挤，各页第一条工具条需要一段呼吸位 */
  padding: var(--sp-4) var(--content-padding-inline) var(--sp-6);
}

/* 窄屏 / 移动端：收紧留白，给按钮和内容更多横向空间 */
@media (max-width: 1000px) {
  .main {
    --content-padding-inline: var(--sp-3);
  }
  .content {
    padding-bottom: var(--sp-5);
  }
}
@media (max-width: 640px) {
  .main {
    --content-padding-inline: 10px;
  }
  .content {
    padding-bottom: var(--sp-6);
  }
}
</style>
