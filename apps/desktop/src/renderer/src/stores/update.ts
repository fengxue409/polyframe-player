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
  error: ''
}

let initialized = false

/** 出厂更新源（与主进程 update.rs 的 REPO 一致）：更新源可改，项目主页跟着走 */
const DEFAULT_REPO = 'fengxue409/polyframe-player'

export function formatVersion(tag?: string): string {
  const version = tag?.trim().replace(/^v+/i, '')
  return version ? `v${version}` : '—'
}

export const useUpdateStore = defineStore('update', {
  state: () => ({
    st: { ...EMPTY } as UpdateState,
    /** 通道探测结果（手动触发） */
    probes: [] as ChannelProbe[],
    probing: false,
    historyLoading: false
  }),
  getters: {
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
      const st = await window.polyframe?.updateDownload?.()
      if (st) this.st = st
    },
    async install(): Promise<void> {
      try {
        const st = await window.polyframe?.updateInstall?.()
        if (st) this.st = st
      } catch (error) {
        this.st = { ...this.st, phase: 'error', error: String(error) }
      }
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
      const st = await window.polyframe?.updateInstallVersion?.(tag)
      if (st) this.st = st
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
