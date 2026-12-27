/**
 * P61 局域网互联（Pinia）
 *
 * 内存/网络/存储/同步/加速全部发生在内核（pf-lan）：
 * 本 store 只负责拉取 `lan.status`、监听 `lan.*` 通知与发起配对/配置 RPC。
 * 桌面与 Android 共用同一套状态与动作。
 */
import { defineStore } from 'pinia'
import { RpcMethod, type LanDiscoveredHost, type LanStatus } from '@polyframe/shared'
import { usePlayerStore } from './player'
import { onLanEvent } from './lanBus'

let unsubscribe: (() => void) | null = null
let refreshTimer: ReturnType<typeof setInterval> | null = null

export interface LanConfigPatch {
  hostEnabled?: boolean
  hostPort?: number
  discoveryPort?: number
  assistEnabled?: boolean
  assistMode?: 'stream' | 'precache'
  autoSync?: boolean
  autoCacheAccel?: boolean
  deviceName?: string
}

export const useLanStore = defineStore('lan', {
  state: () => ({
    status: null as LanStatus | null,
    hosts: [] as LanDiscoveredHost[],
    discovering: false,
    busy: '',
    error: '',
    lastRefreshAt: 0
  }),

  getters: {
    config: (state) => state.status?.config ?? null,
    peers: (state) => state.status?.peers ?? [],
    pcPeers: (state) => (state.status?.peers ?? []).filter((p) => p.role === 'host'),
    /** P62：可作为加速来源的对端（本机持有其 token） */
    sourcePeers: (state) => (state.status?.peers ?? []).filter((p) => p.canPull),
    /** P62：可使用本机缓存/同步的对端（对端持有本机 token） */
    servePeers: (state) => (state.status?.peers ?? []).filter((p) => p.canServe),
    /** P62：本机作为服务端向对端供片累计 */
    serve: (state) => state.status?.cache.serve ?? { hits: 0, bytes: 0 },
    /** P63：当前生效的加速来源（多来源按在线/延迟选优后由内核给出），不可用时回退首个来源 */
    activeSource: (state) => {
      const sources = (state.status?.peers ?? []).filter((p) => p.canPull)
      const id = state.status?.sync.activePeerId
      return sources.find((p) => p.id === id) ?? sources[0] ?? null
    },
    incoming: (state) => state.status?.pairing.incoming ?? [],
    pairCode: (state) => state.status?.pairing.code ?? null,
    clientPending: (state) => state.status?.sync.clientPending ?? null
  },

  actions: {
    async refresh(): Promise<void> {
      const player = usePlayerStore()
      if (!player.online) return
      try {
        const r = (await player.rpc(RpcMethod.LanStatus)) as LanStatus
        this.status = r
        this.lastRefreshAt = Date.now()
      } catch {
        // 内核重启中/离线：保留上次快照，由定时轮询恢复
      }
    },

    /** 设置页挂载时调用：立即拉取 + 订阅内核通知 + 低频兜底轮询 */
    init(): void {
      if (!unsubscribe) {
        unsubscribe = onLanEvent((method, params) => {
          if (method === 'lan.status.changed') {
            this.status = params as LanStatus
            this.lastRefreshAt = Date.now()
          } else if (method === 'lan.pair.incoming' || method === 'lan.history.updated') {
            void this.refresh()
          }
        })
      }
      if (!refreshTimer) {
        refreshTimer = setInterval(() => void this.refresh(), 4000)
      }
      void this.refresh()
    },

    stop(): void {
      if (refreshTimer) {
        clearInterval(refreshTimer)
        refreshTimer = null
      }
      if (unsubscribe) {
        unsubscribe()
        unsubscribe = null
      }
    },

    async setConfig(patch: LanConfigPatch): Promise<void> {
      const player = usePlayerStore()
      try {
        const r = (await player.rpc(RpcMethod.LanConfigSet, patch)) as {
          status?: LanStatus
          config?: LanStatus['config']
        }
        if (r?.status) this.status = r.status
        else await this.refresh()
      } catch (e) {
        this.error = (e as Error).message
        throw e
      }
    },

    async startPairCode(): Promise<{ code: string; expiresAt: number }> {
      const player = usePlayerStore()
      const r = (await player.rpc(RpcMethod.LanPairStart)) as {
        code: string
        expiresAt: number
        addresses?: string[]
        port?: number
      }
      await this.refresh()
      return r
    },

    async cancelPairCode(): Promise<void> {
      const player = usePlayerStore()
      await player.rpc(RpcMethod.LanPairCancel).catch(() => {})
      await this.refresh()
    },

    async approvePair(
      requestId: string,
      accept: boolean,
      permissions?: { syncHistory: boolean; useCache: boolean }
    ): Promise<void> {
      const player = usePlayerStore()
      await player.rpc(RpcMethod.LanPairApprove, { requestId, accept, permissions })
      await this.refresh()
    },

    async discover(): Promise<LanDiscoveredHost[]> {
      const player = usePlayerStore()
      this.discovering = true
      this.error = ''
      try {
        const r = (await player.rpc(RpcMethod.LanDiscover, { timeoutMs: 1300 })) as {
          hosts?: LanDiscoveredHost[]
        }
        this.hosts = r?.hosts ?? []
        return this.hosts
      } catch (e) {
        this.error = (e as Error).message
        throw e
      } finally {
        this.discovering = false
      }
    },

    async pairConnect(host: string, port: number, code: string, certHex?: string): Promise<void> {
      const player = usePlayerStore()
      this.busy = 'pair'
      this.error = ''
      try {
        await player.rpc(RpcMethod.LanPairConnect, { host, port, code, certHex })
        await this.refresh()
      } catch (e) {
        this.error = (e as Error).message
        throw e
      } finally {
        this.busy = ''
      }
    },

    async updatePeer(
      peerId: string,
      patch: { name?: string; permissions?: { syncHistory: boolean; useCache: boolean } }
    ): Promise<void> {
      const player = usePlayerStore()
      await player.rpc(RpcMethod.LanPeerUpdate, { peerId, ...patch })
      await this.refresh()
    },

    async removePeer(peerId: string): Promise<void> {
      const player = usePlayerStore()
      await player.rpc(RpcMethod.LanPeerRemove, { peerId })
      await this.refresh()
    },

    async syncNow(): Promise<void> {
      const player = usePlayerStore()
      await player.rpc(RpcMethod.LanSyncNow)
      await this.refresh()
    }
  }
})
