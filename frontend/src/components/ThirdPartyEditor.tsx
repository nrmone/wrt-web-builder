import { useMemo } from 'react'
import { CircleAlert, Plus, Trash2, TriangleAlert } from 'lucide-react'

import type { ThirdpartySpec } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { SUPPORTED_SUFFIXES, formatMismatch, issuesForField, validateThirdParty, type Issue } from '@/lib/thirdparty'
import { useSpec } from '@/state/spec'

/**
 * 3.5 第三方包编辑器。
 *
 * 一件事要让用户明白：这里填的是**下载地址**，构建机在构建期才会真去下载、解包、校验，
 * 所以"页面没报错"不等于"包能用"。真正会出问题的地方都以 `repo_*` 事件行回来
 * （docs/api.md §15）：下载 404 / 太大 / 解不开 / 一个 ipk·apk 都没有 / 包本身不合法。
 * 解出来的包名会进 `summary.thirdparty_packages`，构建详情里会逐个和固件 manifest 对，
 * 对不上直接判失败（`thirdparty_not_in_manifest`）—— 因为"做出了固件但不是用户要的固件"
 * 比"构建失败"更糟。
 */
export function ThirdPartyEditor({ backendIssues = [] }: { backendIssues?: Issue[] }) {
  const { spec, patch } = useSpec()
  const list = spec.thirdparty

  const check = useMemo(() => validateThirdParty(list, spec.version), [list, spec.version])
  // 前端错误 + 后端 400 回来的错误合并显示：两者 field/code 同格式（见 lib/thirdparty.ts）
  const errors = [...check.errors, ...backendIssues.filter((e) => e.field.startsWith('thirdparty'))]
  const blocked = errors.length > 0

  function update(i: number, patchValue: Partial<ThirdpartySpec>) {
    patch({ thirdparty: list.map((tp, idx) => (idx === i ? { ...tp, ...patchValue } : tp)) })
  }

  function add() {
    patch({ thirdparty: [...list, { name: '', url: '', note: '' }] })
  }

  function remove(i: number) {
    patch({ thirdparty: list.filter((_, idx) => idx !== i) })
  }

  return (
    <Card data-testid="thirdparty-card">
      <CardHeader>
        <CardTitle>4. 第三方包（可选）</CardTitle>
        <CardDescription>
          填包的显示名和下载地址（只支持 {SUPPORTED_SUFFIXES.join(' / ')}）。构建机上构建时才会下载并解包，地址错了会在构建日志里报{' '}
          <span className="font-mono text-xs">repo_*</span>。
        </CardDescription>
        <CardAction>
          <Badge variant={blocked ? 'destructive' : list.length ? 'secondary' : 'outline'} data-testid="thirdparty-gate" data-blocked={blocked}>
            {list.length === 0 ? '未添加' : blocked ? `${errors.length} 个问题待修` : `${list.length} 条待下载`}
          </Badge>
        </CardAction>
      </CardHeader>

      <CardContent className="space-y-3">
        {list.length === 0 ? <p className="text-sm text-muted-foreground">没有第三方包。只用官方仓库的包就不用填这里。</p> : null}

        {list.map((tp, i) => {
          const rowErrors = issuesForField(errors, `thirdparty[${i}].url`).concat(issuesForField(errors, `thirdparty[${i}]`))
          const rowWarnings = issuesForField(check.warnings, `thirdparty[${i}].url`).concat(issuesForField(check.warnings, `thirdparty[${i}]`))
          const mismatch = formatMismatch(spec.version, tp.url)
          return (
            <div key={i} className="space-y-2 rounded-md border p-3" data-testid={`thirdparty-row-${i}`}>
              <div className="grid gap-2 md:grid-cols-[minmax(0,1fr)_minmax(0,2.2fr)_auto]">
                <div className="space-y-1">
                  <Label htmlFor={`tp-name-${i}`}>显示名</Label>
                  <Input
                    id={`tp-name-${i}`}
                    data-testid={`tp-name-${i}`}
                    value={tp.name}
                    placeholder="例如 我的采集工具"
                    onChange={(e) => update(i, { name: e.target.value })}
                  />
                </div>
                <div className="space-y-1">
                  <Label htmlFor={`tp-url-${i}`}>下载地址</Label>
                  <Input
                    id={`tp-url-${i}`}
                    data-testid={`tp-url-${i}`}
                    value={tp.url}
                    placeholder="https://repo.example.com/mytool_1.0_mips_24kc.ipk"
                    className="font-mono text-xs"
                    aria-invalid={rowErrors.length > 0}
                    onChange={(e) => update(i, { url: e.target.value })}
                  />
                </div>
                <div className="flex items-end">
                  <Button variant="ghost" size="icon" onClick={() => remove(i)} aria-label={`删除第 ${i + 1} 条`} data-testid={`tp-remove-${i}`}>
                    <Trash2 className="text-destructive" />
                  </Button>
                </div>
              </div>

              <div className="space-y-1">
                <Label htmlFor={`tp-note-${i}`} className="text-xs text-muted-foreground">
                  备注（可选，不参与构建）
                </Label>
                <Input id={`tp-note-${i}`} data-testid={`tp-note-${i}`} value={tp.note ?? ''} placeholder="给自己看的说明" onChange={(e) => update(i, { note: e.target.value })} />
              </div>

              {rowErrors.map((e) => (
                <p key={e.code} className="flex items-start gap-1.5 text-xs text-destructive" data-testid={`tp-error-${i}`} data-code={e.code}>
                  <CircleAlert className="mt-0.5 size-3.5 shrink-0" />
                  <span>
                    <span className="font-mono">[{e.code}]</span> {e.message}
                  </span>
                </p>
              ))}
              {rowWarnings.map((w) => (
                <p key={w.code} className="flex items-start gap-1.5 text-xs text-[var(--warn)]" data-testid={`tp-warn-${i}`} data-code={w.code}>
                  <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
                  <span>
                    <span className="font-mono">[{w.code}]</span> {w.message}
                  </span>
                </p>
              ))}
              {mismatch && !rowWarnings.some((w) => w.code === 'package_format_mismatch') ? (
                <p className="text-xs text-[var(--warn)]">{mismatch}</p>
              ) : null}
            </div>
          )
        })}

        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" onClick={add} data-testid="tp-add">
            <Plus />
            添加一条
          </Button>
          <p className="text-xs text-muted-foreground">
            构建期解出来的包名会写进构建详情的 <span className="font-mono">summary.thirdparty_packages</span>，
            并逐个和固件 manifest 核对，对不上会以 <span className="font-mono">thirdparty_not_in_manifest</span> 判失败。
          </p>
        </div>
      </CardContent>
    </Card>
  )
}
