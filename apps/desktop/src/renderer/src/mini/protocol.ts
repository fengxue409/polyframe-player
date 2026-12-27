/** 独立小窗协议：主窗口 ↔ 小窗（都经 Tauri 事件，不走内核 RPC）。 */

export type MiniEngine = 'hls' | 'mpv' | 'exo'

/** 视频区在**小窗客户区**内的物理像素矩形（mpv.move 坐标系） */
export interface MiniRect {
  x: number
  y: number
  w: number
  h: number
  clipBottom: number
}

/** 主窗口 → 小窗：初始化/状态同步 */
export interface MiniInit {
  type: 'init'
  engine: MiniEngine
  url: string
  title: string
  position: number
  duration: number
  paused: boolean
  rate: number
  /** hls 小窗沿用主窗口音量 */
  volume: number
  muted: boolean
}

export interface MiniState {
  type: 'state'
  position: number
  duration: number
  paused: boolean
  rate?: number
  volume?: number
  muted?: boolean
}

export type MiniCommand =
  | MiniInit
  | MiniState
  | { type: 'episodes'; names: string[]; index: number }
  | { type: 'qualities'; items: { id: number; label: string }[]; active: number }

/** 小窗 → 主窗口 */
export type MiniAction =
  | { type: 'ready' }
  | {
      type: 'state'
      position: number
      duration: number
      paused: boolean
      rate?: number
      volume?: number
      muted?: boolean
    }
  | {
      type: 'cmd'
      cmd:
        | 'toggle'
        | 'seek'
        | 'prev'
        | 'next'
        | 'volume'
        | 'mute'
        | 'rate'
        | 'episodes'
        | 'episode'
        | 'qualities'
        | 'quality'
      value?: number | boolean
    }
  | { type: 'rect'; rect: MiniRect }
  | { type: 'ended' }
  | { type: 'close' }
