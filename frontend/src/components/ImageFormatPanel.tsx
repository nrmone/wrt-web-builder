import { useMemo } from 'react'
import { TriangleAlert } from 'lucide-react'

import type { SpecProblem } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { FORMAT_DEFS, formatSummaryList, imageFormatErrors, targetHints } from '@/lib/imageformats'
import { useSpec } from '@/state/spec'

/**
 * 第 6 步：镜像格式。
 *
 * 这一屏改的不是"页面上的说法"，是构建机上 ImageBuilder 的 `.config`：
 * 每个开关对应一个 Kconfig 符号，提交后 pipeline 会把这 10 行整块重写进 `.config`，
 * `make image` 就真的按这里产文件（机制与"为什么不能从命令行传 CONFIG_"见 内部设计记录 04）。
 *
 * 校验规则照抄后端 `spec.rs::check()`（field/code/message 与 lib/imageformats.ts 一致）：
 * 两组各至少选一个。后端永远才是判据，前端只是省一趟往返 + 让用户知道改哪个开关。
 */
export function ImageFormatPanel({ backendIssues = [] }: { backendIssues?: SpecProblem[] }) {
  const { spec, patch } = useSpec()
  const fmts = spec.image_formats

  const errors = useMemo(() => imageFormatErrors(spec), [spec])
  const hints = useMemo(() => targetHints(spec.target, fmts), [spec.target, fmts])

  // 后端打回的镜像格式字段（field 与前端同名，挂到对应分组下面），与 NetworkForm 同一套合并法
  const merged = useMemo(() => {
    const map = new Map<string, SpecProblem>()
    for (const e of errors) map.set(e.field, e)
    for (const e of backendIssues) if (!map.has(e.field)) map.set(e.field, e)
    return map
  }, [errors, backendIssues])

  const set = (field: keyof typeof fmts, v: boolean) => patch({ image_formats: { ...fmts, [field]: v } })

  const group = (g: 'boot' | 'format') => FORMAT_DEFS.filter((d) => d.group === g)

  return (
    <Card data-testid="step-image-formats" data-gate={errors.length > 0 ? 'blocked' : 'ok'}>
      <CardHeader>
        <div className="flex items-start justify-between gap-4">
          <div>
            <CardTitle className="text-base">6. 镜像格式</CardTitle>
            <CardDescription>
              选这次要产出哪些格式的镜像。这些选择会真的改写构建机上的 ImageBuilder 配置（不是摆设）：
              没勾的格式不产出，官方清单里有的条目也会被标成「按你的选择未生成」。
            </CardDescription>
          </div>
          {errors.length > 0 ? (
            <Badge variant="destructive" data-testid="image-format-error-count">
              {errors.length} 处需要修正
            </Badge>
          ) : (
            <Badge variant="secondary" data-testid="image-format-error-count">
              校验通过
            </Badge>
          )}
        </div>
      </CardHeader>

      <CardContent className="space-y-5">
        <FormatGroup
          title="引导镜像（至少选一个）"
          testid="group-boot"
          defs={group('boot')}
          fmts={fmts}
          set={set}
          problem={merged.get('image_formats.boot')}
        />
        <FormatGroup
          title="镜像格式（至少选一个）"
          testid="group-formats"
          defs={group('format')}
          fmts={fmts}
          set={set}
          problem={merged.get('image_formats.rootfs')}
        />

        {hints.map((h, i) => (
          <p key={i} className="flex items-start gap-1.5 text-xs text-warn" data-testid="image-format-hint" data-index={i}>
            <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
            {h}
          </p>
        ))}

        <div className="rounded-md bg-muted/60 p-3" data-testid="image-format-summary">
          <p className="text-xs font-medium text-muted-foreground">本次要产出的格式</p>
          <p className="mt-1 text-xs font-mono">{formatSummaryList(fmts)}</p>
          <p className="mt-1 text-xs text-muted-foreground">
            机型不认的开关不会报错、只是不产出对应文件；最终以构建日志里「镜像格式（本次生效）」那一段为准。
          </p>
        </div>
      </CardContent>
    </Card>
  )
}

function FormatGroup(props: {
  title: string
  testid: string
  defs: typeof FORMAT_DEFS
  fmts: ReturnType<typeof useSpec>['spec']['image_formats']
  set: (field: keyof ReturnType<typeof useSpec>['spec']['image_formats'], v: boolean) => void
  problem?: SpecProblem
}) {
  return (
    <div className="rounded-md border p-3" data-testid={props.testid}>
      <p className="text-sm font-medium">{props.title}</p>
      <div className="mt-2 grid gap-2 sm:grid-cols-2">
        {props.defs.map((d) => (
          <div key={d.field} className="flex items-start justify-between gap-3 rounded-md border border-dashed p-2">
            <div className="min-w-0">
              <Label htmlFor={`fmt-${d.field}`} className="text-sm">
                {d.label}
              </Label>
              <p className="mt-0.5 text-xs text-muted-foreground">{d.hint}</p>
              <p className="mt-0.5 font-mono text-[10px] text-muted-foreground">{d.config}</p>
            </div>
            <Switch
              id={`fmt-${d.field}`}
              checked={props.fmts[d.field]}
              onCheckedChange={(v) => props.set(d.field, v)}
              data-testid={`fmt-${d.field}`}
            />
          </div>
        ))}
      </div>
      {props.problem ? (
        <p className="mt-2 text-xs text-destructive" data-testid={`image-format-error-${props.testid}`} data-code={props.problem.code}>
          [{props.problem.code}] {props.problem.message}
        </p>
      ) : null}
    </div>
  )
}
