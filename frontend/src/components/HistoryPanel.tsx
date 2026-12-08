import { useCallback, useEffect, useState } from 'react'
import { AlertOctagon, ArrowDownToLine, History, Trash2, X } from 'lucide-react'

import type { BuildDetail, BuildListItem, BuildsResponse, ClearPreview, ClearResult } from '@/api/types'
import { api, ApiError } from '@/api/client'
import { BuildWatch } from '@/components/BuildWatch'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { isRunning } from '@/lib/builds'
import { fmtTime } from '@/lib/format'
import { artifactText, clearIbLine, clearPreviewLines, clearResultText, coordText, durationText, ibPurgeText, queueSummary, STATUS_LABEL, thirdpartyCacheText, warningLabel } from '@/lib/history'
import { effectivePartsizeText, formatSummaryList } from '@/lib/imageformats'
import { SOURCE_LABEL, otherSource, type Source } from '@/lib/source'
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
 *
 * 「清除历史」也在这里（卡片右上角）：它删的就是**这一页**的记录，
 * 边界与这张表的边界（`source`）完全重合，所以按钮放在这张表上最不容易误解。
 * 放在设置页的话，用户得先明白"两个源各有一份历史"才敢点。
 */
export function HistoryPanel({
  source,
  openId,
  onOpen,
  liveId,
  onCleared,
}: {
  source: Source
  openId: string | null
  onOpen: (id: string | null) => void
  liveId: string | null
  /** 清除成功后回调：把指向已删构建的 `?build=` 与实时视图一起复位 */
  onCleared: () => void
}) {
  // 历史按源分列：builds 表里两个源的记录同住一张表。不过滤就会在 OpenWrt 页看到一条
  // ImmortalWrt 的构建，点开却被当成这一页的坐标来读（版本号两边一样，看不出区别）。
  // `queue` 是全局的（同一时刻只跑一条），所以队列提示里出现另一源的构建是有意的。
  const list = useApi<BuildsResponse>('/builds', { source, limit: 50 })
  const data = list.data
  const busy = Boolean(data?.queue?.running || (data?.queue?.queued?.length ?? 0) > 0 || data?.builds.some((b) => isRunning(b.status)))
  // **本页**有没有排队/在跑的构建。只有这一种情况才禁掉「清除历史」：
  // 另一页在跑不影响 —— 它用的是另一源的 IB 组合与另一批构建目录，跟要删的东西没有交集。
  // 反过来若本页有在跑的却放行，那次构建会中途报一句与真因毫不相干的错。
  const mineBusy = Boolean(
    data?.queue?.running?.source === source ||
      (data?.queue?.queued ?? []).some((q) => q.source === source) ||
      data?.builds.some((b) => isRunning(b.status)),
  )

  const [clearing, setClearing] = useState(false)
  const [cleared, setCleared] = useState<ClearResult | null>(null)
  // 每开一次确认框 +1，当作对话框组件的 `key`：换了 key 就是换了一个实例，
  // 里面的"上次的数字 / 上次的勾选"自然清零。
  // 为什么不在对话框内部的 effect 里 reset：在 effect 里同步 setState 会多触发一轮渲染，
  // 而且"打开时重置"本来就是**渲染**该表达的事，不是副作用（oxlint 的
  // react/set-state-in-effect 说的就是这一条）。
  const [clearToken, setClearToken] = useState(0)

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

  // 清除成功：关掉框、重拉列表（刚删掉的那几条要立刻消失）、再让上层把
  // 指向已删构建的 `?build=` 与实时视图复位 —— 不复位的话产物区会对着一个
  // 已经不存在的构建 id 一直转圈。
  //
  // `r` 必须存下来：清除结果里有"删了几条、释放多少、有没有没删干净的"，
  // 而"没删干净"这几条**只有**这条提示会说 —— 扔掉它等于把失败咽回去，
  // 用户看到"清除成功"就走了，磁盘上还留着一堆删不掉的东西。
  const onClearDone = useCallback((r: ClearResult) => {
    setCleared(r)
    setClearing(false)
    refresh()
    onCleared()
  }, [refresh, onCleared])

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
          <div className="flex shrink-0 items-center gap-2">
            <Button size="sm" variant="outline" onClick={refresh} data-testid="history-refresh">
              <History />
              刷新
            </Button>
            <Button
              size="sm"
              variant="destructive"
              onClick={() => {
                setClearToken((t) => t + 1)
                setClearing(true)
              }}
              disabled={mineBusy}
              title={mineBusy ? `${SOURCE_LABEL[source]} 这边还有构建在排队或正在跑，等它结束再清除` : `删除 ${SOURCE_LABEL[source]} 这一页的构建历史（另一页不受影响）`}
              data-testid="history-clear"
            >
              <Trash2 />
              清除历史
            </Button>
          </div>
        </div>
      </CardHeader>

      <CardContent className="space-y-3">
        {/* 清除结果：有没删干净的路径时必须让用户看见，别只在控制台里留一行 */}
        {cleared ? (
          <div
            className="flex items-start gap-2 rounded-md border border-dashed p-2 text-xs text-muted-foreground"
            data-testid="history-clear-done"
          >
            <span className="flex-1">{clearResultText(cleared)}</span>
            <button type="button" onClick={() => setCleared(null)} aria-label="关闭提示" data-testid="history-clear-done-close">
              <X className="size-3.5" />
            </button>
          </div>
        ) : null}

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

      <ClearHistoryDialog key={clearToken} source={source} open={clearing} onOpenChange={setClearing} onDone={onClearDone} />
    </Card>
  )
}

/**
 * 「清除历史」的确认框。
 *
 * 打开时先去问后端要一份**预览**（`GET /api/builds/clear-preview`），把真实数字摆出来
 * 再让人点确认。为什么不在前端自己数：要删的东西横跨数据库、本地磁盘、构建机三处，
 * 前端只看得见数据库那一处 —— 自己数出来的"会删 3 个固件"可能磁盘上实际有 300 MB。
 *
 * 工具链缓存那个勾**默认不勾**：删了下次构建要重新下载约 120 MB 的工具链，
 * 慢线可能几十分钟。这个代价得由用户显式点头，不能默认替他做。
 */
function ClearHistoryDialog({
  source,
  open,
  onOpenChange,
  onDone,
}: {
  source: Source
  open: boolean
  onOpenChange: (open: boolean) => void
  onDone: (result: ClearResult) => void
}) {
  // 初始值就是"刚打开"的样子：上层用 `key` 保证每次打开都是一个新实例，
  // 所以这里不需要（也不该）在 effect 里再重置一遍。
  const [preview, setPreview] = useState<ClearPreview | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [ib, setIb] = useState(false)
  const [submitting, setSubmitting] = useState(false)

  // 打开时问一遍预览。这是真正的外部系统同步（发请求），所以放 effect 里是对的；
  // 数字必须现问：上次打开时的早就过期了（中间可能又构建了几次）——
  // 上层每次打开都用 `key` 换一个新实例，新实例挂载时 open 已是 true，照样现问。
  //
  // `!open` 直接返回不是多余的：这个组件**不随对话框开关挂载/卸载**（HistoryPanel
  // 一直渲染着它，open 只是给 Radix Dialog 的可见性），所以"挂载时问一遍"实际上
  // 是"每次页面加载都问一遍"——哪怕用户从没碰过这个按钮。平时这只是一条白打的请求，
  // 但构建机不可达时（ssh 模式对着不应答的对端）它会挂满整个连接超时（默认 60 s），
  // 页面因此一直有未完成的请求 —— e2e 14 的 networkidle 断言就是被这条挂死的。
  useEffect(() => {
    if (!open) return
    let alive = true
    api
      .get<ClearPreview>('/builds/clear-preview', { source })
      .then((v) => alive && setPreview(v))
      .catch((e: unknown) => alive && setError(e instanceof ApiError ? e.message : String(e)))
    return () => {
      alive = false
    }
  }, [open, source])

  async function submit() {
    setSubmitting(true)
    try {
      const r = await api.post<ClearResult>('/builds/clear', undefined, { source, ib: ib ? '1' : '0' })
      onOpenChange(false)
      onDone(r)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : String(e))
    } finally {
      setSubmitting(false)
    }
  }

  const blocked = preview?.blocked ?? false

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onOpenChange(false)}>
      <DialogContent data-testid="history-clear-dialog">
        <DialogHeader>
          <DialogTitle>清除 {SOURCE_LABEL[source]} 的构建历史</DialogTitle>
          <DialogDescription>
            只清 {SOURCE_LABEL[source]} 这一页，{SOURCE_LABEL[otherSource(source)]} 页的历史与缓存一条不动；另一页正在跑的构建也不受影响。
            删掉之后<strong className="font-medium text-foreground">没法恢复</strong>：日志、产物清单、sha256 一起没，复盘不了。
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-2 text-sm">
          {error ? (
            <p className="rounded-md border border-destructive/50 bg-destructive/10 p-2 text-xs text-destructive" data-testid="history-clear-error">
              {error}
            </p>
          ) : null}

          {!preview && !error ? (
            <p className="text-xs text-muted-foreground" data-testid="history-clear-loading">正在统计会删掉什么…</p>
          ) : null}

          {preview ? (
            <>
              <ul className="list-disc space-y-1 pl-5 text-xs" data-testid="history-clear-preview">
                {clearPreviewLines(preview).map((l) => (
                  <li key={l}>{l}</li>
                ))}
              </ul>

              {/* 工具链缓存：默认不勾。勾了下次构建要重下工具链，这个代价让用户自己决定 */}
              <label className="flex items-start gap-2 rounded-md border p-2 text-xs" data-testid="history-clear-ib-row">
                <input
                  type="checkbox"
                  className="mt-0.5 size-3.5 shrink-0 accent-primary"
                  checked={ib}
                  disabled={preview.ib_dirs === 0}
                  onChange={(e) => setIb(e.target.checked)}
                  data-testid="history-clear-ib"
                />
                <span>
                  {clearIbLine(preview)}
                  {ib ? <span className="mt-0.5 block text-muted-foreground">勾了之后下一次构建要重新下载工具链（约 120 MB，慢线可能几十分钟）</span> : null}
                </span>
              </label>

              {blocked ? (
                <p className="rounded-md border border-warn/50 bg-warn/10 p-2 text-xs text-warn-foreground" data-testid="history-clear-blocked">
                  {SOURCE_LABEL[source]} 这边还有构建在排队或正在跑（{preview.blocked_builds.join('、')}），先等它们结束。
                </p>
              ) : null}
            </>
          ) : null}
        </div>

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)} data-testid="history-clear-cancel">
            算了
          </Button>
          <Button
            variant="destructive"
            onClick={submit}
            disabled={!preview || blocked || submitting}
            data-testid="history-clear-confirm"
          >
            {submitting ? '正在清除…' : '确认清除'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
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
          <span className={art.pruned ? 'text-warn-foreground' : ''} data-testid="history-artifacts" data-kept={b.artifacts_kept ? '1' : '0'}>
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
