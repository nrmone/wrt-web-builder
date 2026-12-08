import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { AlertOctagon, AlertTriangle, ArrowDownToLine, Download, Pause, Play } from 'lucide-react'

import { api } from '@/api/client'
import type { BuildDetail, LogEvent, SpecProblem } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { downloadText, fetchFullLog, fmtBytes, fmtLogLine, fmtRate, isRunning, logCode, pct, PIPELINE } from '@/lib/builds'
import { SECRET_MASK } from '@/lib/network'
import { useApi } from '@/lib/useApi'

/**
 * 构建进度视图（第 9 步提交之后、以及第 11 步"在历史里接着看"都用它）。
 *
 * 从 BuildPanel 抽出来是因为两处需要同一份逻辑：提交后现场看，和刷新页面后在构建历史里
 * 把同一条继续看完。留两套实现的话，实时那套的三条 SSE 坑（见下）只会在其中一套里修。
 *
 * 三条设计约束（都来自 docs/api.md）：
 * 1. 201 之后必须马上开 SSE —— 日志是唯一能看懂构建在干什么的东西；
 * 2. 补发靠 seq 去重，**不能**假设"实时帧一定接在历史帧后面且不重叠"（服务端先订阅再查库）；
 * 3. 口令在后端已经一律是 `***`，前端原样显示，不做"还原"也不二次打码。
 */
// ------------------------------------------------------------------ 进度视图

export function BuildWatch({ buildId, submitWarnings = [] }: { buildId: string; submitWarnings?: SpecProblem[] }) {
  // log_url 就是 docs/api.md §11 那个形状；自己拼，详情还没回来也能先把日志流挂上
  const logUrl = `/api/builds/${buildId}/events`
  const detail = useApi<BuildDetail>(`/builds/${buildId}`)
  // id 根本不存在（详情 404）：不拦下来就会 500 ms → 15 s 指数退避地重试日志流，每轮再撞一次 404
  // —— 把“这条不存在”显示成“后端在反复抽风”。必须在日志流 effect 之前声明（deps 里要用它）
  const notFound = detail.error?.status === 404
  const [events, setEvents] = useState<LogEvent[]>([])
  const [esState, setEsState] = useState<'connecting' | 'open' | 'reconnecting' | 'closed'>('connecting')
  const [gap, setGap] = useState<string | null>(null)
  const lastSeq = useRef(0)
  const seen = useRef(new Set<number>())
  /** 收到 done 或详情已是终态：之后不再重连，徽章才是“已结束” */
  const finishedRef = useRef(false)
  const attemptRef = useRef(0)
  const retryTimer = useRef<number | null>(null)
  /** +1 就重开一次日志流。重连由我们自己掌握：代理/网关回 502 时浏览器会把 EventSource 直接判死（readyState=CLOSED）并永不重试 */
  const [esNonce, setEsNonce] = useState(0)

  // 只有换构建才清日志（同一页面连着提交两次，组件不会重挂）。重开日志流时不能清：
  // 补发要一个来回，清了就等于把已经看到的内容抹掉。
  useEffect(() => {
    finishedRef.current = false
    attemptRef.current = 0
    lastSeq.current = 0
    seen.current = new Set()
    setEvents([])
    setGap(null)
  }, [buildId])

  // SSE：日志主通道
  useEffect(() => {
    if (finishedRef.current || notFound) return
    // 重开时自己带上 from：浏览器只在它自己重连时发 Last-Event-ID，我们 new 一个新的它是不会带的。
    // 不带 from 服务端会全量重发（seq 去重后不会重复，但白跑一趟），带上就刚好接上。
    const url = lastSeq.current > 0 ? `${logUrl}?from=${lastSeq.current}` : logUrl
    const es = new EventSource(url)
    /** 安排一次重开（已经在排了就不要再排一次） */
    const retry = (delay: number) => {
      if (retryTimer.current != null) return
      retryTimer.current = window.setTimeout(() => {
        retryTimer.current = null
        setEsNonce((n) => n + 1)
      }, delay)
    }
    // 不预先当作已连上：'open' 只由 onopen 给出，否则后端死了也会先闪一下"实时连接中"
    setEsState('connecting')

    es.onmessage = (ev) => {
      let e: LogEvent
      try {
        e = JSON.parse(ev.data) as LogEvent
      } catch {
        return
      }
      // 重连补发会和实时帧重叠（服务端先订阅再查库），按 seq 去重
      if (seen.current.has(e.seq)) return
      if (lastSeq.current > 0 && e.seq > lastSeq.current + 1) {
        // 跳号不一定等于丢行：不落库的进度帧也占 seq（docs/api.md §10），
        // 所以断线重连从库里补发时，被采样的那几段进度号就是缺的。文案按这个说，
        // 不要一上来就喊"日志丢了"—— 用户会被吓得刷新掉一个正在跑的构建页面。
        setGap(`日志序号从 ${lastSeq.current} 跳到 ${e.seq}（中间 ${e.seq - lastSeq.current - 1} 个号没内容，通常是被采样的进度帧占掉的号）。若下面明显缺了正常日志，请刷新页面`)
      }
      seen.current.add(e.seq)
      lastSeq.current = e.seq
      setEvents((prev) => [...prev, e])
    }
    es.onopen = () => {
      attemptRef.current = 0
      if (!finishedRef.current) setEsState('open')
    }
    es.onerror = () => {
      if (finishedRef.current) {
        es.close()
        setEsState('closed')
        return
      }
      // 到这儿只有两种情况：连接被掉（后端 kill / 网络抖）或者代理回了非 200。
      // 后者浏览器不再重试，所以重试我们做：500ms 起指数退避，上限 15s。
      setEsState('reconnecting')
      es.close()
      const delay = Math.min(15_000, 500 * 2 ** attemptRef.current)
      attemptRef.current += 1
      retry(delay)
    }
    es.addEventListener('done', () => {
      es.close()
      // 排队的构建：后端此刻还没有它的实时总线（总线是开跑才建的），日志流补完历史就直接 done，
      // 但这不代表构建结题。不问一句状态就把流标成“已结束”，排队那条的日志会永远空白。
      void api
        .get<BuildDetail>(`/builds/${buildId}`)
        .then((d) => {
          if (isRunning(d.status)) {
            setEsState('reconnecting')
            retry(1500) // 1.5s 后重新挂上去，带上 from，开跑的行一行不会漏
          } else {
            finishedRef.current = true
            setEsState('closed')
          }
        })
        .catch(() => retry(2000))
      detail.refresh()
    })
    return () => {
      es.close()
      if (retryTimer.current != null) {
        clearTimeout(retryTimer.current)
        retryTimer.current = null
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [logUrl, esNonce, notFound])

  // 详情接口都问不通，后端八成是没了（kill / 重启 / 网络断）。这时候 SSE 那条连接可能还挂在
  // 已建立的 TCP 上不报错 —— 尤其是 make image 这种几分钟不推一行日志的安静阶段。
  // 所以判定断线不能只指望 EventSource 自己发现：轮询一失败就把日志标成重连并安排重开。
  useEffect(() => {
    if (!detail.error || notFound) return
    const st = detail.data?.status
    if (st && !isRunning(st)) return // 构建已经结题，问不通就算了，别把已结束日志重开
    if (finishedRef.current) return
    setEsState('reconnecting')
    if (retryTimer.current == null) {
      retryTimer.current = window.setTimeout(() => {
        retryTimer.current = null
        setEsNonce((n) => n + 1)
      }, 1000)
    }
  }, [detail.error, detail.data?.status, notFound])

  const status = notFound ? 'missing' : (detail.data?.status ?? 'queued')
  const running = !notFound && isRunning(status)

  // 详情已是终态但日志流还挂着（补发那一帧 done 丢了）：同样把徽章收为已结束
  useEffect(() => {
    if (running) return
    finishedRef.current = true
    setEsState('closed')
  }, [running])

  // 排队位次、阶段、最终状态这些以详情接口为准（SSE 只推日志），跑着的时候 4 s 问一次
  useEffect(() => {
    if (!running) return
    const t = setInterval(() => detail.refresh(), 4000)
    return () => clearInterval(t)
  }, [running, detail])

  const latest = useMemo(() => [...events].reverse().find((e) => e.progress), [events])

  if (notFound) {
    return (
      <div data-testid="build-watch" data-status="missing">
        <p className="text-sm text-destructive" data-testid="build-not-found">
          读不到这条构建 <span className="font-mono">{buildId}</span>：{detail.error?.message}（没有给它挂日志流）
        </p>
      </div>
    )
  }

  return (
    <div className="space-y-4" data-testid="build-watch" data-status={status}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-mono text-sm" data-testid="build-id">
          {buildId}
        </span>
        <StatusBadge status={status} stage={detail.data?.stage ?? ''} />
        {status === 'queued' ? (
          <Badge variant="secondary" data-testid="build-queue">
            {detail.data?.queue_position != null ? `排队第 ${detail.data.queue_position} 位` : '已入队，等待位次…'}
          </Badge>
        ) : null}
        <Badge variant="outline" className="text-muted-foreground" data-testid="build-stream" data-state={esState}>
          {esState === 'open'
            ? '日志实时连接中'
            : esState === 'connecting'
              ? '日志连接中…'
              : esState === 'reconnecting'
                ? '日志断线，正在重连…'
                : '日志已结束'}
        </Badge>
        <span className="ml-auto text-xs text-muted-foreground">共 {events.length} 行 / 库里 {detail.data?.event_count ?? '?'} 行</span>
      </div>

      <StageBar current={detail.data?.stage ?? ''} status={status} seen={new Set(events.map((e) => e.stage))} />

      {latest?.progress ? <ProgressRow stage={latest.stage} what={latest.progress.what} done={latest.progress.done} total={latest.progress.total} bps={latest.progress.bytes_per_sec} /> : null}

      {submitWarnings.length > 0 ? (
        <div className="rounded-md border border-warn/50 bg-warn/10 p-2" data-testid="build-warnings">
          <p className="text-xs font-medium text-warn-foreground">提交时后端有 {submitWarnings.length} 条不拦但有风险的提示</p>
          {submitWarnings.map((w) => (
            <p key={`${w.code}-${w.field}`} className="mt-1 flex items-start gap-1.5 text-xs" data-testid={`build-warning-${w.code}`}>
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0 text-warn-foreground" />
              <span>
                <span className="font-mono text-muted-foreground">[{w.code}]</span> {w.message}
              </span>
            </p>
          ))}
        </div>
      ) : null}

      {gap ? (
        <p className="text-xs text-muted-foreground" data-testid="build-log-gap">
          {gap}
        </p>
      ) : null}

      {status === 'failed' || status === 'interrupted' ? <ErrorBlock detail={detail.data} /> : null}

      {status === 'succeeded' ? <SucceededBlock detail={detail.data} /> : null}

      <LogView buildId={buildId} logUrl={logUrl} events={events} running={running} />
    </div>
  )
}

function StatusBadge({ status, stage }: { status: string; stage: string }) {
  const text: Record<string, string> = { queued: '排队中', running: '构建中', succeeded: '成功', failed: '失败', interrupted: '被中断' }
  const variant = status === 'succeeded' ? 'secondary' : status === 'failed' || status === 'interrupted' ? 'destructive' : 'outline'
  return (
    <Badge variant={variant} data-testid="build-status">
      {text[status] ?? status}
      {stage ? ` · ${stage}` : ''}
    </Badge>
  )
}

function StageBar({ current, status, seen }: { current: string; status: string; seen: Set<string> }) {
  const idx = PIPELINE.indexOf(current as (typeof PIPELINE)[number])
  const done = status === 'succeeded'
  return (
    <ol className="flex flex-wrap items-center gap-1" data-testid="stage-bar">
      {PIPELINE.map((s, i) => {
        const state = done || (idx >= 0 && i < idx) || (idx < 0 && seen.has(s)) ? 'done' : i === idx ? 'current' : 'todo'
        return (
          <li key={s} data-testid={`stage-step-${s}`} data-state={state} className="flex items-center gap-1">
            <span
              className={
                state === 'current'
                  ? 'rounded bg-primary px-2 py-1 text-xs text-primary-foreground'
                  : state === 'done'
                    ? 'rounded bg-secondary px-2 py-1 text-xs text-secondary-foreground'
                    : 'rounded border border-dashed px-2 py-1 text-xs text-muted-foreground'
              }
            >
              {s}
            </span>
            {i < PIPELINE.length - 1 ? <span className="text-muted-foreground">→</span> : null}
          </li>
        )
      })}
    </ol>
  )
}

function ProgressRow(props: { stage: string; what?: string; done: number; total?: number; bps?: number }) {
  const p = pct(props.done, props.total)
  return (
    <div className="rounded-md border p-2" data-testid="build-progress" data-pct={p ?? ''}>
      <div className="flex items-center justify-between text-xs">
        <span className="font-medium">
          {props.stage}
          {props.what ? ` · ${props.what}` : ''}
        </span>
        <span className="font-mono text-muted-foreground" data-testid="build-progress-text">
          {fmtBytes(props.done)} / {fmtBytes(props.total ?? null)}
          {p != null ? ` （${p}%` : ''}
          {p != null && props.bps ? `，${fmtRate(props.bps)}` : p != null ? '）' : props.bps ? `，${fmtRate(props.bps)}` : ''}
        </span>
      </div>
      <div className="mt-1.5 h-2 overflow-hidden rounded bg-muted">
        <div
          className={p != null ? 'h-full bg-primary transition-[width] duration-300' : 'h-full w-full animate-pulse bg-primary/50'}
          style={p != null ? { width: `${p}%` } : undefined}
          data-testid="build-progress-bar"
          data-pct={p ?? ''}
        />
      </div>
    </div>
  )
}

/**
 * 按 `err_code` 分支的固定说明（只按 code，不按文案关键词匹配 —— 这是 `docs/api.md` 里的约定：
 * 后端改文案不会把前端判错）。
 *
 * 为什么 err_text 里已经有一段结论了、这里还要再说一句：`err_text` 是长报错（多行、要横向滚动），
 * 而用户先看的是红色标题那一行。像 `packages_unresolvable` 这种“不是你的错”的结论，
 * 不放在标题边上就会被人当成“包名写错了”去改一个本来没错的配置（实测发生过）。
 */
const ERR_HINTS: Record<string, string> = {
  packages_unresolvable:
    '这不是你的配置问题，也不是网络问题：官方 snapshots 的 target 与 arch 包索引不是同一次构建，机型默认包依赖的库在旧索引里不存在。重跑不会变好，等两侧索引日期追平后原样重跑（怎么确认见 docs/常见问题.md「官方包索引不一致」）。',
  make_image_failed: 'make image 失败。上面“第一条报错”就是根因，不是下面的 make 记账行。',
  missing_build_tool:
    '构建环境缺一个可执行命令（不是你的配置问题）：ImageBuilder 自己的脚本要调它，机器上没有就直接崩。'
    + '改机型、改「包名」、换网络都不会有用；按下面报错里的「补法」补好环境（本机模式 = 重建镜像，SSH 构建机 = apt 装那条命令）后原样重跑。',
  packages_conflict:
    '这几个包互相冲突（典型：一个第三方归档里同时放了两个都提供同一虚拟包的实现，比如 mihomo-alpha 与 mihomo-meta）。'
    + '它们一起出现在要装的包列表里，apk 无解，重跑不会变好；去那条第三方包的「包名」里只留其中一个（没选中的包仍会留在本地仓库供依赖解析）。',
  toolchain_failed: '下载 ImageBuilder 失败（已自动续传重试过几轮）。多半是官方站或链路抖动，重跑会从断点接着下；'
    + '但如果下面的命令是 mkdir/tar 报 Permission denied 或 No space left，那是缓存目录的路径或磁盘问题，跟网络无关。',
  env_check_failed: '构建环境不合格（体检没过），按上面体检明细里的修法处理。',
  secrets_lost: '服务重启后，排队中的构建拿不回口令（口令有意不落库）。重新提交一次即可。',
}

function ErrorBlock({ detail }: { detail: BuildDetail | null }) {
  const code = detail?.err_code ?? 'unknown'
  const text = detail?.err_text ?? '（后端没给失败详情）'
  const hint = ERR_HINTS[code]
  return (
    <div className="rounded-md border border-destructive/50 bg-destructive/5 p-2" data-testid="build-error">
      <p className="flex items-center gap-1.5 text-xs font-medium text-destructive">
        <AlertOctagon className="size-3.5" />
        构建失败 <span className="font-mono" data-testid="build-err-code">[{code}]</span>
      </p>
      {hint ? (
        <p className="mt-1 text-xs text-destructive/90" data-testid="build-err-hint" data-code={code}>
          {hint}
        </p>
      ) : null}
      {/* 三段式（阶段/命令/第一条报错）就靠换行分段，折行会把它揉成一团，所以用 pre + 横向滚动 */}
      <pre className="mt-1 overflow-x-auto whitespace-pre text-xs" data-testid="build-err-text">
        {text}
      </pre>
    </div>
  )
}

function SucceededBlock({ detail }: { detail: BuildDetail | null }) {
  const s = detail?.summary
  return (
    <div className="rounded-md border border-secondary bg-secondary/30 p-2 text-xs" data-testid="build-succeeded">
      <p className="font-medium">
        构建成功{detail?.summary?.duration_secs != null ? `，用时 ${detail.summary.duration_secs} s` : ''}
        {s?.ib ? ` · ImageBuilder ${s.ib.reused ? '复用缓存' : '本次新下载'}` : ''}
      </p>
      {s?.missing_official_images?.length ? (
        <p className="mt-1 text-muted-foreground" data-testid="build-missing-images">
          官方清单里的 {s.missing_official_images.join('、')} 这次没有产出（ImageBuilder 对该机型本来就不产这类文件），不是构建失败。
        </p>
      ) : null}
      {s?.first_boot_install ? (
        <p className="mt-1 text-warn-foreground" data-testid="build-first-boot">
          第三方包没有烘进固件，改成首次开机安装 —— 也就是构建期没有验证过它装得上。
        </p>
      ) : null}
      <p className="mt-1 text-muted-foreground">产物清单与下载见下方"产物"区域。</p>
    </div>
  )
}

// ------------------------------------------------------------------ 日志

function LogView({ buildId, logUrl, events, running }: { buildId: string; logUrl: string; events: LogEvent[]; running: boolean }) {
  const boxRef = useRef<HTMLDivElement>(null)
  const [follow, setFollow] = useState(true)
  const [downloading, setDownloading] = useState(false)
  const [note, setNote] = useState<string | null>(null)
  const eventsRef = useRef(events)
  eventsRef.current = events

  // 自动滚：只在用户没有往上看的时候跟到底；往上滚就暂停，给一个"回到底部"的按钮
  useEffect(() => {
    const box = boxRef.current
    if (!box || !follow) return
    box.scrollTop = box.scrollHeight
  }, [events, follow])

  function onScroll() {
    const box = boxRef.current
    if (!box) return
    const atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 40
    setFollow(atBottom)
  }

  const download = useCallback(async () => {
    setDownloading(true)
    setNote(null)
    try {
      // 跑完的构建走服务端补发（能拿到断线期间漏掉的行）；跑着的只能导出已收到的部分
      let lines = eventsRef.current
      let partial = running
      if (!running) {
        try {
          const full = parseSseSort(await fetchFullLog(logUrl))
          if (full.length >= lines.length) lines = full
        } catch {
          /* 补发失败就用现有的，别让按钮点了没反应 */
        }
      }
      if (lines.length === 0) {
        setNote('还没有日志可导出')
      } else {
        downloadText(`build-${buildId}${partial ? '-部分' : ''}.log`, `${lines.map(fmtLogLine).join('\n')}\n`)
        setNote(`已导出 ${lines.length} 行${partial ? '（构建还在跑，这是截止当前的部分）' : ''}`)
      }
    } finally {
      setDownloading(false)
    }
  }, [buildId, logUrl, running])

  // 按 stage 分组：stage 变了就插一条分隔标题
  const rows: ({ kind: 'stage'; stage: string } | { kind: 'line'; e: LogEvent })[] = []
  let cur = ''
  for (const e of events) {
    if (e.stage !== cur) {
      cur = e.stage
      rows.push({ kind: 'stage', stage: e.stage })
    }
    rows.push({ kind: 'line', e })
  }

  return (
    <div>
      <div className="mb-1 flex flex-wrap items-center gap-2">
        <p className="text-xs font-medium text-muted-foreground">构建日志</p>
        <Button size="sm" variant={follow ? 'secondary' : 'outline'} onClick={() => setFollow((f) => !f)} data-testid="log-follow">
          {follow ? <Pause /> : <Play />}
          {follow ? '暂停自动滚' : '继续自动滚'}
        </Button>
        {!follow ? (
          <Button size="sm" variant="outline" onClick={() => setFollow(true)} data-testid="log-jump-bottom">
            <ArrowDownToLine />
            回到底部
          </Button>
        ) : null}
        <Button size="sm" variant="outline" onClick={download} disabled={downloading} data-testid="log-download">
          <Download />
          {downloading ? '导出中…' : '下载全文'}
        </Button>
        {note ? (
          <span className="text-xs text-muted-foreground" data-testid="log-download-note">
            {note}
          </span>
        ) : null}
      </div>

      <div
        ref={boxRef}
        onScroll={onScroll}
        data-testid="log-scroll"
        className="h-80 overflow-y-auto rounded-md bg-zinc-950 p-2 font-mono text-[11px] leading-relaxed"
      >
        {rows.length === 0 ? <p className="text-zinc-400">等待第一行日志…</p> : null}
        {rows.map((r, i) =>
          r.kind === 'stage' ? (
            <p key={`s-${r.stage}-${i}`} className="mt-2 border-b border-zinc-800 pb-0.5 text-zinc-500" data-testid={`log-stage-${r.stage}`}>
              ── {r.stage} ──
            </p>
          ) : (
            <p
              key={r.e.seq}
              data-testid="log-line"
              data-seq={r.e.seq}
              data-level={r.e.level}
              data-stage={r.e.stage}
              data-code={logCode(r.e.line) ?? ''}
              className={
                r.e.level === 'error' ? 'text-red-400' : r.e.level === 'warn' ? 'text-amber-300' : 'text-zinc-200'
              }
            >
              <span className="mr-2 text-zinc-600">{String(r.e.seq).padStart(3, '0')}</span>
              {r.e.line}
            </p>
          ),
        )}
      </div>
      <p className="mt-1 text-[11px] text-muted-foreground">
        日志里的口令后端已经统一换成 {SECRET_MASK}（含 URL 里的 user:***@host），前端原样显示。 历史回看时进度行会比现场少 —— 库里只留每 5% 一个拐点，这是设计。
      </p>
    </div>
  )
}

function parseSseSort(list: LogEvent[]): LogEvent[] {
  return [...list].sort((a, b) => a.seq - b.seq)
}
