import { useEffect, useMemo, useRef, useState } from 'react'
import { AlertOctagon, Check, Copy, Download, PackageOpen } from 'lucide-react'

import { ApiError } from '@/api/client'
import type { Artifact, ArtifactKind, BuildDetail } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import {
  artifactView,
  downloadNote,
  fetchArtifact,
  KIND_LABEL,
  saveArtifact,
  shortSha,
  sha256Available,
  sortArtifacts,
  type DownloadOutcome,
} from '@/lib/artifacts'
import { fmtBytes, fmtTime } from '@/lib/format'
import { isRunning } from '@/lib/builds'
import { SOURCE_LABEL, otherSource, type Source } from '@/lib/source'
import { useApi } from '@/lib/useApi'

/**
 * 第 10 步：产物下载。
 *
 * 三条来自 docs/api.md §14 的硬规矩：
 * 1. 下载地址**用后端给的 `artifacts[].url`**，不自己拼 —— 文件名来自官方 sha256sums，多一个字就 404；
 * 2. `origin=official` 必须显式标出来：那是官方原件，里面没有用户加的包和配置，不标就是骗人；
 * 3. "下不了"要分情况说（保留策略清理 / 没产出 / 官方原件没抓到 / 中间文件不开放），
 *    因为这四件事的下一步动作各不相同。
 *
 * 还有两条是从后端实现里读出来的，不做会显示错东西：
 * 4. 构建一开始后端就按官方清单把产物行插成 `present=0`（artifact.rs `seed()`），
 *    所以**跑着的时候不能出表格** —— 否则每行都写着"没有产出"，用户以为构建挂了；
 * 5. `present=0` 且 `kind=other` 是常态（sha256sums、profiles.json、bom.cdx.json 这些中间文件
 *    本来就不在官方发布清单里），不是失败信号，文案要分开写。
 */
/**
 * `source` 是**这一页**的源，不是这条构建的源。两者不一致只有一种来路：
 * 从 `?build=<id>` 链接（收藏、发给别人）进来时落到了另一页。
 * 这里不隐藏也不跳转，只写清楚它是哪一源的构建 ——
 * 产物文件本身照常可下载，藏起来只会让人以为链接坏了。
 */
export function ArtifactPanel({ source, buildId }: { source: Source; buildId: string | null }) {
  const detail = useApi<BuildDetail>(buildId ? `/builds/${buildId}` : '/builds', undefined, Boolean(buildId))
  const d = detail.data
  const running = isRunning(d?.status)

  // 构建还在跑 / 还在排队时轮详情：产物是在「产物」和「回传」两个阶段之后才齐的
  const refresh = detail.refresh
  useEffect(() => {
    if (!running) return
    const t = setInterval(() => refresh(), 4000)
    return () => clearInterval(t)
  }, [running, refresh])

  const crossSource = Boolean(d && d.source && d.source !== source)
  const artifacts = useMemo(() => (d ? sortArtifacts(d.artifacts) : []), [d])
  const downloadable = artifacts.filter((a) => a.present).length

  return (
    <Card data-testid="artifact-panel">
      <CardHeader>
        <div className="flex items-start justify-between gap-4">
          <div>
            <CardTitle className="text-base">10. 产物下载</CardTitle>
            {crossSource ? (
              <p className="text-xs text-[var(--warn)]" data-testid="artifact-cross-source">
                这条构建属于 {SOURCE_LABEL[otherSource(source)]}，不是本页的 {SOURCE_LABEL[source]} —— 多半是从收藏的
                ?build= 链接进来的。文件与下载链接照常可用。
              </p>
            ) : null}
            <CardDescription>
              下载完请自己对一下：<span className="font-mono">sha256sum 文件名</span> 应与下面这列一致。
              日常升级用 sysupgrade，救砖才用 factory / initramfs。
            </CardDescription>
          </div>
          {/* 只有"这条请求已经回来、而且确实是当前选中的那条"才显示构建号。
              不这样做会怎样：从历史里点另一条时，新详情还在路上，标题上仍写着上一条的 id ——
              用户以为下面那列文件是刚点的那条，实际是上一条的。P4 用打包产物回归时就是这么撞上的：
              对端慢、详情请求在飞，产物区顶上的 id 停在正在跑的那条，行内按钮数量也跟着错。 */}
          {d && d.id === buildId ? (
            <div className="flex flex-col items-end gap-1">
              <span className="font-mono text-xs text-muted-foreground" data-testid="artifact-build-id">
                {d.id}
              </span>
              <span className="text-xs text-muted-foreground" data-testid="artifact-coordinate">
                {d.version}/{d.target}/{d.subtarget}/{d.profile_key} · {fmtTime(d.created_at)}
              </span>
            </div>
          ) : null}
        </div>
      </CardHeader>

      <CardContent>
        {!buildId ? (
          <Empty text="还没有可下载的构建 —— 上面提交一次，或在「构建历史」里选一条。" />
        ) : detail.loading ? (
          <p className="text-sm text-muted-foreground">读取产物清单…</p>
        ) : detail.error ? (
          <p className="text-sm text-destructive" data-testid="artifact-error">
            读不到这条构建：{detail.error.message}
          </p>
        ) : !d ? (
          <Empty text="这条构建没有内容。" />
        ) : running ? (
          <Empty text={`构建还没结束（当前阶段：${d.stage || '排队中'}）。产物要在「产物」和「回传」两个阶段跑完后才列出来，这一页每 4 秒自动刷新。`} />
        ) : d.artifacts.length === 0 ? (
          <Empty text="这条构建没有产物记录（官方清单没读到，或构建在体检/工具链阶段就停了）。" />
        ) : (
          <>
            <p className="mb-2 text-xs text-muted-foreground" data-testid="artifact-count">
              共 {d.artifacts.length} 条记录，其中 {downloadable} 条可下载
              {sha256Available() ? ' · 本页会在下载后自己重算一遍 sha256 对账' : ' · 本页算不了 sha256（需要 HTTPS 或 localhost），请本地 sha256sum 对账'}
            </p>
            <ArtifactTable artifacts={artifacts} kept={d.artifacts_kept} status={d.status} />
          </>
        )}
      </CardContent>
    </Card>
  )
}

function Empty({ text }: { text: string }) {
  return (
    <div className="flex items-center gap-2 rounded-md border border-dashed p-4 text-sm text-muted-foreground" data-testid="artifact-empty">
      <PackageOpen className="size-4 shrink-0" />
      {text}
    </div>
  )
}

function ArtifactTable({ artifacts, kept, status }: { artifacts: Artifact[]; kept: boolean; status: string }) {
  return (
    <div className="space-y-2">
      {!kept ? (
        <p className="rounded-md border border-warn/50 bg-warn/10 p-2 text-xs text-warn" data-testid="artifact-pruned">
          这条构建的产物文件已按保留策略删掉（只保留最近若干次构建的文件）。清单、日志和 sha256 都还在，要文件请重新构建。
        </p>
      ) : null}
      {status === 'failed' || status === 'interrupted' ? (
        <p className="text-xs text-muted-foreground" data-testid="artifact-status-note">
          这条构建没有正常结束，下面列出的是它中断之前记录到的产物情况；下不了的原因在各行里。
        </p>
      ) : null}

      <div className="overflow-x-auto">
        <table className="w-full border-collapse text-sm">
          <thead>
            <tr className="border-b text-left text-xs text-muted-foreground">
              <th className="py-2 pr-3 font-medium">文件</th>
              <th className="py-2 pr-3 font-medium">类型</th>
              <th className="py-2 pr-3 font-medium">文件系统</th>
              <th className="py-2 pr-3 font-medium">大小</th>
              <th className="py-2 pr-3 font-medium">sha256</th>
              <th className="py-2 font-medium">下载</th>
            </tr>
          </thead>
          <tbody>
            {artifacts.map((a) => (
              // key 带上 present / kept：这两种事实一变，行里的“已下载 / 下载失败”就是旧信息，
              // 重挂一次自然清掉，比在组件里写 effect 重置更省
              <ArtifactRow key={`${a.name}-${a.present ? 1 : 0}-${kept ? 1 : 0}`} a={a} kept={kept} />
            ))}
          </tbody>
        </table>
      </div>
    </div>
  )
}

type RowState = { phase: 'idle' } | { phase: 'saving' } | { phase: 'saved'; note: string; bad: boolean } | { phase: 'error'; message: string }

function ArtifactRow({ a, kept }: { a: Artifact; kept: boolean }) {
  const view = artifactView(a, kept)
  const [copied, setCopied] = useState(false)
  const [state, setState] = useState<RowState>({ phase: 'idle' })
  const lock = useRef(false)

  async function copy() {
    if (!a.sha256) return
    try {
      await navigator.clipboard.writeText(a.sha256)
    } catch {
      // 无头浏览器 / 非安全上下文里 clipboard 可能被拒，退回到选中文本
      const ta = document.createElement('textarea')
      ta.value = a.sha256
      document.body.append(ta)
      ta.select()
      document.execCommand('copy')
      ta.remove()
    }
    setCopied(true)
  }

  async function download() {
    if (lock.current) return
    lock.current = true
    setState({ phase: 'saving' })
    try {
      const outcome: DownloadOutcome = await fetchArtifact(a)
      saveArtifact(outcome)
      const n = downloadNote(outcome, a.sha256)
      setState({ phase: 'saved', note: n.text, bad: n.bad })
    } catch (err) {
      const e = err as ApiError
      setState({ phase: 'error', message: `${e.status ? `HTTP ${e.status} ` : ''}[${e.code}] ${e.message}` })
    } finally {
      lock.current = false
    }
  }

  return (
    <tr
      className="border-b align-top last:border-0"
      data-testid="artifact-row"
      data-kind={a.kind}
      data-origin={a.origin}
      data-present={a.present ? '1' : '0'}
      data-name={a.name}
    >
      <td className="max-w-[22rem] py-2 pr-3">
        <span className="font-mono text-xs break-all">{a.name}</span>
        {view.official ? (
          <Badge variant="secondary" className="ml-2" data-testid="artifact-official">
            官方原件
          </Badge>
        ) : null}
        {view.note ? (
          <p className="mt-1 text-xs text-muted-foreground" data-testid="artifact-note">
            {view.note}
          </p>
        ) : null}
      </td>
      <td className="py-2 pr-3 text-xs">{KIND_LABEL[a.kind as ArtifactKind] ?? a.kind}</td>
      <td className="py-2 pr-3 font-mono text-xs text-muted-foreground">{a.filesystem || '—'}</td>
      <td className="py-2 pr-3 font-mono text-xs">{fmtBytes(a.size)}</td>
      <td className="py-2 pr-3">
        <span className="font-mono text-xs" data-testid="artifact-sha" data-sha256={a.sha256 || ''}>
          {shortSha(a.sha256)}
        </span>
        {a.sha256 ? (
          <Button size="sm" variant="ghost" className="ml-1 h-6 px-1.5" onClick={copy} data-testid="artifact-copy" aria-label={`复制 ${a.name} 的 sha256`}>
            {copied ? <Check className="size-3.5 text-primary" /> : <Copy className="size-3.5" />}
          </Button>
        ) : null}
        {copied ? (
          <span className="ml-1 text-xs text-primary" data-testid="artifact-copied">
            已复制
          </span>
        ) : null}
      </td>
      <td className="py-2">
        {view.canDownload ? (
          <Button size="sm" onClick={download} disabled={state.phase === 'saving'} data-testid="artifact-download" data-name={a.name}>
            <Download />
            {state.phase === 'saving' ? '下载中…' : '下载'}
          </Button>
        ) : (
          <Button size="sm" variant="outline" disabled data-testid="artifact-download-disabled" data-name={a.name}>
            <Download />
            不可下载
          </Button>
        )}
        {state.phase === 'saved' ? (
          <p
            className={state.bad ? 'mt-1 text-xs text-destructive' : 'mt-1 text-xs text-muted-foreground'}
            data-testid="artifact-download-note"
            data-sha-state={state.bad ? 'mismatch' : 'ok'}
          >
            {state.note}
          </p>
        ) : null}
        {state.phase === 'error' ? (
          <p className="mt-1 flex items-start gap-1 text-xs text-destructive" data-testid="artifact-download-error">
            <AlertOctagon className="mt-0.5 size-3.5 shrink-0" />
            <span>{state.message}</span>
          </p>
        ) : null}
      </td>
    </tr>
  )
}
