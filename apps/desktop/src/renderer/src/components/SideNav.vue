<script setup lang="ts">
import { Button as AButton } from '@arco-design/web-vue'
import {
  IconApps, IconDashboard, IconDesktop, IconFileVideo, IconFolder,
  IconHistory, IconLink, IconList, IconMoon, IconSettings, IconSun
} from '@arco-design/web-vue/es/icon'
import { usePlayerStore, type AppRoute } from '../stores/player'
import { useThemeStore } from '../stores/theme'
import { useUpdateStore } from '../stores/update'
import WindowControls from './WindowControls.vue'
import UpdateFooter from './UpdateFooter.vue'
import brandMark from '../assets/icon.png'

const player = usePlayerStore()
const theme = useThemeStore()
const update = useUpdateStore()
update.init()

const groups = [
  {
    title: '媒体',
    items: [
      { route: 'home', label: '首页', icon: IconApps },
      { route: 'player', label: '播放', icon: IconFileVideo },
      { route: 'history', label: '历史', icon: IconHistory },
      { route: 'library', label: '媒体库', icon: IconFolder }
    ]
  },
  {
    title: '工具',
    items: [
      { route: 'tasks', label: '任务', icon: IconList },
      { route: 'parse', label: '解析', icon: IconLink },
      { route: 'netdisk', label: '网盘', icon: IconDesktop },
      { route: 'magnet', label: '磁力', icon: IconDashboard }
    ]
  }
] satisfies { title: string; items: { route: AppRoute; label: string; icon: typeof IconApps }[] }[]
</script>

<template>
  <aside class="sidebar">
    <header class="sidebar-head" data-tauri-drag-region="deep">
      <WindowControls />
      <div class="brand">
        <img class="brand-mark" :src="brandMark" alt="" draggable="false" />
        <strong class="brand-text">PolyFrame <span>Player</span></strong>
      </div>
    </header>

    <nav class="nav-scroll" aria-label="主导航">
      <div v-for="group in groups" :key="group.title" class="nav-group">
        <p class="group-label">{{ group.title }}</p>
        <AButton
          v-for="item in group.items"
          :key="item.route"
          class="nav-item"
          :class="{ active: player.route === item.route }"
          :aria-label="item.label"
          :aria-current="player.route === item.route ? 'page' : undefined"
          @click="player.go(item.route)"
        >
          <component :is="item.icon" aria-hidden="true" />
          <span class="nav-label">{{ item.label }}</span>
        </AButton>
      </div>
    </nav>

    <div class="nav-foot">
      <AButton class="nav-item" :aria-label="theme.isDark ? '切换到亮色' : '切换到暗色'" @click="theme.toggle()">
        <IconSun v-if="theme.isDark" aria-hidden="true" />
        <IconMoon v-else aria-hidden="true" />
        <span class="nav-label">{{ theme.isDark ? '亮色模式' : '暗色模式' }}</span>
      </AButton>
      <AButton
        class="nav-item"
        :class="{ active: player.route === 'settings' }"
        aria-label="设置"
        :aria-current="player.route === 'settings' ? 'page' : undefined"
        @click="player.go('settings')"
      >
        <IconSettings aria-hidden="true" />
        <span class="nav-label">设置</span>
      </AButton>
      <UpdateFooter />
    </div>
  </aside>
</template>

<style scoped>
.sidebar {
  --sidebar-padding-inline: 12px;
  width: 192px;
  height: 100%;
  flex: none;
  display: flex;
  flex-direction: column;
  padding: 0 var(--sidebar-padding-inline) 12px;
  border-right: 1px solid var(--line);
  background: var(--bg-nav);
}
.sidebar-head {
  flex: none;
  margin-inline: calc(-1 * var(--sidebar-padding-inline));
  padding-inline: var(--sidebar-padding-inline);
  user-select: none;
}
.brand {
  display: flex;
  align-items: center;
  gap: 9px;
  min-height: 56px;
  padding: 3px 8px 12px;
  flex: none;
}
.brand-mark { width: 30px; height: 30px; flex: none; border-radius: 8px; }
.brand-text { color: var(--text); font-size: 13px; font-weight: 650; white-space: nowrap; }
.brand-text span { display: block; margin-top: 1px; color: var(--text-dim); font-size: 10px; font-weight: 500; }
.nav-scroll { flex: 1; min-height: 0; overflow: auto; scrollbar-width: thin; }
.nav-group + .nav-group { margin-top: 17px; }
.group-label { margin: 0 0 5px; padding-inline: 10px; color: var(--text-faint); font-size: 11px; letter-spacing: 0.05em; }
.nav-item.arco-btn {
  position: relative;
  display: flex;
  justify-content: flex-start;
  gap: 10px;
  width: 100%;
  height: 35px;
  min-height: 35px;
  margin-bottom: 2px;
  padding: 0 10px;
  border: 1px solid transparent;
  border-radius: 8px;
  background: transparent;
  box-shadow: none;
  color: var(--text-dim);
  font-size: 13px;
  font-weight: 500;
}
.nav-item.arco-btn:hover { background: var(--panel-3); color: var(--text); }
.nav-item.arco-btn.active { border-color: var(--accent-line); background: var(--accent-soft); color: var(--accent-ink); }
.nav-item .arco-icon { width: 16px; height: 16px; flex: none; }
.nav-foot { flex: none; margin-top: 7px; padding-top: 7px; border-top: 1px solid var(--line); }
@media (max-width: 1000px) {
  .sidebar { width: 72px; --sidebar-padding-inline: 4px; }
  .brand { justify-content: center; }
  .brand-text, .nav-label { display: none; }
  .nav-group + .nav-group { margin-top: 11px; }
  .group-label { margin: 5px 10px 7px; padding: 0; height: 1px; overflow: hidden; background: var(--line); }
  .nav-item.arco-btn { width: 44px; margin-inline: auto; justify-content: center; padding: 0; }
}
</style>
