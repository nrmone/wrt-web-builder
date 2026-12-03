import { useMemo } from 'react'
import { CircleAlert, Plus, Trash2, TriangleAlert } from 'lucide-react'

import type { ThirdpartySpec } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { SUPPORTED_SUFFIXES, formatMismatch, issuesForField, parseNameFilter, validateThirdParty, type Issue } from '@/lib/thirdparty'
import { useSpec } from '@/state/spec'

/**
 * 3.5 第三方包编辑器。
 *
 * 两件事要让用户明白：
 * 1. 这里填的是**下载地址**，构建时才会真去下载、解包、校验，所以“页面没报错”不等于“包能用”。
 *    真正会出问题的地方都以 `repo_*` 事件行回来（docs/api.md §15）：下载 404 / 太大 / 解不开 /
 *    一个 ipk·apk 都没有 / 包本身不合法 / 「包名」对不上（`repo_package_not_found`）。
 * 2. 一个归档里往往不止一个包（实测一个 nikki 归档里有 7 个）。填了「包名」就只装那几个；
 *    留空 = 扫到的全装，而归档里全装很容易撞互斥包（两个都提供 mihomo、互相 conflicts，apk 直接无解）。
 *    所以没填时页面上先 warn 一句，构建时也会以 `repo_all_packages_selected` 列出全部名字。
 * 装上的包名会进 `summary.thirdparty_packages`，构建详情里会逐个和固件 manifest 对，
 * 对不上直接判失败（`thirdparty_not_in_manifest`）—— 因为“做出了固件但不是用户要的固件”
 * 比“构建失败”更糟。
 * 3. 卡片最上方那个开关是**整个卡片**的（不是某一条来源的）：默认复用上次下载的文件。
 *    后端不比对上游内容（不发 HEAD、不比 Last-Modified），所以这里必须写清“要重下就勾”，
 *    而日志与摘要会给出命中文件的 sha256 与缓存时间，比对由用户看一眼完成。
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
    patch({ thirdparty: [...list, { name: '', url: '', packages: '', note: '' }] })
  }

  function remove(i: number) {
    patch({ thirdparty: list.filter((_, idx) => idx !== i) })
  }

  return (
    <Card data-testid="thirdparty-card">
      <CardHeader>
        <CardTitle>5. 第三方包（可选）</CardTitle>
        <CardDescription>
          填包的显示名和下载地址（只支持 {SUPPORTED_SUFFIXES.join(' / ')}）。地址要直接指到文件本身（带文件名与后缀），
          不填目录页或 GitHub 发布页 —— 这类地址在提交前就会被拦住，不用等构建。能过形状检查的，
          构建时才会下载并解包，那时的问题（404、解不开、包不合法）会在日志里报{' '}
          <span className="font-mono text-xs">repo_*</span>。归档里不止一个包时用「包名」挑：
          填了只装这些，留空 = 归档里的全装。
        </CardDescription>
        <CardAction>
          <Badge variant={blocked ? 'destructive' : list.length ? 'secondary' : 'outline'} data-testid="thirdparty-gate" data-blocked={blocked}>
            {list.length === 0 ? '未添加' : blocked ? `${errors.length} 个问题待修` : `${list.length} 条待下载`}
          </Badge>
        </CardAction>
      </CardHeader>

      <CardContent className="space-y-3">
        {/* 下载缓存总开关：放在来源列表**之前**，它作用于整个卡片而不是某一条来源，
            排在列表里会被误读成“这一条不缓存”。没填来源时置灰（开关无所指）。 */}
        <div className="flex items-start justify-between gap-3 rounded-md border p-3" data-testid="thirdparty-refresh-row">
          <div className="min-w-0">
            <Label htmlFor="thirdparty-refresh" className="text-sm">
              第三方包：本次全部重新下载
            </Label>
            <p className="mt-0.5 text-xs text-muted-foreground">
              默认不勾：同一条地址上次下过就直接复用（存在构建机的{' '}
              <span className="font-mono">repo-cache/</span> 里，超上限自动按最久没用的清）。
              后端<b>不会</b>发现源上的文件换了内容 —— 不确定就比对构建日志里的{' '}
              <span className="font-mono">sha256</span> 与缓存时间，或者直接勾一下：
              勾上则本次全部重下，新文件仍会写回缓存供下次复用。没填来源时这项没作用。
            </p>
          </div>
          <Switch
            id="thirdparty-refresh"
            checked={spec.thirdparty_refresh ?? false}
            disabled={list.length === 0}
            onCheckedChange={(on) => patch({ thirdparty_refresh: on })}
            data-testid="thirdparty-refresh"
          />
        </div>

        {list.length === 0 ? <p className="text-sm text-muted-foreground">没有第三方包。只用官方仓库的包就不用填这里。</p> : null}

        {list.map((tp, i) => {
          const rowErrors = issuesForField(errors, `thirdparty[${i}].url`).concat(issuesForField(errors, `thirdparty[${i}]`))
          const pkgErrors = issuesForField(errors, `thirdparty[${i}].packages`)
          const rowWarnings = issuesForField(check.warnings, `thirdparty[${i}].url`)
            .concat(issuesForField(check.warnings, `thirdparty[${i}]`))
            .concat(issuesForField(check.warnings, `thirdparty[${i}].packages`))
          const mismatch = formatMismatch(spec.version, tp.url)
          const picked = parseNameFilter(tp.packages ?? '')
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
                    placeholder="https://github.com/<owner>/<repo>/releases/download/<tag>/<pkg>.apk 或 https://repo.example.com/mytool_1.0_mips_24kc.ipk"
                    className="font-mono text-xs"
                    aria-invalid={rowErrors.length > 0}
                    onChange={(e) => update(i, { url: e.target.value })}
                  />
                  {/* 实测最常见的错法是填发布页/目录页，所以把“去 Assets 里复制直链”写在场地上，
                      而不是等报错才看到 */}
                  <p className="text-[11px] text-muted-foreground">
                    要文件直链。GitHub 上要在 Releases 的 Assets 里右键复制链接（带{' '}
                    <span className="font-mono">/releases/download/</span>），不要填发布页；
                    也可以指到一个装着 .ipk/.apk 的 .tar.gz / .zip 归档。
                  </p>
                </div>
                <div className="flex items-end">
                  <Button variant="ghost" size="icon" onClick={() => remove(i)} aria-label={`删除第 ${i + 1} 条`} data-testid={`tp-remove-${i}`}>
                    <Trash2 className="text-destructive" />
                  </Button>
                </div>
              </div>

              <div className="space-y-1">
                <Label htmlFor={`tp-pkgs-${i}`}>
                  包名（可选，多个用空格或逗号分隔；留空 = 归档里的包全装）
                </Label>
                <Input
                  id={`tp-pkgs-${i}`}
                  data-testid={`tp-pkgs-${i}`}
                  value={tp.packages ?? ''}
                  placeholder="例如 nikki luci-app-nikki luci-i18n-nikki-zh-cn"
                  className="font-mono text-xs"
                  aria-invalid={pkgErrors.length > 0}
                  onChange={(e) => update(i, { packages: e.target.value })}
                />
                {/* 归档里“挑不挑包”是这次真机踩出来的坑（nikki 归档里的 mihomo-alpha 与 mihomo-meta 互斥），
                    所以把后果写在场地上：留空不是“默认什么都不装”，而是“全装” */}
                <p className="text-[11px] text-muted-foreground">
                  要的是<b>包名</b>而不是文件名（<span className="font-mono">nikki</span>，不是{' '}
                  <span className="font-mono">nikki-2026.10.10-r1.apk</span>）。填了只把这些包装进固件；
                  没选中的包文件仍会留在构建机的本地仓库里，当依赖用时才会被挑走。
                  <b>留空 = 这个来源扫到的包装进固件</b>，归档里如果有互斥的两个包，装包那步会失败。
                </p>
                {picked.length > 0 ? (
                  <p className="text-[11px] text-muted-foreground" data-testid={`tp-pkgs-count-${i}`}>
                    将装进固件的第三方包：{picked.join(' ')}
                  </p>
                ) : null}
                {pkgErrors.map((e) => (
                  <p key={e.code} className="flex items-start gap-1.5 text-xs text-destructive" data-testid={`tp-pkgs-error-${i}`} data-code={e.code}>
                    <CircleAlert className="mt-0.5 size-3.5 shrink-0" />
                    <span>
                      <span className="font-mono">[{e.code}]</span> {e.message}
                    </span>
                  </p>
                ))}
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
                <p key={w.code + w.field} className="flex items-start gap-1.5 text-xs text-[var(--warn)]" data-testid={`tp-warn-${i}`} data-code={w.code}>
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
            构建期实际烘进固件的第三方包名会写进构建详情的 <span className="font-mono">summary.thirdparty_packages</span>，
            并逐个和固件 manifest 核对，对不上会以 <span className="font-mono">thirdparty_not_in_manifest</span> 判失败；
            只进了仓库、没要求装的另有 <span className="font-mono">summary.thirdparty_in_repo</span>；
            本次哪些地址是直接从缓存拿的写在 <span className="font-mono">summary.thirdparty_from_cache</span>。
          </p>
        </div>
      </CardContent>
    </Card>
  )
}
