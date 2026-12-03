import { useState } from 'react'
import { CheckCircle2, Copy, FileDown, Loader2, Pencil, RefreshCw, Save, Trash2, TriangleAlert, X } from 'lucide-react'

import { api, ApiError } from '@/api/client'
import type { ApplyResponse, Recipe, RecipesResponse, SpecProblem } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { fromNow } from '@/lib/format'
import { formatSummaryList, partsizeSummary } from '@/lib/imageformats'
import { SOURCE_LABEL, otherSource, type Source } from '@/lib/source'
import { validateThirdParty } from '@/lib/thirdparty'
import { useApi } from '@/lib/useApi'
import { useApplyResult } from '@/state/applyResult'
import { useSpec } from '@/state/spec'

/**
 * 3.6 配方。
 *
 * 两条硬规矩在 UI 上的落点：
 * 1. 配方里**不存密码**（后端存的时候就把 pppoe.password / root_password 清空，
 *    只留 secret_flags 记"原来填过哪些"）。所以套用后必须明确告诉用户"这两处要重填"，
 *    否则会拿到一份能联网但 root 进不去的固件。
 * 2. 套用时后端逐项复核，但**不会**替用户删掉已经不存在的东西 —— 它把 missing 交回来，
 *    由页面上对应控件标红，删不删是用户的决定。
 * 3. **配方按下载源隔离**（库里是 UNIQUE(source, name)）：这一页只列本源的配方，
 *    同名配方在另一页可以同时存在。不隔离的话，在 OpenWrt 页套用一条 ImmortalWrt 配方，
 *    坐标在另一源未必成立，报回来的是一堆"包不存在"，用户不知道配方本来不是这一源的。
 */
export function RecipePanel({
  source,
  onBackendIssues,
}: {
  source: Source
  onBackendIssues?: (issues: SpecProblem[]) => void
}) {
  const { spec, replace } = useSpec()
  const { apply, setApply } = useApplyResult()

  const recipes = useApi<RecipesResponse>('/recipes', { source })
  const [name, setName] = useState('')
  const [note, setNote] = useState('')
  const [saving, setSaving] = useState(false)
  const [conflict, setConflict] = useState<string | null>(null)
  const [msg, setMsg] = useState<{ kind: 'ok' | 'err' | 'info'; text: string } | null>(null)
  const [specErrors, setSpecErrors] = useState<SpecProblem[]>([])
  const [busyId, setBusyId] = useState<string | null>(null)
  const [renaming, setRenaming] = useState<{ id: string; value: string } | null>(null)
  // 复制到另一页时那边已有同名配方 → 需要用户确认覆盖（不是静默覆盖）
  const [copyConflict, setCopyConflict] = useState<Recipe | null>(null)

  const deviceReady = Boolean(spec.version && spec.target && spec.subtarget && spec.profile_key)
  const tpErrors = validateThirdParty(spec.thirdparty, spec.version).errors
  const canSave = deviceReady && name.trim().length > 0 && tpErrors.length === 0 && !saving

  async function save(overwrite = false) {
    setSaving(true)
    setMsg(null)
    setSpecErrors([])
    try {
            // overwrite 走 body：后端 create() 读的是 body.get("overwrite")，不是 query
      const created = await api.post<Recipe>('/recipes', { source, name: name.trim(), note, spec, overwrite })
      setMsg({ kind: 'ok', text: `已${overwrite ? '覆盖' : '保存'}配方《${created.name}》（不含任何密码）` })
      setConflict(null)
      onBackendIssues?.([])
      recipes.refresh()
    } catch (err) {
      const e = err as ApiError
      if (e.code === 'recipe_name_conflict') {
        setConflict(name.trim())
        return
      }
      // spec 本身有错：后端把 detail.errors[] 一次列全，按 field 挂回对应控件
      const detail = e.detail as { errors?: SpecProblem[] } | null
      const problems = detail?.errors ?? []
      if (problems.length > 0) {
        setSpecErrors(problems)
        onBackendIssues?.(problems)
        setMsg({ kind: 'err', text: `后端拒绝保存【${e.code}】：${e.message}` })
      } else {
        setMsg({ kind: 'err', text: `保存失败【${e.code}】：${e.message}` })
      }
    } finally {
      setSaving(false)
    }
  }

  async function applyRecipe(r: Recipe) {
    setBusyId(r.id)
    setMsg(null)
    try {
      const res = await api.post<ApplyResponse>(`/recipes/${r.id}/apply`)
      replace(res.spec)
      // secret_flags 只在配方列表里有（apply 响应不带），要一并交给网络卡片提示“需重填”
      setApply(res, r.secret_flags)
      onBackendIssues?.([])
      const drift = res.warnings.length
      setMsg({ kind: drift > 0 ? 'info' : 'ok', text: `已套用《${res.name}》${drift > 0 ? `，有 ${drift} 条复核提示要看` : ''}` })
      recipes.refresh()
    } catch (err) {
      const e = err as ApiError
      setMsg({
        kind: 'err',
        text:
          e.code === 'recipe_not_found'
            ? '这条配方已经不存在了（可能在别的窗口被删掉），列表已刷新'
            : `套用失败【${e.code}】：${e.message}`,
      })
      if (e.code === 'recipe_not_found') recipes.refresh()
    } finally {
      setBusyId(null)
    }
  }

  /**
   * 把这条配方复制到**另一页**（另一源）。没有专门的跨源接口：
   * 就是拿同一份 spec 往另一源再存一次，冲突判定由那边的 UNIQUE(source,name) 给出。
   *
   * 为什么不在后端做成"一条配方挂两个源"：坐标与包索引都属于某个源，
   * 一份 spec 在两个源里的成立性不同（ath79 的机型集合、包名集合都不一样），
   * 挂一起就会让"套用"在某一边变成一堆 missing，而界面上看不出差别。
   */
  async function copyToOther(r: Recipe, overwrite = false) {
    setBusyId(r.id)
    setMsg(null)
    try {
      const created = await api.post<Recipe>('/recipes', {
        source: otherSource(source),
        name: r.name,
        note: r.note,
        spec: r.spec,
        overwrite,
      })
      setCopyConflict(null)
      setMsg({
        kind: 'ok',
        text: `已把《${created.name}》复制到 ${SOURCE_LABEL[otherSource(source)]} 页（两边各自独立，改一边不影响另一边）`,
      })
    } catch (err) {
      const e = err as ApiError
      if (e.code === 'recipe_name_conflict') {
        setCopyConflict(r)
        return
      }
      setMsg({ kind: 'err', text: `复制失败【${e.code}】：${e.message}` })
    } finally {
      setBusyId(null)
    }
  }

  async function rename(id: string, value: string) {
    const trimmed = value.trim()
    if (!trimmed) {
      setRenaming(null)
      return
    }
    setBusyId(id)
    try {
      await api.put<Recipe>(`/recipes/${id}`, { name: trimmed })
      setMsg({ kind: 'ok', text: `已改名为《${trimmed}》` })
      setRenaming(null)
      recipes.refresh()
    } catch (err) {
      const e = err as ApiError
      setMsg({ kind: 'err', text: `改名失败【${e.code}】：${e.message}` })
    } finally {
      setBusyId(null)
    }
  }

  async function remove(r: Recipe) {
    setBusyId(r.id)
    try {
      await api.del(`/recipes/${r.id}`)
      if (apply?.recipe_id === r.id) setApply(null)
      setMsg({ kind: 'ok', text: `已删除配方《${r.name}》` })
      recipes.refresh()
    } catch (err) {
      const e = err as ApiError
      setMsg({ kind: 'err', text: `删除失败【${e.code}】：${e.message}` })
    } finally {
      setBusyId(null)
    }
  }

  const list = recipes.data?.recipes ?? []

  return (
    <Card data-testid="recipe-panel">
      <CardHeader>
        <CardTitle>8. 配方</CardTitle>
        <CardDescription>
          把当前这份配置存起来下次直接用。这些配方只属于 {SOURCE_LABEL[source]}；另一页的配方各自独立，
          同名可以并存。配方里不保存任何密码，套用后 PPPoE 口令 / root 口令都要重填。
        </CardDescription>
        <CardAction>
          <Button variant="ghost" size="sm" onClick={() => recipes.refresh()} data-testid="recipe-refresh">
            <RefreshCw className={recipes.refreshing ? 'animate-spin' : ''} />
            刷新
          </Button>
        </CardAction>
      </CardHeader>

      <CardContent className="space-y-4">
        {/* ---- 存为配方 ---- */}
        <div className="grid gap-2 md:grid-cols-[minmax(0,1fr)_minmax(0,1.6fr)_auto]">
          <div className="space-y-1">
            <Label htmlFor="recipe-name">配方名</Label>
            <Input id="recipe-name" data-testid="recipe-name" value={name} placeholder="例如 老家路由器 25.12" onChange={(e) => setName(e.target.value)} />
          </div>
          <div className="space-y-1">
            <Label htmlFor="recipe-note">备注（可选）</Label>
            <Input id="recipe-note" data-testid="recipe-note" value={note} placeholder="给自己看的说明" onChange={(e) => setNote(e.target.value)} />
          </div>
          <div className="flex items-end gap-2">
            <Button onClick={() => save(false)} disabled={!canSave} data-testid="recipe-save">
              {saving ? <Loader2 className="animate-spin" /> : <Save />}
              存为配方
            </Button>
          </div>
        </div>

        {!deviceReady ? <p className="text-xs text-muted-foreground" data-testid="recipe-need-device">先选完机型再存配方，否则存进去的坐标是空的。</p> : null}
        {deviceReady && tpErrors.length > 0 ? (
          <p className="text-xs text-destructive" data-testid="recipe-need-thirdparty">第三方包还有 {tpErrors.length} 个问题，修好才能存配方。</p>
        ) : null}

        {specErrors.length > 0 ? (
          <ul className="space-y-1 rounded-md border border-destructive/40 bg-destructive/5 p-2 text-xs" data-testid="recipe-spec-errors">
            {specErrors.map((p) => (
              <li key={`${p.field}-${p.code}`} className="text-destructive">
                <span className="font-mono">[{p.code}]</span> <span className="font-mono text-muted-foreground">{p.field}</span> {p.message}
              </li>
            ))}
          </ul>
        ) : null}

        {msg ? (
          <p
            className={`flex items-start gap-1.5 text-sm ${msg.kind === 'err' ? 'text-destructive' : msg.kind === 'ok' ? 'text-primary' : 'text-[var(--warn)]'}`}
            data-testid="recipe-msg"
          >
            {msg.kind === 'err' ? <TriangleAlert className="mt-0.5 size-4 shrink-0" /> : <CheckCircle2 className="mt-0.5 size-4 shrink-0" />}
            <span>{msg.text}</span>
          </p>
        ) : null}

        {/* ---- 套用结果 ---- */}
        {apply ? <ApplyResult /> : null}

        {/* ---- 列表 ---- */}
        <div className="space-y-2">
          <p className="text-sm font-medium">
            已存配方（{SOURCE_LABEL[source]}） <span className="font-mono text-muted-foreground">{recipes.data?.count ?? '…'}</span>
          </p>
          {recipes.loading ? <p className="text-sm text-muted-foreground">读取配方列表…</p> : null}
          {recipes.error ? <p className="text-sm text-destructive">读不到配方列表【{recipes.error.code}】：{recipes.error.message}</p> : null}
          {!recipes.loading && !recipes.error && list.length === 0 ? (
            <p className="text-sm text-muted-foreground" data-testid="recipe-empty">
              {SOURCE_LABEL[source]} 这边还没有配方。另一页存的配方不会出现在这里，需要用就点那边的「复制到本」。
            </p>
          ) : null}

          <ul className="space-y-2">
            {list.map((r) => {
              const filledSecrets = Object.entries(r.secret_flags ?? {})
                .filter(([, v]) => v)
                .map(([k]) => k)
              return (
                <li key={r.id} className="space-y-2 rounded-md border p-3" data-testid={`recipe-item-${r.id}`}>
                  <div className="flex flex-wrap items-start gap-2">
                    <div className="min-w-0 flex-1 space-y-1">
                      {renaming?.id === r.id ? (
                        <div className="flex items-center gap-2">
                          <Input
                            value={renaming.value}
                            autoFocus
                            data-testid={`recipe-rename-input-${r.id}`}
                            onChange={(e) => setRenaming({ id: r.id, value: e.target.value })}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter') rename(r.id, renaming.value)
                              if (e.key === 'Escape') setRenaming(null)
                            }}
                          />
                          <Button size="sm" onClick={() => rename(r.id, renaming.value)} data-testid={`recipe-rename-save-${r.id}`}>
                            保存
                          </Button>
                          <Button size="sm" variant="ghost" onClick={() => setRenaming(null)}>
                            取消
                          </Button>
                        </div>
                      ) : (
                        <p className="truncate font-medium" data-testid={`recipe-name-${r.id}`}>
                          {r.name}
                        </p>
                      )}
                      {r.note ? <p className="truncate text-xs text-muted-foreground">{r.note}</p> : null}
                      <p className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
                        <span className="font-mono">
                          {r.version}/{r.target}/{r.subtarget}/{r.profile_key}
                        </span>
                        <span>{(r.spec.packages?.length ?? 0) > 0 ? `可选包 ${(r.spec.packages ?? []).length} 个` : '无可选包'}</span>
                        <span>{(r.spec.thirdparty?.length ?? 0) > 0 ? `第三方 ${(r.spec.thirdparty ?? []).length} 条` : '无第三方包'}</span>
                        {/* 配方里存了“本次全部重新下载”就要看出来：套用后开关会是勾上的（不隐藏），
                            否则用户会奇怪“为什么这条配方每次都重下” */}
                        {r.spec.thirdparty_refresh ? <span>第三方包：存了“强制重下”</span> : null}
                        {/* 第 7 步之前的老配方没有这个字段：后端按默认值补过再回传，所以这里恒有值；
                            没有 image_formats 只可能是后端没升级，显示"未记录"而不是拿默认值冒充 */}
                        <span>格式：{r.spec.image_formats ? formatSummaryList(r.spec.image_formats, r.spec.target) : '未记录（按默认）'}</span>
                        <span>根分区大小：{r.spec.image_formats ? partsizeSummary(r.spec.image_formats) : '未记录（按默认）'}</span>
                        <span>改于 {fromNow(r.updated_at)}</span>
                        <span>用过 {fromNow(r.last_used_at)}</span>
                      </p>
                      {filledSecrets.length > 0 ? (
                        <Badge variant="secondary" className="text-[10px]" data-testid={`recipe-secret-hint-${r.id}`}>
                          原本填过 {filledSecrets.join('、')}，配方不存密码，套用后需重填
                        </Badge>
                      ) : null}
                    </div>

                    <div className="flex shrink-0 items-center gap-1">
                      <Button size="sm" variant="outline" disabled={busyId === r.id} onClick={() => applyRecipe(r)} data-testid={`recipe-apply-${r.id}`}>
                        <FileDown />
                        套用
                      </Button>
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={busyId === r.id}
                        onClick={() => copyToOther(r)}
                        data-testid={`recipe-copy-${r.id}`}
                      >
                        <Copy />
                        复制到{SOURCE_LABEL[otherSource(source)]}
                      </Button>
                      <Button size="sm" variant="ghost" disabled={busyId === r.id} onClick={() => setRenaming({ id: r.id, value: r.name })} data-testid={`recipe-rename-${r.id}`}>
                        <Pencil />
                        改名
                      </Button>
                      <Button size="sm" variant="ghost" disabled={busyId === r.id} onClick={() => remove(r)} data-testid={`recipe-delete-${r.id}`}>
                        <Trash2 className="text-destructive" />
                      </Button>
                    </div>
                  </div>
                </li>
              )
            })}
          </ul>
        </div>
      </CardContent>

      {/* ---- 复制到另一页时重名 → 覆盖确认 ---- */}
      <Dialog open={copyConflict !== null} onOpenChange={(open) => !open && setCopyConflict(null)}>
        <DialogContent data-testid="recipe-copy-conflict-dialog">
          <DialogHeader>
            <DialogTitle>{SOURCE_LABEL[otherSource(source)]} 页已有同名配方</DialogTitle>
            <DialogDescription>
              《{copyConflict?.name}》在 {copyConflict ? SOURCE_LABEL[otherSource(source)] : ''} 那边已经存在。
              覆盖会改掉那边的内容（不影响这一页的这条）；不想覆盖就先在那边改名或删掉。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setCopyConflict(null)} data-testid="recipe-copy-cancel">
              不覆盖
            </Button>
            <Button onClick={() => copyConflict && copyToOther(copyConflict, true)} data-testid="recipe-confirm-copy-overwrite">
              覆盖那边
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* ---- 重名 → 覆盖确认 ---- */}
      <Dialog open={conflict !== null} onOpenChange={(open) => !open && setConflict(null)}>
        <DialogContent data-testid="recipe-conflict-dialog">
          <DialogHeader>
            <DialogTitle>已有同名配方</DialogTitle>
            <DialogDescription>
              名字《{conflict}》已经用过了。覆盖会更新那条配方的内容（id 不变，历史套用记录保留）；不想覆盖就换个名字。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setConflict(null)} data-testid="recipe-cancel-overwrite">
              换个名字
            </Button>
            <Button onClick={() => save(true)} data-testid="recipe-confirm-overwrite">覆盖</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </Card>
  )
}

// ------------------------------------------------------------------ 套用结果

function ApplyResult() {
  const { apply, setApply } = useApplyResult()
  if (!apply) return null

  const drift = apply.warnings
  const checkErrors = apply.spec_check?.errors ?? []
  const checkWarnings = apply.spec_check?.warnings ?? []
  const missing = apply.missing
  const missingText = [
    missing.scope ? `target/子目标 ${missing.scope.target}/${missing.scope.subtarget}` : null,
    missing.profile ? `机型 ${missing.profile}` : null,
    missing.packages.length > 0 ? `可选包 ${missing.packages.join('、')}` : null,
  ].filter(Boolean) as string[]

  return (
    <div className="space-y-2 rounded-md border border-primary/30 bg-primary/5 p-3" data-testid="recipe-apply-result">
      <div className="flex items-start justify-between gap-2">
        <p className="text-sm font-medium" data-testid="recipe-applied-name">
          套用《{apply.name}》的复核结果（版本解析为 <span className="font-mono">{apply.resolved_version}</span>）
        </p>
        <Button variant="ghost" size="icon" onClick={() => setApply(null)} aria-label="关闭复核结果" data-testid="recipe-apply-close">
          <X />
        </Button>
      </div>

      {missingText.length > 0 ? (
        <p className="text-xs text-destructive" data-testid="recipe-missing">
          这些东西现在官方已经没有了：{missingText.join('；')}。页面里对应位置已标出，删不删由你定。
        </p>
      ) : null}

      {drift.length > 0 ? (
        <ul className="space-y-1" data-testid="recipe-warnings">
          {drift.map((w) => (
            <li key={`${w.code}-${w.field ?? ''}`} className="flex items-start gap-1.5 text-xs" data-testid={`recipe-warning-${w.code}`}>
              <TriangleAlert className="mt-0.5 size-3.5 shrink-0 text-[var(--warn)]" />
              <span>
                <span className="font-mono">[{w.code}]</span> {w.message}
              </span>
            </li>
          ))}
        </ul>
      ) : null}

      {checkErrors.length > 0 ? (
        <ul className="space-y-1" data-testid="recipe-spec-check-errors">
          {checkErrors.map((p) => (
            <li key={`${p.field}-${p.code}`} className="text-xs text-destructive">
              <span className="font-mono">[{p.code}]</span> <span className="font-mono text-muted-foreground">{p.field}</span> {p.message}
            </li>
          ))}
        </ul>
      ) : null}

      {checkWarnings.length > 0 ? (
        <ul className="space-y-1" data-testid="recipe-spec-check-warnings">
          {checkWarnings.map((p) => (
            <li key={`${p.field}-${p.code}`} className="text-xs text-muted-foreground">
              <span className="font-mono">[{p.code}]</span> {p.message}
            </li>
          ))}
        </ul>
      ) : null}

      {drift.length === 0 && checkErrors.length === 0 && checkWarnings.length === 0 && missingText.length === 0 ? (
        <p className="text-xs text-muted-foreground">逐项复核通过，没有发现失效项。</p>
      ) : null}
    </div>
  )
}
