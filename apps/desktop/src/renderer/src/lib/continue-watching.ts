import type { PlayHistoryItem, Task, TaskSeries } from '@polyframe/shared'
import { historyDone } from '../stores/history'
import { episodeTitle, normalizeTitle, workKind, workYear } from './video-groups'

export interface ContinueCard {
  item: PlayHistoryItem
  title: string
  episodeName: string
  poster?: string
  historyKeys: string[]
}

function soleValue(values: string[]): string {
  const known = new Set(values.filter(Boolean))
  return known.size === 1 ? [...known][0] : ''
}

/** 能续播：看过一段（>15s）且未播完 —— 与卡片展示口径一致 */
function resumable(item: PlayHistoryItem): boolean {
  return item.positionSec > 15 && !historyDone(item)
}

/**
 * 同集判定：同一集换了片源时播放地址会变，但片名与集名不变。
 * 历史按「来源站 + vodId」去重，换源/重新打开卡片会为同一集再写一条记录，
 * 这两条必须认作同一集，否则空进度的那条会把真正看过的进度顶掉。
 */
function sameEpisode(a: PlayHistoryItem, b: PlayHistoryItem): boolean {
  if (a.episodeUrl && a.episodeUrl === b.episodeUrl) return true
  return (
    !!a.episodeName &&
    a.episodeName === b.episodeName &&
    normalizeTitle(a.title) === normalizeTitle(b.title)
  )
}

export function continueCards(
  items: PlayHistoryItem[],
  tasks: Task[],
  dismissed: ReadonlySet<string>
): ContinueCard[] {
  const seriesByUrl = new Map<string, TaskSeries>()
  for (const task of tasks) {
    if (task.series) seriesByUrl.set(task.url, task.series)
  }

  const byTitle = new Map<string, ContinueCard[]>()
  for (const item of [...items].sort((a, b) => b.playedAt - a.playedAt)) {
    const series = seriesByUrl.get(item.episodeUrl)
    const title = series?.title || (!item.api && episodeTitle(item.title)) || item.title
    // 「未命名」的直链没有可靠的作品名，按记录保留。
    const identity = title === '未命名' ? '' : normalizeTitle(title)
    const key = identity ? 'title:' + identity : 'history:' + item.key
    const card = {
      item,
      title,
      episodeName: item.episodeName || series?.episodeName || '',
      poster: item.poster || series?.poster || undefined,
      historyKeys: [item.key]
    }
    const cards = byTitle.get(key)
    if (cards) cards.push(card)
    else byTitle.set(key, [card])
  }

  const grouped: ContinueCard[] = []
  for (const cards of byTitle.values()) {
    const records = cards.map((card) => {
      const series = seriesByUrl.get(card.item.episodeUrl)
      return { card, year: workYear(series?.year), kind: workKind(series?.typeName) }
    })
    const year = soleValue(records.map((record) => record.year))
    const editions = new Map<string, ContinueCard>()
    for (const record of records) {
      const { card } = record
      const editionYear = record.year || year
      const editionKind = record.kind || soleValue(records
        .filter((other) => (other.year || year) === editionYear)
        .map((other) => other.kind))
      const key = JSON.stringify([editionYear, editionKind])
      const existing = editions.get(key)
      if (existing) {
        existing.historyKeys.push(card.item.key)
        existing.poster ||= card.poster
        // 同组里最新那条可能只是「重新打开 / 换源」写下的空进度记录（position=0）。
        // 它一旦被选中，整部片就会被「看过 >15s」的规则过滤掉，继续观看里直接消失。
        // 同一集另有真实进度时，把进度归属换回那条记录。
        if (!resumable(existing.item) && resumable(card.item) && sameEpisode(existing.item, card.item)) {
          existing.item = card.item
          existing.episodeName = card.episodeName || existing.episodeName
        }
      } else {
        editions.set(key, card)
      }
    }
    grouped.push(...editions.values())
  }

  // 先选最近的一次，再判断能否续播，避免旧片源的进度在播完后重新出现。
  return grouped
    .filter(({ item }) => item.positionSec > 15 && !historyDone(item) && !dismissed.has(item.key))
    .sort((a, b) => b.item.playedAt - a.item.playedAt)
    .slice(0, 12)
}
