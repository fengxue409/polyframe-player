import { invoke, isTauri } from '@tauri-apps/api/core'
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow'
import type { CoreStatusPayload, UpdateState } from '../types'

let overlayQueue = Promise.resolve<unknown>(undefined)

const command = <T>(action: string, payload?: unknown): Promise<T> =>
  invoke<T>('desktop', { action, payload }).catch((error: unknown) => {
    throw error instanceof Error ? error : new Error(String(error))
  })

function send(action: string, payload: unknown): void {
  void command(action, payload).catch((error) => console.warn(`[${action}]`, error))
}

function subscribe<T>(event: string, callback: (value: T) => void, ready?: () => void): () => void {
  let disposed = false
  const listening = getCurrentWebviewWindow().listen<T>(event, ({ payload }) => {
    if (!disposed) callback(payload)
  })
  void listening.then((unlisten) => {
    if (disposed) unlisten()
    else ready?.()
  }).catch((error) => console.warn(`[${event}]`, error))
  return () => {
    if (disposed) return
    disposed = true
    void listening.then((unlisten) => unlisten()).catch(() => {})
  }
}

export function connectDesktop(): void {
  if (!isTauri()) return
  window.polyframe = {
    status: () => command('status'),
    rpc: (method, params) => command('rpc', { method, params }),
    nativeHwnd: () => command('native-hwnd'),
    preparePlaybackFullscreen: () => command('prepare-playback-fullscreen'),
    restoreAfterPlaybackFullscreen: () => command('restore-after-playback-fullscreen'),
    exportTask: (taskId) => command('export', { taskId }),
    sniffMedia: (url, timeoutMs) => command('sniff', { url, timeoutMs }),
    openParseWindow: (url) => command('parse-open', { url }),
    setAppearance: (theme) => send('appearance', { theme }),
    diag: (tag, msg) => send('diag', { tag, msg }),
    diagPath: () => command('diag-path'),
    openLog: () => command('open-log'),
    openUrl: (url) => command('open-url', { url }),
    onEvent: (callback) => subscribe('pf-event', callback),
    // ---- 独立小窗（播放页视频） ----
    openMini: () => command('mini-open'),
    closeMini: () => command('mini-close'),
    miniHwnd: () => command('mini-hwnd'),
    miniEmit: (payload) => send('mini-emit', payload),
    onMiniAction: (callback) => subscribe('pf-mini-action', callback),
    onMiniCloseRequested: (callback) => subscribe('pf-mini-close-requested', callback),
    onMiniClosed: (callback) => subscribe('pf-mini-closed', callback),
    onStatus: (callback) => subscribe('pf-status', callback, () => {
      void command<CoreStatusPayload>('status').then(callback).catch(() => {})
    }),
    overlayCmd: (payload) => {
      overlayQueue = overlayQueue.then(() => command('overlay', payload)).catch((error) => console.warn('[overlay]', error))
    },
    onOverlayApply: (callback) => subscribe('pf-overlay-apply', callback, () => send('overlay', { type: 'ready' })),
    onOverlayReady: (callback) => subscribe('pf-overlay-ready', callback),
    updateState: () => command('update-state'),
    updateCheck: () => command('update-check'),
    updateDownload: () => command('update-download'),
    updateInstall: () => command('update-install'),
    updateSetConfig: (patch) => command('update-config', patch),
    updateHistory: () => command('update-history'),
    updateInstallVersion: (tag) => command('update-version', { tag }),
    updateTestChannels: () => command('update-test'),
    updateRestoreBackup: () => command('update-restore'),
    updateOpenDir: () => command('update-dir'),
    onUpdateState: (callback) => subscribe('pf-update-state', callback, () => {
      void command<UpdateState>('update-state').then(callback).catch(() => {})
    })
  }
}
