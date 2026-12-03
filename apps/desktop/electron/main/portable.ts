import { existsSync, mkdirSync } from 'node:fs'
import fs from 'node:fs'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import path from 'node:path'
import { app, shell } from 'electron'
import { write as diag } from './diag'

export function portableExecutable(): string | null {
  const file = process.env.PORTABLE_EXECUTABLE_FILE
  return process.platform === 'win32' && app.isPackaged && file && path.isAbsolute(file)
    ? path.normalize(file)
    : null
}

export function ensurePortableShortcut(target: string): void {
  const description = 'PolyFrame Player 绿色版'
  try {
    const desktop = app.getPath('desktop')
    const link = path.join(desktop, 'PolyFrame Player（绿色版）.lnk')
    const existing = existsSync(link) ? shell.readShortcutLink(link) : null
    if (existing && existing.description !== description) return
    if (existing?.target.toLowerCase() === target.toLowerCase()) return
    mkdirSync(desktop, { recursive: true })
    const ok = shell.writeShortcutLink(link, existing ? 'update' : 'create', {
      target,
      cwd: path.dirname(target),
      description,
      icon: target,
      iconIndex: 0
    })
    if (!ok) diag('app', '绿色版桌面快捷方式创建失败')
  } catch (err) {
    diag('app', `绿色版桌面快捷方式创建失败：${(err as Error).message}`)
  }
}

export function portableUpdateErrorPath(target: string): string {
  return `${target}.pfupdate-error`
}

// 复制辅助程序，使 NSIS 在退出时可以正常清理旧版解包目录。
export async function swapPortableAfterExit(target: string, sha256: string, cacheDir: string): Promise<string> {
  await launchUpdateHelper(target, cacheDir, [target, String(process.pid), sha256])
  return `${target}.pfrestart-${process.pid}`
}

export async function installAfterExit(target: string, setup: string, sha256: string, cacheDir: string): Promise<void> {
  await launchUpdateHelper(target, cacheDir, ['--install', setup, target, String(process.pid), sha256])
}

async function launchUpdateHelper(target: string, cacheDir: string, args: string[]): Promise<void> {
  const helper = path.join(cacheDir, `pf-update-helper-${app.getVersion()}.exe`)
  const resource = path.join(process.resourcesPath, 'pf-core', 'pf-update-helper.exe')
  await fs.promises.mkdir(cacheDir, { recursive: true })
  await fs.promises.copyFile(resource, helper)
  const child = spawn(helper, [...args, ...process.argv.slice(1)], {
    detached: true,
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'ignore'],
    cwd: path.dirname(target)
  })
  const signal = AbortSignal.timeout(8_000)
  try {
    const [data] = await Promise.race([
      once(child.stdout, 'data', { signal }),
      once(child, 'exit', { signal }).then(([code]) => { throw new Error(`更新进程提前退出（${code}）`) })
    ])
    if (String(data).trim() !== 'ready') throw new Error('更新进程未就绪')
  } catch (err) {
    child.kill()
    throw err
  } finally {
    child.stdout.destroy()
    child.unref()
  }
}
