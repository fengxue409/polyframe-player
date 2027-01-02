import type { CoreInfo, RpcNotification } from '@polyframe/shared'

/** 内核连接状态（与 main 进程 CoreStatusInfo 同构） */
export type CoreStatus = 'idle' | 'starting' | 'online' | 'unavailable' | 'error' | 'stopped'

export interface CoreStatusPayload {
  status: CoreStatus
  port?: number
  proxyPort?: number
  info?: CoreInfo
  error?: string
  binPath?: string
}

/** P60 Android：原生 ExoPlayer 状态（与 Kotlin PolyframePlugin 的状态事件同构） */
export interface ExoRect {
  x: number
  y: number
  w: number
  h: number
  dpr?: number
}

export interface ExoTrack {
  id: string
  kind: 'audio' | 'video' | 'text'
  label: string
  selected: boolean
}

export interface ExoState {
  playing: boolean
  paused: boolean
  buffering: boolean
  timePos: number
  duration: number
  bufferedPos: number
  eof: boolean
  /** 原生侧正在执行 seek（期间 timePos 可能还是旧值） */
  seeking: boolean
  loadId: number
  seekId: number
  speed: number
  tracks: ExoTrack[]
  error?: string
}

export interface ExoLoadOptions {
  url: string
  startAt?: number
  title?: string
  /** 播放器因编码/容器失败时的提示，供上层回退 hls.js */
  prefer?: 'hls' | 'progressive'
}

export interface AndroidRemoteAction {
  action: 'toggle' | 'next' | 'prev' | 'seek' | 'stop'
  value?: number
}

/** P76：电视/投影仪设备信息（Kotlin tvInfo） */
export interface TvInfo {
  tv: boolean
  hasTouch: boolean
  sdkInt: number
  model: string
  abi: string
  webview: string
}

/** 桌面 / Android 桥接 API。浏览器预览模式下不存在。 */
declare global {
  interface Window {
    polyframe?: {
      /** Android 桥接标记（桌面端为空） */
      platform?: 'android'
      status(): Promise<CoreStatusPayload>
      rpc(method: string, params?: unknown): Promise<unknown>
      /** 主窗口 HWND（10 进制；0 = 不可用） */
      nativeHwnd(): Promise<number>
      preparePlaybackFullscreen(): Promise<boolean>
      restoreAfterPlaybackFullscreen(): Promise<void>
      /** P6 合并导出：保存对话框 + 分片 concat */
      exportTask(taskId: string): Promise<{
        canceled: boolean
        path?: string
        bytes?: number
        segments?: number
        done?: number
        total?: number
        error?: string
      }>
      onEvent(cb: (ev: RpcNotification) => void): () => void
      onStatus(cb: (st: CoreStatusPayload) => void): () => void
      // ---- 独立小窗（播放页视频） ----
      openMini?(): Promise<{ opened: boolean; reused?: boolean }>
      closeMini?(): Promise<void>
      /** 小窗 HWND（libmpv 子窗口换挂目标） */
      miniHwnd?(): Promise<number>
      miniEmit?(payload: unknown): void
      onMiniAction?(cb: (payload: unknown) => void): () => void
      onMiniCloseRequested?(cb: () => void): () => void
      onMiniClosed?(cb: () => void): () => void
      setAppearance?(theme: string): void
      overlayCmd(payload: unknown): void
      onOverlayApply(cb: (payload: unknown) => void): () => void
      onOverlayReady(cb: () => void): () => void
      /** P10 嗅探：隐藏窗口实跑播放页，返回抓到的媒体直链候选 */
      sniffMedia?(
        url: string,
        timeoutMs?: number
      ): Promise<{ ok: boolean; playUrl?: string; candidates: string[]; ms: number; error?: string }>
      /** P10 用独立窗口打开播放页（嗅探失败兜底 / 需登录点播） */
      openParseWindow?(url: string): Promise<{ ok: boolean }>
      /** P37 诊断：把渲染层的 warn/error 转进主进程日志文件（只写不回传） */
      diag?(tag: string, msg: string): void
      /** P37 诊断：当前日志文件路径 */
      diagPath?(): Promise<string>
      /** P37 诊断：资源管理器定位日志文件 */
      openLog?(): Promise<boolean>
      /** 用系统默认浏览器打开外链（仅 http(s)） */
      openUrl?(url: string): Promise<boolean>
      // ---- P50 应用更新 ----
      updateState?(): Promise<UpdateState>
      updateCheck?(): Promise<UpdateState>
      updateDownload?(): Promise<UpdateState>
      updatePause?(): Promise<UpdateState>
      updateInstall?(): Promise<UpdateState>
      updateOpenPermission?(): Promise<UpdateState>
      updateSetConfig?(patch: Partial<UpdateConfig>): Promise<UpdateState>
      updateHistory?(): Promise<ReleaseInfo[]>
      updateInstallVersion?(tag: string): Promise<UpdateState>
      updateTestChannels?(): Promise<ChannelProbe[]>
      updateRestoreBackup?(): Promise<UpdateState>
      updateOpenDir?(): Promise<boolean>
      onUpdateState?(cb: (st: UpdateState) => void): () => void

      // ---- P60 Android：Media3 ExoPlayer ----
      exoAttach?(rect: ExoRect): Promise<void>
      exoDetach?(): Promise<void>
      exoLoad?(opts: ExoLoadOptions): Promise<void>
      exoPlay?(): Promise<void>
      exoPause?(): Promise<void>
      exoSeek?(seconds: number): Promise<void>
      exoSetSpeed?(rate: number): Promise<void>
      exoSetVolume?(volume: number, muted: boolean): Promise<void>
      exoSelectTrack?(kind: 'audio' | 'video' | 'text', id: string): Promise<void>
      exoStop?(): Promise<void>
      onExoState?(cb: (state: ExoState) => void): () => void
      onRemote?(cb: (payload: AndroidRemoteAction) => void): () => void
      onPip?(cb: (inPip: boolean) => void): () => void
      enterPip?(): Promise<boolean>
      setOrientation?(mode: 'portrait' | 'landscape' | 'auto'): Promise<void>
      /** P2 后台下载保活（前台服务） */
      keepAlive?(opts: { active: boolean; title?: string; text?: string }): Promise<void>
      /** P2 导出到系统「电影/PolyFrame」（MediaStore） */
      exportToMediaStore?(opts: { path: string; name: string }): Promise<{ uri: string; display: string }>
      /** P3 调起系统 APK 安装器 */
      installApk?(path: string): Promise<void>
      /** P3 应用内解析页 WebView（替代桌面隐藏窗口） */
      openParseOverlay?(url: string): Promise<{ ok: boolean }>
      /** P3 解析页覆盖层捕获到媒体地址 */
      onParseFound?(cb: (payload: { url: string }) => void): () => void
      /** P76 电视/投影仪设备信息 */
      tvInfo?(): Promise<TvInfo>
      /** P76 电视/投影仪：唤起系统输入法（遥控器选中输入框时） */
      showKeyboard?(): Promise<void>
    }
  }
}

/** ---- P50 应用更新（与主进程 updater.ts 同构） ---- */

export type UpdateForm = 'installer' | 'portable' | 'dev'

export type UpdatePhase =
  | 'idle'
  | 'checking'
  | 'uptodate'
  | 'available'
  | 'downloading'
  | 'paused'
  | 'downloaded'
  | 'applying'
  | 'restart-required'
  | 'error'

export interface UpdateConfig {
  enabled: boolean
  autoDownload: boolean
  intervalHours: number
  repo: string
  extraChannels: string[]
  disabledChannels: string[]
  lastGoodChannel: string
}

export interface ReleaseInfo {
  tag: string
  name: string
  notes: string
  publishedAt: string
  url: string
}

export interface UpdateProgress {
  received: number
  total: number
  speed: number
}

export interface UpdatePkg {
  path: string
  tag: string
  name: string
  shaVerified: boolean
  verifiedRepo: string | null
}

export interface UpdateState {
  phase: UpdatePhase
  form: UpdateForm
  currentVersion: string
  config: UpdateConfig
  latest: ReleaseInfo | null
  history: ReleaseInfo[]
  progress: UpdateProgress | null
  pkg: UpdatePkg | null
  backupAvailable: boolean
  replaceOnExit: boolean
  channel: string
  error: string
  /** 安卓：当前错误需要用户开启系统权限（安装未知应用 / 存储权限） */
  needPermission?: boolean
}

export interface ChannelProbe {
  id: string
  prefix: string
  ok: boolean
  ms: number
  /** 实测下载速度（字节/秒） */
  speed?: number
  /** 是否支持 Range 断点续传 */
  range?: boolean
  error?: string
}

export {}
