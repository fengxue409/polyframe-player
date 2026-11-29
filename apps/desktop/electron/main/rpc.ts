import { spawn, type ChildProcess } from 'node:child_process'
import { EventEmitter } from 'node:events'
import net from 'node:net'
import readline from 'node:readline'
import type { CoreInfo } from '@polyframe/shared'
import { write as diag } from './diag'

export type CoreStatus = 'idle' | 'starting' | 'online' | 'unavailable' | 'error' | 'stopped'

export interface CoreStatusInfo {
  status: CoreStatus
  port?: number
  proxyPort?: number
  info?: CoreInfo
  error?: string
  binPath?: string
}

interface PendingRequest {
  resolve: (value: unknown) => void
  reject: (err: Error) => void
  timer: NodeJS.Timeout
}

const START_TIMEOUT_MS = 15_000
/**
 * 单条 RPC 等待上限。P43 从 10s 提到 35s：
 * - 单源请求超时 9s，搜索失败还会回退 videolist（9+9=18s）；
 * - `catalog.category` 的填页循环最多连翻 3 页（窄筛选时 3×9=27s）。
 * 上限压得太低，慢源站会被前端记成「请求超时」，看着又像「结果少」。
 */
const REQUEST_TIMEOUT_MS = 35_000

/**
 * Rust 内核桥接：spawn pf-core → stdout 端口发现 → TCP NDJSON RPC。
 * 内核通知（task.updated / core.log）通过 'event' 事件对外广播。
 */
export class CoreBridge extends EventEmitter {
  private proc: ChildProcess | null = null
  private binPath: string | null = null
  private socket: net.Socket | null = null
  private pending = new Map<number, PendingRequest>()
  private nextId = 1
  private stdoutBuf = ''

  private statusValue: CoreStatus = 'idle'
  private statusError = ''
  private port = 0
  private proxyPort = 0
  private rpcToken = ''
  private info: CoreInfo | null = null

  statusSnapshot(): CoreStatusInfo {
    return {
      status: this.statusValue,
      port: this.port || undefined,
      proxyPort: this.proxyPort || undefined,
      info: this.info ?? undefined,
      error: this.statusError || undefined,
      binPath: this.binPath ?? undefined
    }
  }

  /** 崩溃自动重启：异常退出且非人为 stop 时，1s 后拉起（限 5 次，防崩溃循环） */
  private restartAttempts = 0
  private restartTimer: NodeJS.Timeout | null = null
  private static MAX_RESTARTS = 5

  /** 幂等调度重启：socket close 与 proc exit 都可能触发，只生效一次 */
  private scheduleRestart(reason: string): void {
    const bin = this.binPath
    if (!bin) return
    if (this.restartTimer) return
    if (this.restartAttempts >= CoreBridge.MAX_RESTARTS) {
      console.error(`[bridge] restart limit reached, give up (${reason})`)
      return
    }
    this.restartAttempts += 1
    this.restartTimer = setTimeout(() => {
      this.restartTimer = null
      console.error(`[bridge] restart tick (${reason}) status=${this.statusValue}`)
      if (this.statusValue !== 'stopped') {
        void this.start(bin).then(() =>
          console.error(`[bridge] start() done status=${this.statusValue}`)
        )
      }
    }, 1000)
  }

  private setStatus(status: CoreStatus, error = ''): void {
    diag('core-status', `${this.statusValue} → ${status}${error ? ` (${error})` : ''}`)
    this.statusValue = status
    this.statusError = error
    this.emit('status', this.statusSnapshot())
  }

  private fail(message: string, reason: string): void {
    this.stop(true)
    this.setStatus('error', message)
    this.scheduleRestart(reason)
  }

  /** 启动内核；bin 为 null 表示未找到可执行文件 → unavailable（UI 优雅降级） */
  async start(bin: string | null): Promise<void> {
    this.stop(true)
    this.binPath = bin
    if (!bin) {
      this.setStatus('unavailable', '未找到 pf-core.exe（先运行 pnpm core:build 构建 Rust 内核）')
      return
    }
    this.setStatus('starting')
    const proc = spawn(bin, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
    this.proc = proc
    diag('main', `[bridge] spawned pid=${proc.pid} bin=${bin}`)
    console.error(`[bridge] spawned pid=${proc.pid}`)

    proc.stdout.setEncoding('utf8')
    proc.stdout.on('data', (chunk: string) => {
      if (this.proc === proc) this.consumeStdout(chunk)
    })
    // 内核 stderr 是调试日志（含 `[pf-proxy] 回源失败` 这类唯一故障取证）：
    // 不落盘就永远查不了「黑屏」，但也绝不能同步写（Windows 管道反压）。diag 内部是异步流。
    proc.stderr.setEncoding('utf8')
    proc.stderr.on('data', (chunk: string) => diag('core', chunk))
    proc.on('error', (err) => {
      if (this.proc === proc) this.fail(`内核进程启动失败: ${err.message}`, 'proc error')
    })
    proc.once('exit', (code, signal) => {
      if (this.proc === proc) {
        this.fail(`内核进程退出（code=${code ?? signal}）`, 'proc exit')
      }
    })

    // 等待端口发现（端口 + 鉴权 token 都就绪才连接）
    const deadline = Date.now() + START_TIMEOUT_MS
    while (this.proc === proc && (this.port === 0 || !this.rpcToken) && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 50))
    }
    if (this.proc !== proc) return
    if (this.port === 0) {
      this.fail('等待 PF_CORE_PORT 超时', 'startup timeout')
      return
    }
    if (!this.rpcToken) {
      this.fail('等待 PF_CORE_TOKEN 超时', 'startup timeout')
      return
    }

    await this.connect()
  }

  /** 停止内核；silent=true 不向 UI 广播状态变化（用于 start 前重置） */
  stop(silent = false): void {
    if (this.restartTimer) {
      clearTimeout(this.restartTimer)
      this.restartTimer = null
    }
    this.teardownSocket()
    const proc = this.proc
    this.proc = null
    if (proc && proc.exitCode === null && proc.signalCode === null) {
      proc.kill()
    }
    this.port = 0
    this.proxyPort = 0
    this.rpcToken = ''
    this.info = null
    this.stdoutBuf = ''
    if (!silent) this.setStatus('stopped')
  }

  private consumeStdout(chunk: string): void {
    this.stdoutBuf += chunk
    let idx: number
    while ((idx = this.stdoutBuf.indexOf('\n')) >= 0) {
      const line = this.stdoutBuf.slice(0, idx).trim()
      this.stdoutBuf = this.stdoutBuf.slice(idx + 1)
      const m = line.match(/^PF_CORE_PORT=(\d+)$/)
      if (m) this.port = Number(m[1])
      const pm = line.match(/^PF_PROXY_PORT=(\d+)$/)
      if (pm) this.proxyPort = Number(pm[1])
      // H2：连接鉴权 token（与端口发现同协议经 stdout 传递）
      const tm = line.match(/^PF_CORE_TOKEN=([0-9a-f]+)$/)
      if (tm) this.rpcToken = tm[1]
    }
  }

  private async connect(): Promise<void> {
    const socket = net.connect(this.port, '127.0.0.1')
    this.socket = socket
    socket.setNoDelay(true)
    const rl = readline.createInterface({ input: socket, crlfDelay: Infinity })
    const onError = (err: Error): void => {
      if (this.socket === socket) this.fail(`内核连接错误: ${err.message}`, 'socket error')
    }
    socket.on('error', onError)
    rl.on('error', onError)
    rl.on('line', (line) => {
      if (this.socket === socket) this.handleLine(line.trim())
    })
    socket.on('close', () => {
      rl.close()
      if (this.socket === socket) this.fail('与内核的连接已断开', 'socket close')
    })

    // socket 会按顺序发送连接建立前写入的数据：先鉴权，再发送 core.hello。
    socket.write(`PF_AUTH ${this.rpcToken}\n`)
    try {
      const info = (await this.request('core.hello')) as CoreInfo
      if (this.socket !== socket) return
      this.info = info
      this.proxyPort = this.info?.proxyPort ?? 0
      this.restartAttempts = 0
      this.setStatus('online')
    } catch (err) {
      if (this.socket === socket) this.fail(`core.hello 失败: ${(err as Error).message}`, 'handshake failed')
    }
  }

  private teardownSocket(): void {
    for (const p of this.pending.values()) {
      clearTimeout(p.timer)
      p.reject(new Error('core 已停止'))
    }
    this.pending.clear()
    const socket = this.socket
    this.socket = null
    socket?.destroy()
  }

  /** NDJSON 帧解析：响应按 id 关联，通知广播 */
  private handleLine(line: string): void {
    if (!line) return
    let msg: any
    try {
      msg = JSON.parse(line)
    } catch {
      return
    }
    if (msg?.id !== undefined && msg?.id !== null && ('result' in msg || 'error' in msg)) {
      const p = this.pending.get(msg.id)
      if (p) {
        this.pending.delete(msg.id)
        clearTimeout(p.timer)
        if (msg.error) p.reject(new Error(msg.error.message ?? 'RPC error'))
        else p.resolve(msg.result)
      }
    } else if (typeof msg?.method === 'string') {
      this.emit('event', msg)
    }
  }

  request(method: string, params?: unknown, timeoutMs = REQUEST_TIMEOUT_MS): Promise<unknown> {
    const socket = this.socket
    if (!socket || socket.destroyed) return Promise.reject(new Error('内核未连接'))
    const id = this.nextId++
    return new Promise<unknown>((resolve, reject) => {
      const frame = JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n'
      const timer = setTimeout(() => {
        this.pending.delete(id)
        reject(new Error(`RPC 超时: ${method}`))
      }, timeoutMs)
      this.pending.set(id, { resolve, reject, timer })
      socket.write(frame)
    })
  }
}
