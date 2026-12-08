import { useMemo, useState } from 'react'
import { TriangleAlert } from 'lucide-react'

import type { ImageFormatsSpec, SpecProblem } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import {
  FORMAT_DEFS,
  PARTSIZE,
  PARTSIZE_CONSUMERS,
  bootEffect,
  bootEffectLabel,
  bootGroupTitle,
  deviceFsAttr,
  deviceRootFs,
  formatSummaryList,
  imageFormatErrors,
  partsizeApplicable,
  partsizeSummary,
  targetHints,
} from '@/lib/imageformats'
import { useDeviceDetail } from '@/state/device'
import { useSpec } from '@/state/spec'

/**
 * 第 7 步：镜像格式。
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

  // 机型官方产物清单（`/api/device` 的 images[]）就在 DeviceDetailProvider 里拉，这里直接取：
  // “本机型到底出不出 squashfs / ext4”只有这份官方清单能回答，按 target 猜会把 Rockchip、
  // 树莓派、loongarch64 讲反。
  const { ready, device } = useDeviceDetail()
  const devFs = useMemo(() => deviceRootFs(ready ? device.data?.images : undefined), [ready, device.data])

  const errors = useMemo(() => imageFormatErrors(spec), [spec])
  const hints = useMemo(() => targetHints(spec.target, fmts, devFs), [spec.target, fmts, devFs])

  // 后端打回的镜像格式字段（field 与前端同名，挂到对应分组下面），与 NetworkForm 同一套合并法
  const merged = useMemo(() => {
    const map = new Map<string, SpecProblem>()
    for (const e of errors) map.set(e.field, e)
    for (const e of backendIssues) if (!map.has(e.field)) map.set(e.field, e)
    return map
  }, [errors, backendIssues])

  const set = (field: keyof typeof fmts, v: boolean) => patch({ image_formats: { ...fmts, [field]: v } })
  const setPartsize = (v: number | null) => patch({ image_formats: { ...fmts, [PARTSIZE.field]: v } })

  const group = (g: 'boot' | 'format') => FORMAT_DEFS.filter((d) => d.group === g)

  return (
    <Card data-testid="step-image-formats" data-gate={errors.length > 0 ? 'blocked' : 'ok'} data-device-fs={deviceFsAttr(devFs)}>
      <CardHeader>
        <div className="flex items-start justify-between gap-4">
          <div>
            <CardTitle className="text-base">7. 镜像格式</CardTitle>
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
          title={bootGroupTitle(spec.target)}
          testid="group-boot"
          defs={group('boot')}
          fmts={fmts}
          set={set}
          target={spec.target}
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

        <PartsizeRow
          fmts={fmts}
          setPartsize={setPartsize}
          problem={merged.get(`image_formats.${PARTSIZE.field}`)}
        />

        {hints.map((h, i) => (
          <p key={i} className="flex items-start gap-1.5 text-xs text-warn-foreground" data-testid="image-format-hint" data-index={i} data-device-fs={deviceFsAttr(devFs)}>
            <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
            {h}
          </p>
        ))}

        <div className="rounded-md bg-muted/60 p-3" data-testid="image-format-summary">
          <p className="text-xs font-medium text-muted-foreground">本次要产出的格式</p>
          <p className="mt-1 text-xs font-mono">{formatSummaryList(fmts, spec.target)}</p>
          <p className="mt-1 text-xs font-mono" data-testid="partsize-summary">
            根分区大小：{partsizeSummary(fmts)}
          </p>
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
  /** 只为引导组服务：在该机型上不门控产物的引导开关置灰（与后端 `boot_effect` 同一张表） */
  target?: string
  problem?: SpecProblem
}) {
  return (
    <div className="rounded-md border p-3" data-testid={props.testid}>
      <p className="text-sm font-medium">{props.title}</p>
      <div className="mt-2 grid gap-2 sm:grid-cols-2">
        {props.defs.map((d) => {
          // 不门控产物的引导开关：置灰 + 说清为什么不能点。**不改 spec 里已存的值**
          // （老配方存过 true 就灰着显示“开”，静默改勾会变成“我没动过配方，怎么勾变了”）
          const eff = props.target ? bootEffect(props.target, d.field) : null
          const inert = !!eff && eff !== 'gates'
          return (
            <div key={d.field} className="flex items-start justify-between gap-3 rounded-md border border-dashed p-2" data-testid={`fmt-row-${d.field}`} data-fmt-effect={eff ?? 'n/a'}>
              <div className="min-w-0">
                <Label htmlFor={`fmt-${d.field}`} className="text-sm">
                  {d.label}
                </Label>
                {inert ? (
                  <Badge variant="secondary" className="mt-1 text-[10px]" data-testid={`fmt-inert-${d.field}`}>
                    本机型无效
                  </Badge>
                ) : null}
                <p className="mt-0.5 text-xs text-muted-foreground">
                  {d.hint}
                  {inert ? ` 本机型：${bootEffectLabel(eff!)}` : ''}
                </p>
                <p className="mt-0.5 font-mono text-[10px] text-muted-foreground">{d.config}</p>
              </div>
              <Switch
                id={`fmt-${d.field}`}
                checked={props.fmts[d.field]}
                onCheckedChange={(v) => props.set(d.field, v)}
                disabled={inert}
                data-testid={`fmt-${d.field}`}
                data-inert={inert ? 'true' : 'false'}
              />
            </div>
          )
        })}
      </div>
      {props.problem ? (
        <p className="mt-2 text-xs text-destructive" data-testid={`image-format-error-${props.testid}`} data-code={props.problem.code}>
          [{props.problem.code}] {props.problem.message}
        </p>
      ) : null}
    </div>
  )
}

/**
 * 根分区大小（`CONFIG_TARGET_ROOTFS_PARTSIZE`，单位 MiB）。
 *
 * 三态（与后端 `build/imagefmt.rs::PartsizeAction` 一一对应）：
 * - 滑块开 + 数字 = 开覆盖：写进 `.config` 并删掉机型自带那一行；
 * - 滑块关（存 `null`）= 不覆盖：沿随机型官方 `.config` 里的尺寸，构建机上一个字节都不改；
 * - 所选格式（只勾 ISO / targz）不使用该参数 = 滑块与输入框都置灰，填过的值会被忽略。
 *
 * 关掉滑块时输入框里的数字**不清空**（重新打开能回到刚才那个值），
 * 免得用户开关一个开关就丢了一次填写。
 */
function PartsizeRow(props: {
  fmts: ImageFormatsSpec
  setPartsize: (v: number | null) => void
  problem?: SpecProblem
}) {
  const applicable = partsizeApplicable(props.fmts)
  const raw = props.fmts[PARTSIZE.field]
  const enabled = typeof raw === 'number'
  // 关掉滑块时 spec 里存的是 `null`（三态里只有这一个字段），所以“上次填的是几”只能存在组件里：
  // 否则用户开→关→开一次就静默变回 300，与页面上写的“不覆盖”不矛盾但数字没了。
  // 刷新后这个记忆会没（草稿里只有 null），此时按默认 300 显示 —— 输入框是灰的，不会误导。
  const [last, setLast] = useState<number>(typeof raw === 'number' ? raw : PARTSIZE.def)
  const shown = typeof raw === 'number' ? raw : last
  const invalid = !!props.problem
  const consumers = PARTSIZE_CONSUMERS.map((k) => FORMAT_DEFS.find((d) => d.field === k)?.label.split(' (')[0] ?? k).join(' / ')

  return (
    <div className="rounded-md border p-3" data-testid="partsize-row" data-applicable={applicable ? 'yes' : 'no'}>
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <Label htmlFor="partsize-value" className="text-sm">
            Root partition size 根分区大小 ({PARTSIZE.config.replace('CONFIG_', '')})
          </Label>
          <p className="mt-0.5 text-xs text-muted-foreground">
            root 分区 / ext4 镜像的大小，单位 MiB，整数，默认 {PARTSIZE.def}（可填 {PARTSIZE.min}–{PARTSIZE.max}）。
            关掉滑块则不覆盖，沿随机型官方 .config 里的值。
          </p>
          <p className="mt-0.5 font-mono text-[10px] text-muted-foreground">{PARTSIZE.config}</p>
        </div>
        <Switch
          id="partsize-enabled"
          checked={enabled}
          disabled={!applicable}
          onCheckedChange={(on) => props.setPartsize(on ? shown : null)}
          data-testid="partsize-enabled"
        />
      </div>

      <div className="mt-2 flex items-center gap-2">
        <Input
          id="partsize-value"
          type="number"
          min={PARTSIZE.min}
          max={PARTSIZE.max}
          step={1}
          inputMode="numeric"
          value={String(shown)}
          placeholder={`默认 ${PARTSIZE.def}`}
          disabled={!applicable || !enabled}
          aria-invalid={invalid}
          data-testid="partsize-value"
          data-invalid={invalid ? 'true' : 'false'}
          onChange={(e) => {
            const t = e.target.value.trim()
            const n = Number.parseInt(t, 10)
            const v = Number.isFinite(n) ? n : 0
            setLast(v)
            // 填坏（清空 / 非数字）按 0 存进 spec：跟 lan_ip 填坏同一套路，
            // 让红字与提交拦截能看见（若只活在输入框里，用户会看着红字却提交成功）
            props.setPartsize(v)
          }}
          className="w-32"
        />
        <span className="text-xs text-muted-foreground">MiB</span>
      </div>

      {props.problem ? (
        <p className="mt-2 text-xs text-destructive" data-testid="partsize-error" data-code={props.problem.code}>
          [{props.problem.code}] {props.problem.message}
        </p>
      ) : null}

      {!applicable ? (
        <p className="mt-2 text-xs text-muted-foreground" data-testid="partsize-disabled">
          当前所选格式（ISO / rootfs.tar.gz）不使用这个参数，所以不可编辑。勾上 {consumers} 任意一个即可填写。
        </p>
      ) : !enabled ? (
        <p className="mt-2 text-xs text-muted-foreground" data-testid="partsize-inherit">
          未覆盖：本次沿随机型官方 .config 里的分区大小（日志会说清具体数字）。
        </p>
      ) : (
        <p className="mt-2 text-xs text-muted-foreground" data-testid="partsize-hint">
          只有 {consumers} 会用到这个值；ISO 与 rootfs.tar.gz 不受它影响。
          x86 上想多装包就调大走 ext4 的这条路（inode 上限也随它长）；squashfs 是只读的，调大不会增加可安装空间。
        </p>
      )}
    </div>
  )
}
