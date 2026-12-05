<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { isTauri } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { IconClose, IconMinus, IconExpand, IconShrink } from '@arco-design/web-vue/es/icon'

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
  void desktop.onResized(() => { void refresh().catch(report) }).then((cleanup) => {
    if (disposed) cleanup()
    else unlisten = cleanup
  }).catch(report)
})
onBeforeUnmount(() => { disposed = true; unlisten?.() })

function toggleMaximize(): void {
  void desktop?.toggleMaximize().then(refresh).catch(report)
}
</script>

<template>
  <div v-if="desktop" class="window-controls">
    <div class="traffic-lights" role="group" aria-label="窗口控件">
      <button class="traffic-light close" type="button" title="关闭" aria-label="关闭窗口" @click="desktop.close().catch(report)">
        <IconClose />
      </button>
      <button class="traffic-light minimize" type="button" title="最小化" aria-label="最小化窗口" @click="desktop.minimize().catch(report)">
        <IconMinus />
      </button>
      <button class="traffic-light maximize" type="button" :title="maximized ? '还原' : '最大化'" :aria-label="maximized ? '还原窗口' : '最大化窗口'" @click="toggleMaximize">
        <IconShrink v-if="maximized" />
        <IconExpand v-else />
      </button>
    </div>
  </div>
</template>

<style scoped>
.window-controls {
  display: flex;
  align-items: center;
  height: 40px;
  padding: 0 7px;
  flex: none;
  user-select: none;
}
.traffic-lights { display: flex; gap: 2px; }
.traffic-light {
  position: relative;
  display: grid;
  place-items: center;
  width: 20px;
  height: 24px;
  min-height: 0;
  padding: 0;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: rgb(0 0 0 / 0.70);
}
.traffic-light::before {
  position: absolute;
  width: 12px;
  height: 12px;
  border: 1px solid rgb(0 0 0 / 0.13);
  border-radius: 50%;
  background: var(--control-color);
  content: '';
}
.traffic-light.close { --control-color: #ff5f57; }
.traffic-light.minimize { --control-color: #febc2e; }
.traffic-light.maximize { --control-color: #28c840; }
.traffic-light:hover:not(:disabled), .traffic-light:active:not(:disabled) { background: transparent; transform: none; }
.traffic-light:active::before { filter: brightness(0.82); }
.traffic-light .arco-icon { position: relative; width: 8px; height: 8px; opacity: 0; stroke-width: 5; }
.traffic-lights:hover .arco-icon, .traffic-light:focus-visible .arco-icon { opacity: 1; }
@media (max-width: 1000px) { .window-controls { padding-inline: 0; justify-content: center; } }
</style>
