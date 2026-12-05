<script setup lang="ts">
import { computed } from 'vue'
import { Button as AButton, Progress as AProgress } from '@arco-design/web-vue'
import { IconCheckCircle, IconRefresh, IconDownload } from '@arco-design/web-vue/es/icon'
import { usePlayerStore } from '../stores/player'
import { formatVersion, useUpdateStore } from '../stores/update'

const player = usePlayerStore()
const update = useUpdateStore()
const version = computed(() => formatVersion(update.st.currentVersion))
const ready = computed(() => ['downloaded', 'restart-required'].includes(update.st.phase) ||
  (update.st.phase === 'error' && !!update.st.pkg))
const applying = computed(() => update.st.phase === 'applying')
const percent = computed(() => Math.round(update.pct * 100))
const downloadText = computed(() => percent.value < 0 ? '正在下载更新' : `正在下载更新 ${percent.value}%`)
const installText = computed(() => update.st.error || `${formatVersion(update.st.pkg?.tag)} 已就绪，点击重启生效`)
</script>

<template>
  <footer class="update-footer">
    <div class="version-row">
      <div class="version" :title="`PolyFrame Player ${version}`">
        <span class="online" :class="{ connected: player.online }" role="img" :aria-label="player.statusText" :title="player.statusText"></span>
        <span class="version-text">{{ version }}</span>
      </div>
      <div v-if="update.downloading" class="update-line" :title="downloadText">
        <AProgress v-if="update.pct >= 0" type="line" size="small" :percent="update.pct" :stroke-width="4" :show-text="false" color="var(--accent)" aria-label="更新下载进度" />
        <span v-else class="unknown-progress" role="progressbar" aria-label="正在下载更新"></span>
        <span v-if="update.pct >= 0" class="wide-label percentage" aria-hidden="true">{{ percent }}%</span>
      </div>
    </div>
    <AButton v-if="ready || applying" class="update-action restart" size="small" :loading="applying" :disabled="applying" :title="installText" :aria-label="installText" @click="update.install()">
      <IconRefresh v-if="!applying" class="compact-label" />
      <IconCheckCircle v-if="!applying" class="wide-label" />
      <span class="wide-label">{{ applying ? '正在重启' : '点击重启生效' }}</span>
      <span v-if="!applying" class="compact-label">重启</span>
    </AButton>
    <AButton v-else-if="update.st.phase === 'available'" class="update-action" size="small" :title="`${formatVersion(update.st.latest?.tag)} 可用`" aria-label="查看可用更新" @click="player.go('settings')">
      <IconDownload />
      <span class="wide-label">有可用更新</span>
    </AButton>
    <span class="visually-hidden" role="status">{{ ready ? installText : applying ? '正在重启' : '' }}</span>
  </footer>
</template>

<style scoped>
.update-footer { min-width: 0; padding: 10px 9px 3px; }
.version-row { display: flex; align-items: center; gap: 8px; }
.version { display: flex; align-items: center; gap: 8px; min-width: 0; color: var(--text-dim); font-size: 11px; font-variant-numeric: tabular-nums; }
.version-text { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.online { flex: none; width: 6px; height: 6px; border-radius: 50%; background: var(--text-faint); }
.online.connected { background: var(--ok); box-shadow: 0 0 0 3px var(--ok-bg); }
.update-line { display: flex; flex: 1 0 20px; align-items: center; gap: 6px; min-width: 0; color: var(--text-dim); font-size: 11px; font-variant-numeric: tabular-nums; }
.update-line :deep(.arco-progress) { flex: 1; min-width: 0; }
.percentage { flex: none; }
.unknown-progress { flex: 1; position: relative; height: 4px; overflow: hidden; border-radius: 4px; background: var(--line-2); }
.unknown-progress::after { position: absolute; inset: 0 auto 0 0; width: 50%; border-radius: inherit; background: var(--accent); content: ''; animation: update-progress 1.25s ease-in-out infinite alternate; }
@keyframes update-progress { to { transform: translateX(100%); } }
@media (prefers-reduced-motion: reduce) { .unknown-progress::after { animation: none; } }
.update-action.arco-btn {
  width: 100%;
  height: 30px;
  min-height: 30px;
  justify-content: flex-start;
  margin-top: 7px;
  padding-inline: 8px;
  border: 1px solid var(--line-2);
  border-radius: 8px;
  color: var(--text-dim);
  background: var(--panel-3);
  font-size: 11px;
}
.update-action.restart { border-color: var(--accent-line); color: var(--accent-ink); background: var(--accent-soft); }
.update-action:hover { color: var(--text); background: var(--btn-hover); }
.compact-label { display: none; }
.visually-hidden { position: absolute; width: 1px; height: 1px; clip-path: inset(50%); overflow: hidden; white-space: nowrap; }
@media (max-width: 1000px) {
  .update-footer { padding-inline: 0; }
  .version-row, .update-action.arco-btn { justify-content: center; }
  .version-row { gap: 4px; }
  .version { gap: 4px; font-size: 10px; }
  .update-line { flex: 0 0 16px; }
  .wide-label { display: none; }
  .compact-label { display: inline; }
  .update-action.arco-btn { padding-inline: 2px; }
}
</style>
