import { useEffect } from 'react'
import { AlertOctagon, ArrowDownToLine, History } from 'lucide-react'

import type { BuildDetail, BuildListItem, BuildsResponse } from '@/api/types'
import { BuildWatch } from '@/components/BuildWatch'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { isRunning } from '@/lib/builds'
import { fmtTime } from '@/lib/format'
import { artifactText, coordText, durationText, ibPurgeText, queueSummary, STATUS_LABEL, thirdpartyCacheText, warningLabel } from '@/lib/history'
import { effectivePartsizeText, formatSummaryList } from '@/lib/imageformats'
import { SOURCE_LABEL, type Source } from '@/lib/source'
import { SECRET_MASK } from '@/lib/network'
import { useApi } from '@/lib/useApi'

/**
 * 第 11 步：构建历史。
 *
 * 存在的理由：提交之后关掉页面是正常用法（一次构建几十秒到十几分钟），回来必须能接着看。
 * 三条不能含糊的地方：
 * 1. 队列位次读 `queue_position`（后端现算、不写回），页头那句读 `queue.running` / `queue.queued`
 *    同一份快照 —— 自己扫列表数会把"位次变了"显示成 bug；
 * 2. `artifacts_kept=false` 必须写"产物已清理"：记录、日志、sha256 都还在，只有文件没了；
 * 3. 日志回放复用 `BuildWatch`（第 9 步那套 SSE + 阶段条 + 错误块），不另写一套回放。
 *    两套实现的结果一定是：实时那套修过的坑（代理判死、排队即 done、补发重叠）回放到那一套里没有。
 */
export function HistoryPanel({
  source,
  openId,
  onOpen,
  liveId,
}: {
  source: Source
  openId: string | null
  onOpen: (id: string | null) => void
  liveId: string | null
}) {
  // 历史按源分列：builds 表里两个源的记录同住一张表。不过滤就会在 OpenWrt 页看到一条
  // ImmortalWrt 的构建，点开却被当成这一页的坐标来读（版本号两边一样，看不出区别）。
  // `queue` 是全局的（同一时刻只跑一条），所以队列提示里出现另一源的构建是有意的。
  const list = useApi<BuildsResponse>('/builds', { source, limit: 50 })
  const data = list.data
  const busy = Boolean(data?.queue?.running || (data?.queue?.queued?.length ?? 0) > 0 || data?.builds.some((b) => isRunning(b.status)))

  // 队列里还有东西就 4 s 刷一次；空队列不刷（历史是稳定数据）
  const refresh = list.refresh
  useEffect(() => {
    if (!busy) return
    const t = setInterval(() => refresh(), 4000)
    return () => clearInterval(t)
  }, [busy, refresh])

  // 刚提交完（liveId 换了）必须马上重拉一次：否则新构建包不会出现在这张表里，
  // 而 `busy` 是从上一轮数据算出来的 —— 上一轮队列是空的，就没人去刷它
  useEffect(() => {
    if (liveId) refresh()
  }, [liveId, refresh])

  return (
    <Card data-testid="history-panel">
      <CardHeader>
        <div className="flex items-start justify-between gap-4">
          <div>
            <CardTitle className="text-base">11. 构建历史</CardTitle>
            <CardDescription>
              {SOURCE_LABEL[source]} 这边最近 {data?.count ?? '—'} 条。点开一条可以看它的阶段、错误详情和完整日志；产物与下载切到上面第 10 步。
              {busy ? '（队列里有东西，每 4 秒自动刷一次）' : ''}
            </CardDescription>
          </div>
          <Button size="sm" variant="outline" onClick={refresh} data-testid="history-refresh">
            <History />
            刷新
          </Button>
        </div>
      </CardHeader>

      <CardContent className="space-y-3">
        <Badge variant="outline" className="text-muted-foreground" data-testid="history-queue">
          {queueSummary(data?.queue)}
        </Badge>

        {list.loading ? <p className="text-sm text-muted-foreground">读取构建历史…</p> : null}
        {list.error ? <p className="text-sm text-destructive" data-testid="history-error">读不到历史：{list.error.message}</p> : null}
        {data && data.builds.length === 0 ? <p className="text-sm text-muted-foreground">还没有构建记录。</p> : null}

        {data && data.builds.length > 0 ? (
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-sm">
              <thead>
                <tr className="border-b text-left text-xs text-muted-foreground">
                  <th className="py-2 pr-3 font-medium">状态</th>
                  <th className="py-2 pr-3 font-medium">构建</th>
                  <th className="py-2 pr-3 font-medium">机型</th>
                  <th className="py-2 pr-3 font-medium">耗时</th>
                  <th className="py-2 pr-3 font-medium">产物</th>
                  <th className="py-2 font-medium">备注</th>
                </tr>
              </thead>
              <tbody>
                {data.builds.map((b) => (
                  <HistoryRow key={b.id} b={b} open={b.id === openId} live={b.id === liveId} onOpen={onOpen} />
                ))}
              </tbody>
            </table>
          </div>
        ) : null}

        {/* ?build= 指到一条不在最近 50 条里的构建：说清"没读到"而不是显示空表 */}
        {data && openId && !data.builds.some((b) => b.id === openId) ? (
          <p className="rounded-md border border-dashed p-2 text-xs text-muted-foreground" data-testid="history-not-in-list">
            当前指向的构建 <span className="font-mono">{openId}</span> 不在最近 {data.count} 条里（太旧或不存在）。产物区仍会按后端回答处理。
          </p>
        ) : null}

        {/* 表格下面放完整回放：把 SSE 组件塞进表格单元格会把表格挤烂。
            key={openId} 是必须的：换一条历史时组件位置没变，React 会复用同一个实例，
            于是新详情还在飞、日志流还没接上，屏幕上仍是**上一条**的日志行（实测 313 行的那条
            一瞬间显示的是上一条刚跑完的 357 行）。不 remount 就会让用户把上一条的日志当成这条的。 */}
        {openId ? <HistoryWatch key={openId} buildId={openId} live={openId === liveId} /> : null}
      </CardContent>
    </Card>
  )
}

function HistoryRow({ b, open, live, onOpen }: { b: BuildListItem; open: boolean; live: boolean; onOpen: (id: string | null) => void }) {
  const art = artifactText(b.artifacts_kept, b.artifact_count)
  const statusText = `${STATUS_LABEL[b.status] ?? b.status}${b.status === 'running' && b.stage ? ` · ${b.stage}` : ''}`
  return (
    <>
      <tr className={open ? 'border-b bg-secondary/40 align-top' : 'border-b align-top'} data-testid="history-row" data-id={b.id} data-status={b.status}>
        <td className="py-2 pr-3">
          <Badge variant={b.status === 'succeeded' ? 'secondary' : b.status === 'failed' || b.status === 'interrupted' ? 'destructive' : 'outline'} data-testid="history-status">
            {statusText}
          </Badge>
          {live ? (
            <Badge variant="outline" className="ml-1" data-testid="history-live-badge">
              第 9 步正在实时看
            </Badge>
          ) : null}
          {b.status === 'queued' ? (
            <span className="ml-1 text-xs text-muted-foreground" data-testid="history-queue-pos">
              {/* 现算名次：同一条前后两次问可能变，这是设计（docs/api.md §12） */}
              {b.queue_position != null ? `排队第 ${b.queue_position} 位` : '排队中（位次待算）'}
            </span>
          ) : null}
        </td>
        <td className="py-2 pr-3">
          <Button size="sm" variant={open ? 'secondary' : 'ghost'} className="h-6 px-1.5 font-mono text-xs" onClick={() => onOpen(open ? null : b.id)} data-testid="history-open" data-id={b.id}>
            {b.id}
          </Button>
          <span className="ml-1 text-xs text-muted-foreground">{fmtTime(b.created_at)}</span>
        </td>
        <td className="py-2 pr-3 font-mono text-xs text-muted-foreground">{coordText(b)}</td>
        <td className="py-2 pr-3 font-mono text-xs">{durationText(b.duration_secs)}</td>
        <td className="py-2 pr-3 text-xs">
          <span className={art.pruned ? 'text-warn' : ''} data-testid="history-artifacts" data-kept={b.artifacts_kept ? '1' : '0'}>
            {art.text}
          </span>
        </td>
        <td className="py-2 text-xs">
          {b.err_code ? (
            <span className="flex items-start gap-1 text-destructive" data-testid="history-error-code">
              <AlertOctagon className="mt-0.5 size-3.5 shrink-0" />
              <span className="font-mono">[{b.err_code}]</span>
            </span>
          ) : null}
          {b.first_boot_install ? <Badge variant="secondary" className="mt-1" data-testid="history-first-boot">首次开机装包</Badge> : null}
          {b.warning_codes?.length ? (
            <span className="mt-1 flex flex-wrap gap-1" data-testid="history-warnings">
              {b.warning_codes.map((w) => (
                <Badge key={w.code} variant="outline" className="text-[10px]" title={warningLabel(w.code)} data-testid={`history-warning-${w.code}`} data-level={w.level}>
                  {w.code}
                </Badge>
              ))}
            </span>
          ) : null}
        </td>
      </tr>
      {open ? (
        <tr>
          <td colSpan={6} className="border-b bg-muted/30 p-0">
            <DetailSummary id={b.id} row={b} />
          </td>
        </tr>
      ) : null}
    </>
  )
}

/** 列表行下面的摘要（BuildWatch 不放这里：表格套 SSE 组件会把表格挤烂，放表格下面） */
function DetailSummary({ id, row }: { id: string; row: BuildListItem }) {
  const detail = useApi<BuildDetail>(`/builds/${id}`)
  const d = detail.data
  const flags = d?.secret_flags
  return (
    <div className="space-y-2 p-3" data-testid="history-detail">
      <dl className="grid gap-x-6 gap-y-1 text-xs sm:grid-cols-2" data-testid="history-detail-fields">
        <Row k="坐标" v={coordText(row)} mono />
        <Row k="提交 / 开始 / 结束" v={`${fmtTime(row.created_at)} / ${fmtTime(row.started_at)} / ${fmtTime(row.finished_at)}`} />
        <Row k="可选包" v={d?.spec?.packages?.length ? `${d.spec.packages.length} 个：${d.spec.packages.join(' ')}` : '无'} />
        <Row k="第三方包" v={d?.spec?.thirdparty?.length ? `${d.spec.thirdparty.length} 条` : '无'} />
        {/* 下载缓存：回答“那次为什么儿秒就过了 / 是不是重下的”。不勾开关时后端不比对上游内容，
            所以这一行只说“用没用缓存”，内容对不对要看日志里的 sha256 与缓存时间 */}
        <Row k="第三方包下载" v={thirdpartyCacheText(d?.summary, d?.spec?.thirdparty?.length ?? 0)} />
        <Row k="IB 缓存清理" v={ibPurgeText(d?.summary)} />
        <Row k="manifest 包数" v={d?.summary?.manifest_packages ?? '—'} mono />
        <Row k="ImageBuilder" v={d?.summary?.ib ? `${d.summary.ib.key}${d.summary.ib.reused ? '（复用缓存）' : '（本次新下载）'}` : '—'} />
        {/* 第 7 步：那次构建**回读 .config 后真正生效**的格式，不是页面上当时勾了什么。
            老构建（功能上线前）没有这个字段 → 显示 —，不猜 */}
        <Row
          k="镜像格式"
          v={d?.summary?.image_formats ? formatSummaryList(d.summary.image_formats, d.target) : '—（该构建没有记录）'}
        />
        {/* 根分区大小同样按**回读 `.config` 后**的生效值显示：页面上填过什么并不等于当时生效什么 */}
        <Row k="根分区大小" v={effectivePartsizeText(d?.summary?.image_formats)} />
        <Row
          k="口令"
          v={
            flags
              ? [
                  flags.root_password ? `root ${SECRET_MASK}（已设置，不保存）` : 'root 未设置',
                  flags.pppoe_password ? `PPPoE ${SECRET_MASK}` : 'PPPoE 无口令',
                ].join(' · ')
              : '—'
          }
        />
        <Row k="产物" v={artifactText(row.artifacts_kept, row.artifact_count).text} />
      </dl>
      {/* 镜像格式对产物清单的两次改写：官方条目被关掉的、官方清单外补出来的。
          历史里要能回答「那次到底产了什么」，不然过两周只剩一串文件名没法解释 */}
      {d?.summary?.disabled_official_images?.length ? (
        <p className="text-xs text-muted-foreground" data-testid="history-disabled-formats">
          按那次选择未生成：{d.summary.disabled_official_images.map((x) => x.name).join('、')}
        </p>
      ) : null}
      {d?.summary?.extra_image_artifacts?.length ? (
        <p className="text-xs text-muted-foreground" data-testid="history-extra-artifacts">
          官方清单没有、按那次选的格式生成：{d.summary.extra_image_artifacts.join('、')}
        </p>
      ) : null}
      <p className="text-xs text-muted-foreground" data-testid="history-secret-note">
        口令不能从历史回填：后端只把它留在进程内存里（构建结束就删），库里那三份恒为空，所以重新构建要重填。
      </p>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          size="sm"
          variant="outline"
          data-testid="history-jump-artifacts"
          onClick={() => document.querySelector('[data-testid="artifact-panel"]')?.scrollIntoView({ behavior: 'smooth', block: 'start' })}
        >
          <ArrowDownToLine />
          到上面第 10 步下载这条的产物
        </Button>
        {row.err_code ? (
          <p className="text-xs text-destructive" data-testid="history-detail-err">
            [{row.err_code}] {String(row.err_text ?? '').slice(0, 200)}
          </p>
        ) : null}
      </div>
    </div>
  )
}

function Row({ k, v, mono }: { k: string; v: unknown; mono?: boolean }) {
  return (
    <div className="flex gap-2">
      <dt className="w-28 shrink-0 text-muted-foreground">{k}</dt>
      <dd className={mono ? 'font-mono break-all' : 'break-all'}>{String(v)}</dd>
    </div>
  )
}

/** 表格下面的完整回放：阶段条 + 错误块 + 日志（和刚提交时看到的是同一套组件） */
function HistoryWatch({ buildId, live }: { buildId: string; live: boolean }) {
  return (
    <div className="rounded-md border p-3" data-testid="history-watch">
      {live ? (
        // 刚提交那条已经在第 9 步实时看着：同一条构建挂两条 SSE 没有意义，还会把日志计数刷成两倍
        <p className="text-xs text-muted-foreground" data-testid="history-live-note">
          这条正在上面第 9 步的实时视图里看（同一个构建只挂一条日志流）。
        </p>
      ) : (
        <BuildWatch buildId={buildId} />
      )}
    </div>
  )
}
