/**
 * P61 局域网通知总线：player.ts 收到 lan.* 通知后转发到这里，
 * 供 lan store / 历史刷新订阅，避免 store 之间静态循环依赖。
 */
type LanEventHandler = (method: string, params: unknown) => void

const handlers = new Set<LanEventHandler>()

export function onLanEvent(handler: LanEventHandler): () => void {
  handlers.add(handler)
  return () => {
    handlers.delete(handler)
  }
}

export function emitLanEvent(method: string, params: unknown): void {
  for (const handler of handlers) {
    try {
      handler(method, params)
    } catch {
      // 单个订阅者异常不影响其他订阅者
    }
  }
}
