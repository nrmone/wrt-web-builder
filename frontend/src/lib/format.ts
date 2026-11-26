/** 展示用的格式化函数。时间戳一律 Unix 秒（docs/api.md §0）。 */
/** 相对时间：给"数据抓于 5 分钟前"这种提示用。 */
export function fromNow(unixSec: number | null | undefined): string {
  if (!unixSec) return '从未'
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSec)
  if (diff < 60) return `${diff} 秒前`
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`
  if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`
  return `${Math.floor(diff / 86400)} 天前`
}

export function fmtBytes(n: number | null | undefined): string {
  if (n === null || n === undefined || Number.isNaN(n)) return '—'
  if (n < 1024) return `${n} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let v = n / 1024
  let i = 0
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i += 1
  }
  return `${v.toFixed(v >= 10 ? 1 : 2)} ${units[i]}`
}

export function fmtDuration(secs: number | null | undefined): string {
  if (secs === null || secs === undefined) return '—'
  if (secs < 60) return `${secs} 秒`
  const m = Math.floor(secs / 60)
  const s = secs % 60
  if (m < 60) return `${m} 分 ${s} 秒`
  return `${Math.floor(m / 60)} 小时 ${m % 60} 分`
}

export function fmtTime(unixSec: number | null | undefined): string {
  if (!unixSec) return '—'
  return new Date(unixSec * 1000).toLocaleString('zh-CN', { hour12: false })
}
