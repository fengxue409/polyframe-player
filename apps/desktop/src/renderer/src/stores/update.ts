/**
 * 缓存 Tauri 更新服务通过 `pf-update-state` 推送的状态，供侧栏与设置页共用。
 */
import { defineStore } from 'pinia'
import type { ChannelProbe, ReleaseInfo, UpdateConfig, UpdateState } from '../types'

const EMPTY: UpdateState = {
  phase: 'idle',
  form: 'dev',
  currentVersion: __APP_VERSION__,
  config: {
    enabled: true,
    autoDownload: true,
    intervalHours: 6,
    repo: '',
    extraChannels: [],
    disabledChannels: [],
    lastGoodChannel: ''
  },
  latest: null,
  history: [],
  progress: null,
  pkg: null,
  backupAvailable: false,
  replaceOnExit: false,
  channel: '',
  error: '',
  needPermission: false
}

let initialized = false

/** 出厂更新源（与主进程 update.rs 的 REPO 一致）：更新源可改，项目主页跟着走 */
const DEFAULT_REPO = 'fengxue409/polyframe-player'

export function formatVersion(tag?: string): string {
  const version = tag?.trim().replace(/^v+/i, '')
  return version ? `v${version}` : '—'
}

/** 升级包已下载并校验完成（桌面端等待重启 / 安卓端等待安装） */
function isReadyState(st: UpdateState): boolean {
  return st.phase === 'restart-required' || (st.phase === 'downloaded' && !!st.pkg)
}

export const useUpdateStore = defineStore('update', {
  state: () => ({
    st: { ...EMPTY } as UpdateState,
    /** 通道探测结果（手动触发） */
    probes: [] as ChannelProbe[],
    probing: false,
    historyLoading: false,
    /** 本次会话已点「稍后」的就绪版本，避免重复弹窗打扰 */
    promptDismissedTag: '',
    /** 本次会话已点「稍后」的待下载版本（自动下载关闭时） */
    availableDismissedTag: ''
  }),
  getters: {
    /** 新版本已就绪时的提醒弹窗数据（含本次更新内容），null 表示不弹 */
    readyPrompt: (s): ReleaseInfo | null => {
      const st = s.st
      if (!isReadyState(st)) return null
      const tag = st.pkg?.tag || st.latest?.tag || ''
      if (!tag || s.promptDismissedTag === tag) return null
      if (st.latest && st.latest.tag === tag) return st.latest
      const known = st.history.find((r) => r.tag === tag)
      if (known) return known
      return { tag, name: tag, notes: '', publishedAt: '', url: '' }
    },
    /** 发现新版本但未开启自动下载时的提醒弹窗数据 */
    availablePrompt: (s): ReleaseInfo | null => {
      const st = s.st
      if (st.phase !== 'available' || st.config.autoDownload || !st.latest) return null
      if (s.availableDismissedTag === st.latest.tag) return null
      return st.latest
    },
    restartHint: (s): string => {
      const tag = s.st.pkg?.tag
      const version = tag ? formatVersion(tag) : '所选版本'
      return `${version} 已下载，点击重启生效。`
    },
    downloading: (s) => s.st.phase === 'downloading',
    /** 下载进度 0-1（total 未知时返回 -1） */
    pct: (s): number => {
      const p = s.st.progress
      if (!p || !p.total) return -1
      return Math.min(1, p.received / p.total)
    },
    formLabel: (s): string =>
      s.st.form === 'portable' ? '便携版' : s.st.form === 'installer' ? '安装版' : '开发模式',
    /** 项目主页：优先用更新源仓库（支持 fork），无效/为空时回退出厂仓库 */
    projectUrl: (s): string => {
      const repo = (s.st.config.repo || '').trim()
      const ok = /^[\w.-]+\/[\w.-]+$/.test(repo) && repo !== ''
      return `https://github.com/${ok ? repo : DEFAULT_REPO}`
    }
  },
  actions: {
    /** 在 SideNav/SettingsView 挂载时调用一次：拉快照 + 订阅推送 */
    init(): void {
      const api = window.polyframe
      if (initialized || !api) return
      initialized = true
      let pushed = false
      api.onUpdateState?.((st) => {
        pushed = true
        this.st = st
      })
      void api.updateState?.().then((st) => {
        if (st && !pushed) this.st = st
      }).catch(() => {})
    },
    async check(): Promise<void> {
      const st = await window.polyframe?.updateCheck?.()
      if (st) this.st = st
    },
    async download(): Promise<void> {
      try {
        const st = await window.polyframe?.updateDownload?.()
        if (st) this.st = st
      } catch (error) {
        this.st = { ...this.st, phase: 'error', error: String(error) }
      }
    },
    async pause(): Promise<void> {
      try {
        const st = await window.polyframe?.updatePause?.()
        if (st) this.st = st
      } catch (error) {
        this.st = { ...this.st, phase: 'error', error: String(error) }
      }
    },
    async install(): Promise<void> {
      this.dismissReadyPrompt()
      try {
        const st = await window.polyframe?.updateInstall?.()
        if (st) this.st = st
      } catch (error) {
        this.st = { ...this.st, phase: 'error', error: String(error) }
      }
    },
    /** 安卓：跳转系统权限页开启「安装未知应用」/应用存储权限 */
    async openPermission(): Promise<void> {
      try {
        const st = await window.polyframe?.updateOpenPermission?.()
        if (st) this.st = st
      } catch (error) {
        this.st = { ...this.st, phase: 'error', error: String(error), needPermission: true }
      }
    },
    /** 关闭本次版本的就绪提醒（「稍后」/ 遮罩 / Esc） */
    dismissReadyPrompt(): void {
      const tag = this.st.pkg?.tag || this.st.latest?.tag || ''
      if (tag) this.promptDismissedTag = tag
    },
    /** 关闭本次版本的待下载提醒（自动下载关闭时） */
    dismissAvailablePrompt(): void {
      const tag = this.st.latest?.tag || ''
      if (tag) this.availableDismissedTag = tag
    },
    async setConfig(patch: Partial<UpdateConfig>): Promise<void> {
      const st = await window.polyframe?.updateSetConfig?.(patch)
      if (st) this.st = st
    },
    async loadHistory(): Promise<void> {
      this.historyLoading = true
      try {
        const list = await window.polyframe?.updateHistory?.()
        if (list) this.st.history = list
      } finally {
        this.historyLoading = false
      }
    },
    async installVersion(tag: string): Promise<void> {
      try {
        const st = await window.polyframe?.updateInstallVersion?.(tag)
        if (st) this.st = st
      } catch (error) {
        this.st = { ...this.st, phase: 'error', error: String(error) }
      }
    },
    async testChannels(): Promise<void> {
      this.probing = true
      try {
        this.probes = (await window.polyframe?.updateTestChannels?.()) ?? []
      } finally {
        this.probing = false
      }
    },
    async restoreBackup(): Promise<void> {
      const st = await window.polyframe?.updateRestoreBackup?.()
      if (st) this.st = st
    },
    openDir(): void {
      void window.polyframe?.updateOpenDir?.()
    },
    /** 一键前往项目主页：桌面端走系统浏览器，浏览器预览模式退化成新标签页 */
    openProject(): void {
      const url = this.projectUrl
      const api = window.polyframe
      if (api?.openUrl) void api.openUrl(url).catch(() => {})
      else window.open(url, '_blank', 'noopener')
    },
    latestHistory(): ReleaseInfo[] {
      return this.st.history
    }
  }
})
