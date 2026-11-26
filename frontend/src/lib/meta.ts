import type { VersionInfo } from '@/api/types'
import { fromNow } from '@/lib/format'

/**
 * 过期判定在前端做：后端 `GET /api/versions` 只给 `fetched_at`，不给 stale 标记。
 * 阈值与后端默认值一致（`IWRT_SNAPSHOT_TTL_HOURS`，默认 24）；
 * 正式版按 docs/api.md §0 视为不变，不判过期，只在需要强制重取时点"刷新元数据"。
 */
export const SNAPSHOT_TTL_HOURS = 24

export interface StaleInfo {
  stale: boolean
  /** 直接可显示的文案；不过期时为 null */
  label: string | null
}

export function staleInfo(v: VersionInfo, nowSec = Math.floor(Date.now() / 1000)): StaleInfo {
  if (v.channel !== 'snapshots') return { stale: false, label: null }
  const ageHours = (nowSec - v.fetched_at) / 3600
  if (ageHours < SNAPSHOT_TTL_HOURS) return { stale: false, label: null }
  return {
    stale: true,
    label: `snapshots 的机型与包数据已抓取于 ${fromNow(v.fetched_at)}，超过 ${SNAPSHOT_TTL_HOURS} 小时，建议先点"刷新元数据"再构建`,
  }
}
