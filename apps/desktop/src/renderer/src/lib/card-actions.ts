import type { CatalogCard, Favorite, PlayHistoryItem } from '@polyframe/shared'

/**
 * 影视卡片的右键动作共用逻辑：收藏匹配 + 历史记录合成卡片。
 * 首页（继续观看）与历史页都要「从播放记录收藏」，聚合卡片字段要求一致，
 * 放这里避免两处各写一份、以后改一处漏一处。
 */

/** 收藏按片名匹配（播放记录没有年份，不能按 片名+年份 判等） */
export function favoriteByTitle(favorites: readonly Favorite[], title: string): Favorite | undefined {
  return favorites.find((f) => f.name === title)
}

/** 播放记录不是聚合卡片：用记录里的源站合成一张最小卡片，交给内核聚合收藏 */
export function cardFromHistory(item: PlayHistoryItem): CatalogCard | null {
  if (!item.api || !item.vodId) return null
  return {
    key: item.key,
    name: item.title,
    poster: item.poster,
    sourceCount: 1,
    entries: [{ siteName: item.siteName || '片源', api: item.api, vodId: item.vodId }]
  }
}
