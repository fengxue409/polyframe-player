/**
 * 片头片尾跳过（Pinia）
 *
 * 两级配置：
 * - 全局默认：启用 / 自动跳过 / 默认片头结束秒数 / 默认片尾时长秒数；
 * - 按剧记忆：以归一化片名（titleKey）为键保存该剧的片头/片尾设置，
 *   换集、换线路、换片源自动沿用；未单独设置的剧沿用全局默认。
 *
 * 落 localStorage（与音量、倍速、弹幕设置同层），不依赖内核在线。
 */
import { defineStore } from 'pinia'
import { titleKey } from './catalog'

export interface SkipRule {
  /** 片头结束时间（秒）；0 = 不跳过片头 */
  intro: number
  /** 片尾时长（秒，距结束多少秒开始算片尾）；0 = 不跳过片尾 */
  outro: number
}

export interface SkipSettings extends SkipRule {
  enabled: boolean
  /** true = 自动跳过；false = 只在片头/片尾区间显示「跳过」按钮 */
  auto: boolean
  /** 按剧名归一后的单剧覆盖 */
  series: Record<string, SkipRule>
}

export const DEFAULT_SKIP_SETTINGS: SkipSettings = {
  enabled: true,
  auto: false,
  intro: 0,
  outro: 0,
  series: {}
}

const LS_KEY = 'pf.skip.settings.v1'
/** 单个时长上限（秒）：避免手滑输入天文数字把进度条直接跳到片尾 */
const MAX_SECONDS = 3600
/** 起播位置超过该值视为续播：保留续播位置，不自动跳片头 */
export const SKIP_RESUME_GUARD = 10

function clampSeconds(v: unknown): number {
  const n = Number(v)
  if (!Number.isFinite(n)) return 0
  return Math.min(MAX_SECONDS, Math.max(0, Math.round(n)))
}

function loadSettings(): SkipSettings {
  try {
    const raw = localStorage.getItem(LS_KEY)
    if (!raw) return { ...DEFAULT_SKIP_SETTINGS, series: {} }
    const parsed = JSON.parse(raw) as Partial<SkipSettings> | null
    const series: Record<string, SkipRule> = {}
    if (parsed?.series && typeof parsed.series === 'object') {
      for (const [key, rule] of Object.entries(parsed.series)) {
        if (!key || !rule || typeof rule !== 'object') continue
        series[key] = { intro: clampSeconds(rule.intro), outro: clampSeconds(rule.outro) }
      }
    }
    return {
      enabled: parsed?.enabled !== false,
      auto: parsed?.auto === true,
      intro: clampSeconds(parsed?.intro),
      outro: clampSeconds(parsed?.outro),
      series
    }
  } catch {
    return { ...DEFAULT_SKIP_SETTINGS, series: {} }
  }
}

export type SkipPromptKind = 'intro' | 'outro'

export interface SkipPrompt {
  kind: SkipPromptKind
  /** 跳过后的目标位置（秒） */
  target: number
  /** 距跳过点还剩多少秒（片头 = 距片头结束；片尾 = 距片尾结束） */
  remain: number
}

/** 有效的片头/片尾区间（配置值超过片长 1 秒以上视为无效，避免把整集都当片头） */
function validRule(rule: SkipRule, dur: number): SkipRule {
  const intro = rule.intro > 0 && rule.intro < dur - 1 ? rule.intro : 0
  const outro = rule.outro > 0 && rule.outro < dur - 1 ? rule.outro : 0
  return { intro, outro }
}

/** 当前播放位置是否落在片头/片尾区间（驱动跳过按钮） */
export function computeSkipPrompt(pos: number, dur: number, rule: SkipRule): SkipPrompt | null {
  if (!Number.isFinite(dur) || dur <= 0 || !Number.isFinite(pos)) return null
  const r = validRule(rule, dur)
  const p = Math.max(0, pos)
  if (r.intro > 0 && p < r.intro) {
    return { kind: 'intro', target: r.intro, remain: r.intro - p }
  }
  if (r.outro > 0 && p >= dur - r.outro) {
    return { kind: 'outro', target: Math.max(0, dur - r.outro), remain: Math.max(0, dur - p) }
  }
  return null
}

export interface SkipAutoState {
  started: boolean
  /** 本集第一次拿到进度时的位置（用于判断是否续播） */
  startPos: number
  introDone: boolean
  outroDone: boolean
}

export function createSkipAutoState(): SkipAutoState {
  return { started: false, startPos: 0, introDone: false, outroDone: false }
}

/** 起播时登记起播位置：续播（> SKIP_RESUME_GUARD）不自动跳片头 */
export function armSkipAuto(state: SkipAutoState, startAt: number): void {
  state.started = true
  state.startPos = Math.max(0, startAt)
  state.introDone = startAt > SKIP_RESUME_GUARD
  state.outroDone = false
}

/**
 * 自动跳过判定：每集只对片头、片尾各触发一次。
 * 返回要执行的动作；null = 不处理。调用方在换集/重新起播时重置 state。
 */
export function nextAutoSkip(
  state: SkipAutoState,
  pos: number,
  dur: number,
  rule: SkipRule
): SkipPrompt | null {
  if (!Number.isFinite(dur) || dur <= 0 || !Number.isFinite(pos)) return null
  const r = validRule(rule, dur)
  const p = Math.max(0, pos)
  if (!state.started) {
    state.started = true
    state.startPos = p
  }
  if (!state.introDone && r.intro > 0) {
    // 无论跳过与否，本集的片头只判定一次：续播在片头中间不打扰，跳过之后再拖回开头也不重复跳
    state.introDone = true
    if (p < r.intro && state.startPos <= SKIP_RESUME_GUARD) {
      return { kind: 'intro', target: r.intro, remain: r.intro - p }
    }
  }
  if (!state.outroDone && r.outro > 0 && p >= dur - r.outro) {
    state.outroDone = true
    return { kind: 'outro', target: Math.max(0, dur - r.outro), remain: Math.max(0, dur - p) }
  }
  return null
}

export const useSkipStore = defineStore('skip', {
  state: () => ({
    settings: loadSettings()
  }),

  actions: {
    persist(): void {
      try {
        localStorage.setItem(LS_KEY, JSON.stringify(this.settings))
      } catch {
        /* 隐私模式 / 配额满：跳过配置只是体验项 */
      }
    },

    /** 当前播放内容的有效片头/片尾设置（有单剧覆盖优先，否则用全局默认） */
    ruleFor(title?: string): SkipRule {
      const key = title ? titleKey(title) : ''
      const saved = key ? this.settings.series[key] : undefined
      if (saved) return { ...saved }
      return { intro: this.settings.intro, outro: this.settings.outro }
    },

    /** 该剧是否有单独设置（决定是否显示「清除本剧设置」） */
    hasSeries(title?: string): boolean {
      const key = title ? titleKey(title) : ''
      return !!key && !!this.settings.series[key]
    },

    /** 改全局开关 / 默认时长 */
    saveGlobal(patch: Partial<Pick<SkipSettings, 'enabled' | 'auto' | 'intro' | 'outro'>>): void {
      if (patch.enabled !== undefined) this.settings.enabled = !!patch.enabled
      if (patch.auto !== undefined) this.settings.auto = !!patch.auto
      if (patch.intro !== undefined) this.settings.intro = clampSeconds(patch.intro)
      if (patch.outro !== undefined) this.settings.outro = clampSeconds(patch.outro)
      this.persist()
    },

    /** 改当前剧的片头/片尾；title 为空时写全局默认 */
    setRule(title: string | undefined, patch: Partial<SkipRule>): void {
      const key = title ? titleKey(title) : ''
      if (!key) {
        this.saveGlobal(patch)
        return
      }
      const base = this.ruleFor(title)
      const next: SkipRule = {
        intro: clampSeconds(patch.intro ?? base.intro),
        outro: clampSeconds(patch.outro ?? base.outro)
      }
      this.settings.series = { ...this.settings.series, [key]: next }
      this.persist()
    },

    /** 清除某剧的单剧设置（恢复沿用全局默认） */
    resetSeries(title?: string): void {
      const key = title ? titleKey(title) : ''
      if (!key || !this.settings.series[key]) return
      const next = { ...this.settings.series }
      delete next[key]
      this.settings.series = next
      this.persist()
    }
  }
})
