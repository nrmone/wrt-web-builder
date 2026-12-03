import { useMemo, useRef, useState } from 'react'
import { Eraser, Rocket } from 'lucide-react'

import { api, ApiError } from '@/api/client'
import type { BuildCreated, SpecProblem } from '@/api/types'
import { BuildWatch } from '@/components/BuildWatch'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { fmtTime } from '@/lib/format'
import { formatSummaryList, imageFormatErrors, partsizeSummary } from '@/lib/imageformats'
import { networkErrors, SECRET_MASK } from '@/lib/network'
import { packageRuleErrors } from '@/lib/packages'
import { SOURCE_LABEL, type Source } from '@/lib/source'
import { validateThirdParty } from '@/lib/thirdparty'
import { useSpec } from '@/state/spec'

/**
 * 第 9 步：提交构建。
 *
 * 这里只管“能不能提交”与“提交得对不对”：提交前摘要、前端校验、后端打回的 field/code、
 * 连点保护。进度、阶段、SSE 日志、错误块、日志导出都在 `BuildWatch`（第 11 步的历史详情要用同一份）。
 *
 * `source` 进 body 而不是 query：后端把 body 里的 source 直接写进 builds 行。
 * 用 query 就会出现「URL 写 openwrt、body 里的坐标是 ImmortalWrt 的」这种自相矛盾的请求，
 * 现象是构建成功了、产物却是另一个源的固件。
 */
export function BuildPanel({
  source,
  onBackendIssues,
  onCreated,
}: {
  source: Source
  onBackendIssues: (p: SpecProblem[]) => void
  onCreated?: (id: string) => void
}) {
  const { spec } = useSpec()

  const deviceReady = Boolean(spec.version && spec.target && spec.subtarget && spec.profile_key)
  const problems = useMemo<SpecProblem[]>(
    () => [
      ...networkErrors(spec),
      ...packageRuleErrors(spec.packages),
      ...validateThirdParty(spec.thirdparty, spec.version).errors,
      ...imageFormatErrors(spec),
    ],
    [spec],
  )

  const [created, setCreated] = useState<BuildCreated | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [submitError, setSubmitError] = useState<string | null>(null)
  /** 连点保护：`submitting` 要等重渲染才生效，同一拨快速连点靠 ref 拦（一次误点 = 两条十几分钟的构建） */
  const submitLock = useRef(false)

  const gateOk = deviceReady && problems.length === 0

  async function submit() {
    if (!gateOk || submitLock.current) return
    submitLock.current = true
    setSubmitting(true)
    setSubmitError(null)
    setCreated(null)
    try {
      const res = await api.post<BuildCreated>('/builds', { ...spec, source })
      setCreated(res)
      onCreated?.(res.id) // 第 10 步的产物列表跟着这条构建走
      onBackendIssues([])
    } catch (err) {
      const e = err as ApiError
      const detail = e.detail as { errors?: SpecProblem[]; warnings?: SpecProblem[] } | undefined
      const errs = detail?.errors ?? []
      onBackendIssues(errs) // thirdparty[N].url / packages / 网络字段各自回挂到对应卡片
      setSubmitError(errs.length > 0 ? `后端拒绝提交（${errs.length} 处）：${errs[0]?.message ?? ''}` : `${e.code ?? 'unknown'}：${e.message ?? String(err)}`)
    } finally {
      submitLock.current = false
      setSubmitting(false)
    }
  }

  return (
    <Card data-testid="build-panel">
      <CardHeader>
        <div className="flex items-start justify-between gap-4">
          <div>
            <CardTitle className="text-base">9. 提交构建</CardTitle>
            <CardDescription>
              这条构建从 {SOURCE_LABEL[source]} 取工具链与包。队列是全局串行的（两个 make image 共用一份 ImageBuilder
              会互相污染），所以另一页提交的构建也会让这里排队；提交后可以关掉页面，回来在"构建历史"里接着看。
            </CardDescription>
          </div>
          <Button onClick={submit} disabled={!gateOk || submitting} data-testid="build-submit">
            <Rocket />
            {submitting ? '提交中…' : '开始构建'}
          </Button>
        </div>
      </CardHeader>

      <CardContent className="space-y-4">
        <PreSubmitSummary source={source} />
        <DraftLine />

        {!gateOk ? (
          <p className="text-xs text-destructive" data-testid="build-gate">
            {!deviceReady
              ? '先把机型选完（版本 / Target / 子目标 / 机型），再提交。'
              : `配置里还有 ${problems.length} 处要改，见下面各卡片标出的位置。`}
          </p>
        ) : (
          <p className="text-xs text-muted-foreground" data-testid="build-gate">
            配置校验通过，可以提交。
          </p>
        )}

        {problems.length > 0 ? (
          <ul className="space-y-1 rounded-md border border-destructive/40 bg-destructive/5 p-2 text-xs" data-testid="build-problems">
            {problems.map((p, i) => (
              <li key={`${p.field}-${p.code}-${i}`} data-testid={`build-problem-${p.code}`}>
                <span className="font-mono text-muted-foreground">[{p.code}] {p.field}</span> {p.message}
              </li>
            ))}
          </ul>
        ) : null}

        {submitError ? (
          <p className="text-xs text-destructive" data-testid="build-submit-error">
            {submitError}
          </p>
        ) : null}

        {created ? <BuildWatch buildId={created.id} submitWarnings={created.warnings} /> : null}
      </CardContent>
    </Card>
  )
}

// ------------------------------------------------------------------ 本地草稿

/**
 * 草稿状态与“清草稿”。
 *
 * 为什么要把“口令不存”写在脸上：用户刷新后发现口令没了，第一反应是“这工具靠不住”。
 * 先把规则说清（与后端不落库同一道理 + 存进浏览器等于把后端刚清掉的东西又摆回更容易读的地方），
 * 他就知道要重填是设计而不是 bug。
 */
function DraftLine() {
  const { draftSavedAt, clearDraftLocal } = useSpec()
  return (
    <div className="flex flex-wrap items-center gap-2 rounded-md border border-dashed p-2 text-xs text-muted-foreground" data-testid="draft-line">
      <span data-testid="draft-note">
        {draftSavedAt
          ? `表单已自动存在这台电脑的浏览器里（上次保存 ${fmtTime(draftSavedAt)}），刷新不丢。两类口令不存草稿（跟后端不落库同一个道理），刷新后需要重填。`
          : '还没有草稿：只有填了口令以外的东西才存（草稿不存口令）。'}
      </span>
      <Button size="sm" variant="outline" className="ml-auto" onClick={clearDraftLocal} data-testid="draft-clear">
        <Eraser />
        清空草稿与表单
      </Button>
    </div>
  )
}

// ------------------------------------------------------------------ 提交前摘要

function PreSubmitSummary({ source }: { source: Source }) {
  const { spec } = useSpec()
  const rows: [string, string][] = [
    // 下载源放第一行：两页表单几乎一样，出问题时第一个要确认的就是"这次是谁的固件"
    ['下载源', SOURCE_LABEL[source]],
    ['机型', `${spec.version}/${spec.target}/${spec.subtarget}/${spec.profile_key}`],
    ['可选包', spec.packages.length > 0 ? `${spec.packages.length} 个：${spec.packages.join(' ')}` : '无'],
    ['第三方包', spec.thirdparty.filter((t) => t.url.trim()).length > 0 ? `${spec.thirdparty.filter((t) => t.url.trim()).length} 条` : '无'],
    ['上网方式', spec.pppoe.enabled ? `PPPoE（账号 ${spec.pppoe.username || '未填'}）` : 'DHCP'],
    ['LAN / 主机名', `${spec.lan_ip} / ${spec.hostname || '（默认）'}`],
    ['root 口令', spec.root_password ? `已填（${SECRET_MASK}）` : '未设置'],
    ['保留 IPv6', spec.ipv6 ? '保留' : '关闭（彻底禁用）'],
    ['镜像格式', formatSummaryList(spec.image_formats, spec.target)],
    ['根分区大小', partsizeSummary(spec.image_formats)],
  ]
  return (
    <div className="rounded-md bg-muted/60 p-3" data-testid="build-summary">
      <p className="text-xs font-medium text-muted-foreground">提交内容（口令一律显示为 {SECRET_MASK}，不会写进日志和数据库）</p>
      <dl className="mt-2 grid gap-x-6 gap-y-1 text-xs sm:grid-cols-2">
        {rows.map(([k, v]) => (
          <div key={k} className="flex gap-2">
            <dt className="w-24 shrink-0 text-muted-foreground">{k}</dt>
            <dd className="font-mono break-all">{v}</dd>
          </div>
        ))}
      </dl>
    </div>
  )
}
