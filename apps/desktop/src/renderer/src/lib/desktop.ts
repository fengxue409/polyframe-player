import { addPluginListener, invoke, isTauri, type PluginListener } from '@tauri-apps/api/core'
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow'
import type { RpcNotification } from '@polyframe/shared'
import type {
  AndroidRemoteAction,
  CoreStatusPayload,
  ExoLoadOptions,
  ExoRect,
  ExoState,
  ChannelProbe,
  ReleaseInfo,
  TvInfo,
  UpdateState
} from '../types'

let overlayQueue = Promise.resolve<unknown>(undefined)

const command = <T>(action: string, payload?: unknown): Promise<T> =>
  invoke<T>('desktop', { action, payload }).catch((error: unknown) => {
    throw error instanceof Error ? error : new Error(String(error))
  })

/** Android 原生扩展统一入口（Rust 插件 polyframe → Kotlin PolyframePlugin） */
const native = <T>(method: string, params?: unknown): Promise<T> =>
  invoke<T>('plugin:polyframe|pf_call', { method, params }).catch((error: unknown) => {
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

/** Kotlin 插件事件（Channel 由 Tauri 的 addPluginListener 托管） */
function subscribeNative<T>(event: string, callback: (value: T) => void): () => void {
  let disposed = false
  let listener: PluginListener | null = null
  void addPluginListener<T>('polyframe', event, (payload) => {
    if (!disposed) callback(payload)
  })
    .then((handle) => {
      if (disposed) void handle.unregister().catch(() => {})
      else listener = handle
    })
    .catch((error) => console.warn(`[native-event:${event}]`, error))
  return () => {
    if (disposed) return
    disposed = true
    if (listener) void listener.unregister().catch(() => {})
  }
}

export function connectDesktop(): void {
  if (!isTauri()) return
  const base = {
    status: () => command<CoreStatusPayload>('status'),
    rpc: (method: string, params?: unknown) => command('rpc', { method, params }),
    nativeHwnd: () => command<number>('native-hwnd'),
    preparePlaybackFullscreen: () => command<boolean>('prepare-playback-fullscreen'),
    restoreAfterPlaybackFullscreen: () => command<void>('restore-after-playback-fullscreen'),
    exportTask: (taskId: string) =>
      command<{
        canceled: boolean
        path?: string
        name?: string
        bytes?: number
        segments?: number
        done?: number
        total?: number
        error?: string
      }>('export', { taskId }).then(async (result) => {
        const r = result as {
          canceled: boolean
          path?: string
          name?: string
          bytes?: number
          segments?: number
          done?: number
          total?: number
          error?: string
        }
        // P60 Android：内核导出到应用缓存临时文件后，交给 Kotlin 写入系统「电影/PolyFrame」
        if (__PLATFORM__ === 'android' && !r.canceled && r.path) {
          const name = r.name || 'polyframe-export.mp4'
          const saved = await native<{ uri: string; display: string }>('exportMediaStore', { path: r.path, name })
          return { ...r, path: saved.display }
        }
        return r
      }) as Promise<{ canceled: boolean; path?: string; bytes?: number; segments?: number; done?: number; total?: number; error?: string }>,
    sniffMedia: (url: string, timeoutMs?: number) =>
      command<{ ok: boolean; playUrl?: string; candidates: string[]; ms: number; error?: string }>('sniff', {
        url,
        timeoutMs
      }),
    openParseWindow: (url: string) => command<{ ok: boolean }>('parse-open', { url }),
    setAppearance: (theme: string) => send('appearance', { theme }),
    diag: (tag: string, msg: string) => send('diag', { tag, msg }),
    diagPath: () => command<string>('diag-path'),
    openLog: () => command<boolean>('open-log'),
    openUrl: (url: string) => command<boolean>('open-url', { url }),
    onEvent: (callback: (ev: RpcNotification) => void) => subscribe('pf-event', callback),
    // ---- 独立小窗（播放页视频） ----
    openMini: () => command<{ opened: boolean; reused?: boolean }>('mini-open'),
    closeMini: () => command<void>('mini-close'),
    miniHwnd: () => command<number>('mini-hwnd'),
    miniEmit: (payload: unknown) => send('mini-emit', payload),
    onMiniAction: (callback: (payload: unknown) => void) => subscribe('pf-mini-action', callback),
    onMiniCloseRequested: (callback: () => void) => subscribe('pf-mini-close-requested', callback),
    onMiniClosed: (callback: () => void) => subscribe('pf-mini-closed', callback),
    onStatus: (callback: (st: CoreStatusPayload) => void) =>
      subscribe('pf-status', callback, () => {
        void command<CoreStatusPayload>('status').then(callback).catch(() => {})
      }),
    overlayCmd: (payload: unknown) => {
      overlayQueue = overlayQueue
        .then(() => command('overlay', payload))
        .catch((error) => console.warn('[overlay]', error))
    },
    onOverlayApply: (callback: (payload: unknown) => void) =>
      subscribe('pf-overlay-apply', callback, () => send('overlay', { type: 'ready' })),
    onOverlayReady: (callback: () => void) => subscribe('pf-overlay-ready', callback),
    updateState: () => command<UpdateState>('update-state'),
    updateCheck: () => command<UpdateState>('update-check'),
    updateDownload: () => command<UpdateState>('update-download'),
    updatePause: () => command<UpdateState>('update-pause'),
    updateInstall: () => command<UpdateState>('update-install'),
    updateOpenPermission: () => command<UpdateState>('update-permission'),
    updateSetConfig: (patch: unknown) => command<UpdateState>('update-config', patch),
    updateHistory: () => command<ReleaseInfo[]>('update-history'),
    updateInstallVersion: (tag: string) => command<UpdateState>('update-version', { tag }),
    updateTestChannels: () => command<ChannelProbe[]>('update-test'),
    updateRestoreBackup: () => command<UpdateState>('update-restore'),
    updateOpenDir: () => command<boolean>('update-dir'),
    onUpdateState: (callback: (st: UpdateState) => void) =>
      subscribe('pf-update-state', callback, () => {
        void command<UpdateState>('update-state').then(callback).catch(() => {})
      })
  }

  if (__PLATFORM__ === 'android') {
    window.polyframe = {
      ...base,
      platform: 'android',
      // ---- Media3 ExoPlayer ----
      exoAttach: (rect: ExoRect) => native('playerAttach', rect),
      exoDetach: () => native('playerDetach'),
      exoLoad: (opts: ExoLoadOptions) => native('playerLoad', opts),
      exoPlay: () => native('playerPlay'),
      exoPause: () => native('playerPause'),
      exoSeek: (seconds: number) => native('playerSeek', { seconds }),
      exoSetSpeed: (rate: number) => native('playerSetSpeed', { rate }),
      exoSetVolume: (volume: number, muted: boolean) => native('playerSetVolume', { volume, muted }),
      exoSelectTrack: (kind: 'audio' | 'video' | 'text', id: string) =>
        native('playerSelectTrack', { kind, id }),
      exoStop: () => native('playerStop'),
      onExoState: (cb: (state: ExoState) => void) => subscribeNative<ExoState>('state', cb),
      // ---- 系统集成 ----
      onRemote: (cb: (payload: AndroidRemoteAction) => void) =>
        subscribeNative<AndroidRemoteAction>('remote', cb),
      onPip: (cb: (inPip: boolean) => void) =>
        subscribeNative<{ inPip?: boolean }>('pip', (payload) => cb(!!payload?.inPip)),
      enterPip: () => native<boolean>('enterPip'),
      setOrientation: (mode: 'portrait' | 'landscape' | 'auto') => native('setOrientation', { mode }),
      keepAlive: (opts: { active: boolean; title?: string; text?: string }) =>
        native<void>('keepAlive', opts),
      exportToMediaStore: (opts: { path: string; name: string }) =>
        native<{ uri: string; display: string }>('exportMediaStore', opts),
      installApk: (path: string) => native('installApk', { path }),
      openParseOverlay: (url: string) => command('parse-open', { url }),
      onParseFound: (cb: (payload: { url: string }) => void) =>
        subscribeNative<{ url: string }>('parseUrl', cb),
      // ---- P76 电视 / 投影仪 ----
      tvInfo: () => native<TvInfo>('tvInfo'),
      showKeyboard: () => native<void>('showKeyboard')
    }
    return
  }

  window.polyframe = base
}
