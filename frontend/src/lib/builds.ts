import type { LogEvent } from '@/api/types'

/**
 * 构建流水线的阶段名，顺序取后端 `crates/server/src/build/pipeline.rs` 里的 STAGE_* 常量，
 * 并用真构建日志核对过（b20261125-183411-fc9f4c 的 stage 顺序就是这八个）。
 *
 * 注意 docs/api.md §10 只列了六个（漏了 `体检` 和 `回传`，`清理` 又只在保留策略真删东西时才出现）——
 * 以代码和日志为准。顺序写死是故意的：从日志里猜顺序的话，进度条会出现"产物 → 工具链"这种倒退。
 * 后端要是加了阶段，这里没跟上，页面上该阶段会落在进度条之外（仍会出现在日志分组里），不会吞日志。
 */
export const PIPELINE = ['体检', '工具链', '配置注入', '第三方包', 'make image', '产物', '回传', '清理'] as const

export const ACTIVE_STATUSES: ReadonlyArray<string> = ['queued', 'running']

export function isRunning(status: string | undefined): boolean {
  return status ? ACTIVE_STATUSES.includes(status) : false
}

export function fmtBytes(n: number | null | undefined): string {
  if (n == null) return '?'
  if (n < 1024) return `${n} B`
  const mb = n / (1024 * 1024)
  if (mb < 1024) return `${mb.toFixed(1)} MB`
  return `${(mb / 1024).toFixed(2)} GB`
}

export function fmtRate(bps: number | null | undefined): string {
  return bps ? `${fmtBytes(bps)}/s` : ''
}

/** 进度百分比；total 缺失（后端会省略）时返回 null，让 UI 显示不确定条而不是"0%" */
export function pct(done: number, total?: number): number | null {
  if (!total || total <= 0) return null
  return Math.min(100, Math.round((done / total) * 100))
}

/** 从 `[code] 正文` 形式的日志行里取 code（后端的告警/错误行都带这个前缀） */
export function logCode(line: string): string | null {
  const m = /^\s*\[([a-z0-9_]+)\]/.exec(line)
  return m?.[1] ?? null
}

export function fmtLogLine(e: LogEvent): string {
  const t = new Date(e.ts * 1000)
  const stamp = `${t.getFullYear()}-${String(t.getMonth() + 1).padStart(2, '0')}-${String(t.getDate()).padStart(2, '0')} ${String(t.getHours()).padStart(2, '0')}:${String(t.getMinutes()).padStart(2, '0')}:${String(t.getSeconds()).padStart(2, '0')}`
  return `${stamp} ${e.level.toUpperCase().padEnd(5)} [${e.stage}] ${e.line}`
}

/**
 * 解析一段 SSE 文本（用于"下载全文"和回放历史日志）。
 *
 * 为什么要自己解析：后端只有 `/events`（SSE）这一个日志出口，没有 `GET /log` 那种纯文本接口
 * —— 所以"全文"= 把 `?from=0` 的流读到底。`EventSource` 不能拿来 fetch 文本，只能自己切帧。
 */
export function parseSse(text: string): LogEvent[] {
  const out: LogEvent[] = []
  for (const block of text.split(/\r?\n\r?\n/)) {
    const dataLines = block
      .split(/\r?\n/)
      .filter((l) => l.startsWith('data:'))
      .map((l) => l.slice(5).trimStart())
    if (dataLines.length === 0) continue
    try {
      const obj = JSON.parse(dataLines.join('\n'))
      if (typeof obj?.seq === 'number' && typeof obj?.line === 'string') out.push(obj as LogEvent)
    } catch {
      // 心跳注释、`event: done` 的 data 都不是日志行，忽略即可
    }
  }
  return out
}

/**
 * 拉某个构建的完整日志。
 * 结束的构建流会自己关闭；还在跑的构建流不关闭，所以调用方要么传 AbortSignal，
 * 要么只在结束后调用（组件里就是这么做的，运行中导出的是"已收到的部分"）。
 */
export async function fetchFullLog(logUrl: string, signal?: AbortSignal): Promise<LogEvent[]> {
  const sep = logUrl.includes('?') ? '&' : '?'
  const res = await fetch(`${logUrl}${sep}from=0`, { signal })
  if (!res.ok) throw new Error(`HTTP ${res.status}`)
  const text = await res.text()
  return parseSse(text).sort((a, b) => a.seq - b.seq)
}

/** 触发浏览器下载（日志全文用；产物下载走后端，见 3.9） */
export function downloadText(filename: string, text: string): void {
  const blob = new Blob([text], { type: 'text/plain;charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = filename
  document.body.appendChild(a)
  a.click()
  a.remove()
  setTimeout(() => URL.revokeObjectURL(url), 10_000)
}
