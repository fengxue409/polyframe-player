<script setup lang="ts">
import { computed } from 'vue'
import { Button as AButton, Progress as AProgress } from '@arco-design/web-vue'
import { IconGithub, IconRefresh } from '@arco-design/web-vue/es/icon'
import { usePlayerStore } from '../stores/player'
import { formatVersion, useUpdateStore } from '../stores/update'

const player = usePlayerStore()
const update = useUpdateStore()
const version = computed(() => formatVersion(update.st.currentVersion))
const checking = computed(() => update.st.phase === 'checking')
const applying = computed(() => update.st.phase === 'applying')
const ready = computed(() => ['downloaded', 'restart-required'].includes(update.st.phase) ||
  (update.st.phase === 'error' && !!update.st.pkg))
/** 有新版本（含下载中/已暂停/待重启）时，用环形进度替代检查按钮 */
const paused = computed(() => update.st.phase === 'paused')
const hasUpdate = computed(() => ready.value || applying.value || update.downloading || paused.value || update.st.phase === 'available')
const percent = computed(() => Math.round(update.pct * 100))
/** 待重启显示满环，其余跟随下载进度 */
const ringPercent = computed(() => (ready.value ? 1 : Math.max(0, update.pct)))
/** 总大小未知或正在重启时用旋转环占位 */
const indeterminate = computed(() => applying.value || (update.downloading && update.pct < 0))
const ringLabel = computed(() => {
  if (update.downloading) return update.pct >= 0 ? `${percent.value}%` : ''
  if (paused.value) return '继续'
  if (applying.value) return '重启中'
  if (ready.value) return '重启'
  return '可更新'
})
const ringTitle = computed(() => {
  if (update.downloading) return update.pct >= 0 ? `正在下载更新 ${percent.value}%` : '正在下载更新'
  if (paused.value) return `下载已暂停${update.pct >= 0 ? `（${percent.value}%）` : ''}，点击继续下载`
  if (applying.value) return '正在重启并安装更新'
  if (ready.value) return update.st.error || `${formatVersion(update.st.pkg?.tag)} 已就绪，点击重启生效`
  return `${formatVersion(update.st.latest?.tag)} 可用，点击下载`
})
const checkTitle = computed(() => {
  if (checking.value) return '正在检查更新'
  if (update.st.phase === 'uptodate') return `已是最新版本 ${version.value}`
  if (update.st.phase === 'error') return `${update.st.error || '检查更新失败'}，点击重试`
  return '检查更新'
})
const liveText = computed(() => {
  if (checking.value) return '正在检查更新'
  if (hasUpdate.value) return ringTitle.value
  if (update.st.phase === 'uptodate') return '已是最新版本'
  if (update.st.phase === 'error') return `检查更新失败：${update.st.error}`
  return ''
})

function onRingClick(): void {
  if (update.downloading || applying.value) return
  if (ready.value) {
    void update.install()
    return
  }
  if (paused.value || update.st.phase === 'available') void update.download()
}
</script>

<template>
  <footer class="update-footer">
    <div class="version-row">
      <div class="version" :title="`聚影播放器 ${version}`">
        <span class="online" :class="{ connected: player.online }" role="img" :aria-label="player.statusText" :title="player.statusText"></span>
        <span class="version-text">{{ version }}</span>
      </div>
      <AButton
        class="check-btn proj-btn"
        size="mini"
        :title="`前往项目：${update.projectUrl}`"
        aria-label="前往项目"
        @click="update.openProject()"
      >
        <IconGithub aria-hidden="true" />
      </AButton>
      <button v-if="hasUpdate" class="update-ring" type="button" :title="ringTitle" :aria-label="ringTitle" @click="onRingClick">
        <AProgress
          v-if="!indeterminate"
          type="circle"
          :width="20"
          :stroke-width="3"
          :percent="ringPercent"
          :show-text="false"
          color="var(--accent)"
          track-color="var(--line-2)"
          aria-hidden="true"
        />
        <span v-else class="ring-spinner" aria-hidden="true"></span>
        <span v-if="ringLabel" class="ring-label wide-label">{{ ringLabel }}</span>
      </button>
      <AButton
        v-else
        class="check-btn"
        size="mini"
        :loading="checking"
        :title="checkTitle"
        :aria-label="checkTitle"
        @click="update.check()"
      >
        <IconRefresh v-if="!checking" aria-hidden="true" />
      </AButton>
    </div>
    <span class="visually-hidden" role="status">{{ liveText }}</span>
  </footer>
</template>

<style scoped>
.update-footer { min-width: 0; padding: 10px 9px 3px; }
.version-row { display: flex; align-items: center; gap: 8px; }
.version { display: flex; align-items: center; gap: 8px; min-width: 0; color: var(--text-dim); font-size: 11px; font-variant-numeric: tabular-nums; }
.version-text { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.online { flex: none; width: 6px; height: 6px; border-radius: 50%; background: var(--text-faint); }
.online.connected { background: var(--ok); box-shadow: 0 0 0 3px var(--ok-bg); }
.check-btn.arco-btn {
  flex: none;
  width: 24px;
  height: 24px;
  min-height: 24px;
  padding: 0;
  justify-content: center;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--text-dim);
}
/* 版本行右侧图标组：项目主页图标把整组推到最右，检查更新紧随其后 */
.proj-btn.arco-btn { margin-left: auto; }
.check-btn.arco-btn:hover { border-color: var(--line-2); background: var(--panel-3); color: var(--text); }
.check-btn.arco-btn :deep(.arco-icon) { font-size: 12px; }
.update-ring {
  display: flex;
  flex: none;
  align-items: center;
  gap: 5px;
  padding: 2px 4px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--text-dim);
  font: inherit;
  font-size: 10.5px;
  font-variant-numeric: tabular-nums;
  cursor: pointer;
}
.update-ring:hover { background: var(--panel-3); color: var(--text); }
.update-ring:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
.ring-label { max-width: 52px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.ring-spinner {
  flex: none;
  width: 18px;
  height: 18px;
  border: 2px solid var(--line-2);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: ring-spin 0.9s linear infinite;
}
@keyframes ring-spin { to { transform: rotate(1turn); } }
@media (prefers-reduced-motion: reduce) { .ring-spinner { animation-duration: 2.4s; } }
.visually-hidden { position: absolute; width: 1px; height: 1px; clip-path: inset(50%); overflow: hidden; white-space: nowrap; }
@media (max-width: 1000px) {
  .update-footer { padding-inline: 0; }
  .version-row { flex-direction: column; justify-content: center; align-items: center; gap: 6px; }
  .version { gap: 4px; font-size: 10px; }
  .proj-btn.arco-btn, .check-btn.arco-btn, .update-ring { margin-left: 0; }
  .wide-label { display: none; }
}
</style>
