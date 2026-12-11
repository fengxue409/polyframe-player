<script setup lang="ts">
/**
 * Windows 风格标题栏：左侧图标 + 标题，右侧最小化 / 最大化（还原）/ 关闭。
 *
 * 视觉按 Windows 11 的 caption 规格来：32px 高、按钮 46×32 无圆角、图标 10px，
 * 关闭按钮 hover 用系统红 #c42b1c。窗口本身是无边框的（tauri.conf 里 decorations=false），
 * 拖动靠 `data-tauri-drag-region`：只挂在空白区和标题上，按钮不挂。
 */
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { isTauri } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import brandMark from '../assets/icon.png'

const desktop = isTauri() ? getCurrentWindow() : undefined
const maximized = ref(false)
let unlisten: (() => void) | undefined
let disposed = false

function report(error: unknown): void {
  window.polyframe?.diag?.('window', String(error))
}

async function refresh(): Promise<void> {
  if (desktop) maximized.value = await desktop.isMaximized()
}

onMounted(() => {
  if (!desktop) return
  void refresh().catch(report)
  void desktop
    .onResized(() => {
      void refresh().catch(report)
    })
    .then((cleanup) => {
      if (disposed) cleanup()
      else unlisten = cleanup
    })
    .catch(report)
})
onBeforeUnmount(() => {
  disposed = true
  unlisten?.()
})

function minimize(): void {
  void desktop?.minimize().catch(report)
}

function toggleMaximize(): void {
  void desktop?.toggleMaximize().then(refresh).catch(report)
}

function close(): void {
  void desktop?.close().catch(report)
}
</script>

<template>
  <header class="title-bar" data-tauri-drag-region @dblclick="toggleMaximize">
    <img class="tb-mark" :src="brandMark" alt="" draggable="false" data-tauri-drag-region />
    <span class="tb-title" data-tauri-drag-region>PolyFrame Player</span>
    <div v-if="desktop" class="tb-controls" @dblclick.stop>
      <button class="tb-btn" type="button" title="最小化" aria-label="最小化" @click="minimize">
        <span class="glyph glyph-min" aria-hidden="true"></span>
      </button>
      <button
        class="tb-btn"
        type="button"
        :title="maximized ? '向下还原' : '最大化'"
        :aria-label="maximized ? '向下还原窗口' : '最大化窗口'"
        @click="toggleMaximize"
      >
        <span class="glyph" :class="maximized ? 'glyph-restore' : 'glyph-max'" aria-hidden="true"></span>
      </button>
      <button class="tb-btn close" type="button" title="关闭" aria-label="关闭窗口" @click="close">
        <span class="glyph glyph-close" aria-hidden="true"></span>
      </button>
    </div>
  </header>
</template>

<style scoped>
.title-bar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  height: 32px;
  padding-left: 12px;
  background: var(--bg-nav);
  border-bottom: 1px solid var(--line);
  user-select: none;
}
.tb-mark {
  width: 16px;
  height: 16px;
  flex: none;
  border-radius: 3px;
}
.tb-title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
  color: var(--text-dim);
}
.tb-controls {
  display: flex;
  flex: none;
  align-self: stretch;
}
/* 系统规格：按钮贴在标题栏右缘，不留内边距、不带圆角，hover 只加一层白洗 */
.tb-btn {
  display: grid;
  place-items: center;
  width: 46px;
  height: 100%;
  min-height: 0;
  padding: 0;
  border: 0;
  border-radius: 0;
  background: transparent;
  color: var(--text-dim);
  cursor: default;
}
.tb-btn:hover {
  background: color-mix(in srgb, #fff 9%, transparent);
  color: var(--text);
}
.tb-btn:active {
  background: color-mix(in srgb, #fff 14%, transparent);
}
.tb-btn:focus-visible {
  outline: 1px solid var(--accent);
  outline-offset: -1px;
}
/* 关闭是唯一带色的：Win11 深色主题下 hover 是系统红底白图标 */
.tb-btn.close:hover {
  background: #c42b1c;
  color: #fff;
}
.tb-btn.close:active {
  background: #b0281a;
}

/* ---- 图标：按 Segoe Fluent 的 10px 轮廓手绘（不依赖图标字体） ---- */
.glyph {
  display: block;
  width: 10px;
  height: 10px;
}
.glyph-min {
  height: 1px;
  background: currentColor;
}
.glyph-max {
  border: 1px solid currentColor;
}
.glyph-restore {
  position: relative;
  border: 1px solid currentColor;
}
/* 还原：后面再压一层右上角的方框，只画上/右两条边 */
.glyph-restore::after {
  position: absolute;
  top: -3px;
  right: -3px;
  width: 7px;
  height: 7px;
  border-top: 1px solid currentColor;
  border-right: 1px solid currentColor;
  content: '';
}
.glyph-close {
  position: relative;
}
.glyph-close::before,
.glyph-close::after {
  position: absolute;
  top: 50%;
  left: 0;
  width: 100%;
  height: 1px;
  background: currentColor;
  content: '';
}
.glyph-close::before {
  transform: rotate(45deg);
}
.glyph-close::after {
  transform: rotate(-45deg);
}
</style>
