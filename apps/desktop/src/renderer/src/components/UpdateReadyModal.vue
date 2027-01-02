<script setup lang="ts">
/**
 * 更新提醒弹窗（桌面端与安卓端共用，挂在 App.vue / MobileApp.vue 壳层）：
 * - available：发现新版本（自动下载关闭时），展示更新内容，可立即下载或稍后
 * - downloading / paused / error：弹窗内发起下载后展示进度，可暂停 / 继续 / 重试 / 后台下载
 * - ready：升级包下载并校验完成，展示本次更新内容，可一键重启（安卓为调起安装）或稍后
 * 各状态均可就地查看近 5 期版本与更新内容。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { Button as AButton } from '@arco-design/web-vue'
import { useUpdateStore, formatVersion } from '../stores/update'
import ReleaseNotes from './ReleaseNotes.vue'
import VersionHistory from './VersionHistory.vue'

type ModalMode = 'hidden' | 'available' | 'downloading' | 'paused' | 'error' | 'ready'

const upd = useUpdateStore()
const isAndroid = __PLATFORM__ === 'android'
const showHistory = ref(false)
/** 用户在弹窗内点击「立即下载」后跟踪该版本，用于展示下载进度 / 暂停 / 失败 */
const trackingTag = ref('')
/** 安卓权限提示被用户关闭的版本 tag（避免同一版本反复弹窗） */
const permissionDismissedTag = ref('')

const ready = computed(() => upd.readyPrompt)
const available = computed(() => upd.availablePrompt)
const needPermission = computed(
  () => isAndroid && upd.st.phase === 'error' && !!upd.st.needPermission
)
const permissionTag = computed(() => upd.st.pkg?.tag || upd.st.latest?.tag || '')
const showPermissionPrompt = computed(
  () => needPermission.value && permissionDismissedTag.value !== permissionTag.value
)
const tracking = computed(() => {
  if (!trackingTag.value) return false
  const tag = upd.st.latest?.tag || upd.st.pkg?.tag || ''
  return tag === trackingTag.value
})
const mode = computed<ModalMode>(() => {
  if (ready.value) return 'ready'
  if (showPermissionPrompt.value) return 'error'
  if (tracking.value) {
    if (upd.st.phase === 'downloading') return 'downloading'
    if (upd.st.phase === 'paused') return 'paused'
    if (upd.st.phase === 'error') return 'error'
  }
  if (available.value) return 'available'
  return 'hidden'
})
const visible = computed(() => mode.value !== 'hidden')
const release = computed(() => {
  if (ready.value || available.value) return ready.value || available.value
  if (tracking.value || showPermissionPrompt.value) {
    if (upd.st.latest) return upd.st.latest
    const tag = upd.st.pkg?.tag || ''
    if (tag) return { tag, name: tag, notes: '', publishedAt: '', url: '' }
  }
  return null
})
const versionText = computed(() => formatVersion(release.value?.tag || trackingTag.value))
const published = computed(() => {
  const iso = release.value?.publishedAt ?? ''
  return iso ? iso.slice(0, 10) : ''
})
const applying = computed(() => upd.st.phase === 'applying')
const percent = computed(() => (upd.pct >= 0 ? Math.round(upd.pct * 100) : 0))
const progress = computed(() => upd.st.progress)
const speedText = computed(() => `${formatBytes(progress.value?.speed ?? 0)}/s`)
const sizeText = computed(
  () => `${formatBytes(progress.value?.received ?? 0)} / ${formatBytes(progress.value?.total ?? 0)}`
)

const title = computed(() => {
  switch (mode.value) {
    case 'ready':
      return `新版本 ${versionText.value} 已准备好`
    case 'available':
      return `发现新版本 ${versionText.value}`
    case 'downloading':
      return `正在下载 ${versionText.value}`
    case 'paused':
      return `已暂停下载 ${versionText.value}`
    case 'error':
      return needPermission.value ? '需要开启权限' : `下载 ${versionText.value} 失败`
    default:
      return ''
  }
})

const subtitle = computed(() => {
  const pub = published.value ? ` · 发布于 ${published.value}` : ''
  switch (mode.value) {
    case 'ready':
      return (
        (isAndroid
          ? '安装包已下载并通过校验，安装后按系统提示完成更新；暂不安装，下次打开将自动调起安装。'
          : '升级包已下载并通过校验，重启即可完成更新；暂不重启，下次打开将自动生效。') + pub
      )
    case 'available':
      return `新版本升级包尚未下载，可立即下载并更新。${pub}`
    case 'downloading':
      return isAndroid
        ? '下载完成后将自动校验，随后可调起安装。'
        : '下载完成后将自动校验，随后可重启更新。'
    case 'paused':
      return '已下载的部分会保留，可随时继续。'
    case 'error':
      return needPermission.value
        ? '安装升级包需要系统授权，请开启权限后重试。'
        : upd.st.error || '下载过程中出现异常，请重试。'
    default:
      return ''
  }
})

function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB']
  let value = n
  let i = 0
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024
    i++
  }
  return `${value >= 100 || i === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[i]}`
}

watch(visible, (value) => {
  if (!value) {
    trackingTag.value = ''
    showHistory.value = false
  }
})
// 重新发起安装时清除上次的权限提示关闭记录，失败后再次提示
watch(
  () => upd.st.phase,
  (phase) => {
    if (phase === 'applying') permissionDismissedTag.value = ''
  }
)

function closeOrLater(): void {
  if (showPermissionPrompt.value) {
    permissionDismissedTag.value = permissionTag.value
    trackingTag.value = ''
    return
  }
  if (mode.value === 'ready') upd.dismissReadyPrompt()
  else if (mode.value === 'available') upd.dismissAvailablePrompt()
  else {
    // 下载中 / 已暂停 / 失败：仅收起弹窗，下载任务与状态保留
    trackingTag.value = ''
    if (upd.st.phase === 'available') upd.dismissAvailablePrompt()
  }
}

async function startDownload(): Promise<void> {
  const tag = available.value?.tag || ready.value?.tag || ''
  if (!tag) return
  trackingTag.value = tag
  showHistory.value = false
  await upd.download()
}

async function resumeDownload(): Promise<void> {
  await upd.download()
}

async function pauseDownload(): Promise<void> {
  await upd.pause()
}

function onKeydown(ev: KeyboardEvent): void {
  if (ev.key === 'Escape' && visible.value) {
    ev.preventDefault()
    closeOrLater()
  }
}

function onBackRequest(ev: Event): void {
  if (!visible.value) return
  ev.preventDefault()
  closeOrLater()
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown)
  window.addEventListener('pf-back-request', onBackRequest)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown)
  window.removeEventListener('pf-back-request', onBackRequest)
})
</script>

<template>
  <div
    v-if="visible"
    class="modal-mask update-ready-mask"
    @click.self="closeOrLater()"
  >
    <div
      class="modal update-ready"
      role="dialog"
      aria-modal="true"
      aria-labelledby="update-ready-title"
    >
      <header class="ur-head">
        <span class="ur-icon" aria-hidden="true">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
            <path d="M12 3v11" />
            <path d="m7.5 10 4.5 4.5L16.5 10" />
            <path d="M4 17.5V20h16v-2.5" />
          </svg>
        </span>
        <div class="ur-title">
          <h3 id="update-ready-title">{{ title }}</h3>
          <p class="dim small">{{ subtitle }}</p>
        </div>
      </header>

      <div class="ur-body">
        <template v-if="mode === 'downloading' || mode === 'paused'">
          <div class="ur-progress">
            <div class="ur-progress-head">
              <span class="ur-label">{{ mode === 'paused' ? '已暂停' : '正在下载' }}</span>
              <span class="ur-percent mono">{{ percent }}%</span>
            </div>
            <div
              class="ur-bar"
              :class="{ paused: mode === 'paused' }"
              role="progressbar"
              aria-valuemin="0"
              aria-valuemax="100"
              :aria-valuenow="percent"
            >
              <span class="ur-bar-fill" :style="{ width: `${percent}%` }"></span>
            </div>
            <div class="ur-stats dim small mono">
              <span>{{ sizeText }}</span>
              <span v-if="mode === 'downloading'">{{ speedText }}</span>
            </div>
          </div>
        </template>
        <template v-else-if="mode === 'error'">
          <div class="ur-error" role="alert">{{ upd.st.error || '下载过程中出现异常，请重试。' }}</div>
          <p v-if="needPermission" class="dim small ur-perm-hint">
            开启「安装未知应用」或存储权限后返回本应用，点击「重新安装」即可完成更新；若已开启仍失败，请同时检查设备剩余存储空间。
          </p>
        </template>
        <template v-else>
          <p class="ur-label">{{ showHistory ? '近 5 期版本与更新内容' : '本次更新内容' }}</p>
          <ReleaseNotes v-if="!showHistory" :notes="release?.notes || ''" />
          <VersionHistory v-else />
        </template>
      </div>

      <footer class="ur-foot">
        <template v-if="mode === 'ready' || mode === 'available'">
          <button class="ur-link" type="button" @click="showHistory = !showHistory">
            {{ showHistory ? '返回本次更新内容' : '查看近 5 期版本' }}
          </button>
          <div class="ur-actions">
            <AButton size="small" :disabled="applying" @click="closeOrLater()">稍后</AButton>
            <AButton v-if="mode === 'ready'" type="primary" size="small" :loading="applying" @click="upd.install()">
              {{
                applying
                  ? isAndroid ? '正在调起安装…' : '正在重启…'
                  : isAndroid ? '立即安装' : '立即重启更新'
              }}
            </AButton>
            <AButton v-else type="primary" size="small" @click="startDownload()">立即下载</AButton>
          </div>
        </template>
        <template v-else-if="mode === 'downloading'">
          <button class="ur-link" type="button" @click="closeOrLater()">后台下载</button>
          <div class="ur-actions">
            <AButton size="small" @click="pauseDownload()">暂停下载</AButton>
          </div>
        </template>
        <template v-else-if="mode === 'paused'">
          <button class="ur-link" type="button" @click="closeOrLater()">后台下载</button>
          <div class="ur-actions">
            <AButton type="primary" size="small" @click="resumeDownload()">继续下载</AButton>
          </div>
        </template>
        <template v-else>
          <button class="ur-link" type="button" @click="closeOrLater()">关闭</button>
          <div class="ur-actions">
            <template v-if="needPermission">
              <AButton size="small" @click="upd.openPermission()">去开启权限</AButton>
              <AButton v-if="upd.st.pkg" type="primary" size="small" @click="upd.install()">重新安装</AButton>
            </template>
            <template v-else>
              <AButton v-if="upd.st.pkg" type="primary" size="small" @click="upd.install()">重试安装</AButton>
              <AButton v-else type="primary" size="small" @click="startDownload()">重试下载</AButton>
            </template>
          </div>
        </template>
      </footer>
    </div>
  </div>
</template>

<style scoped>
.update-ready {
  width: min(560px, 100%);
  max-height: 84vh;
  display: flex;
  flex-direction: column;
  padding: var(--sp-5);
}
.ur-head {
  display: flex;
  align-items: flex-start;
  gap: var(--sp-3);
}
.ur-icon {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 36px;
  height: 36px;
  border-radius: 10px;
  background: var(--accent-soft);
  color: var(--accent);
}
.ur-icon svg {
  width: 20px;
  height: 20px;
}
.ur-title {
  min-width: 0;
}
.ur-title h3 {
  margin: 0 0 4px;
  font-size: var(--fs-md, 15px);
  font-weight: 600;
  color: var(--text);
}
.ur-title p {
  margin: 0;
  line-height: 1.5;
}
.ur-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  margin-top: var(--sp-4);
  padding: var(--sp-3);
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2);
  scrollbar-width: thin;
}
.ur-label {
  margin: 0 0 8px;
  font-size: var(--fs-2xs);
  font-weight: 600;
  letter-spacing: 0.04em;
  color: var(--text-faint);
}
.ur-progress {
  padding: 4px 2px;
}
.ur-progress-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--sp-2);
}
.ur-percent {
  font-size: 20px;
  font-weight: 600;
  color: var(--text);
}
.ur-bar {
  height: 8px;
  margin: 4px 0 10px;
  border-radius: var(--r-pill);
  background: var(--panel-3);
  overflow: hidden;
}
.ur-bar-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: var(--accent);
  transition: width 0.24s ease;
}
.ur-bar.paused .ur-bar-fill {
  background: var(--text-faint);
}
.ur-stats {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sp-3);
}
.ur-error {
  padding: var(--sp-3);
  border: 1px solid var(--danger-line, var(--line));
  border-radius: var(--r-md);
  background: var(--danger-bg, var(--panel-3));
  color: var(--danger, var(--text));
  font-size: var(--fs-xs);
  line-height: 1.6;
  overflow-wrap: anywhere;
}
.ur-perm-hint {
  margin: var(--sp-3) 0 0;
  line-height: 1.6;
}
.ur-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sp-3);
  margin-top: var(--sp-4);
}
.ur-link {
  padding: 4px 2px;
  border: 0;
  background: transparent;
  color: var(--accent-ink);
  font: inherit;
  font-size: var(--fs-xs);
  cursor: pointer;
}
.ur-link:hover {
  color: var(--accent);
  text-decoration: underline;
}
.ur-link:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
  border-radius: 4px;
}
.ur-actions {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
}
@media (max-width: 640px) {
  .update-ready {
    padding: var(--sp-4);
  }
  .ur-foot {
    flex-direction: column-reverse;
    align-items: stretch;
  }
  .ur-actions {
    justify-content: flex-end;
  }
  .ur-link {
    align-self: flex-start;
  }
}
</style>
