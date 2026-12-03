import { useEffect, useState } from 'react'
import { Check, ChevronsUpDown, Loader2, Sparkles } from 'lucide-react'

import { api, ApiError } from '@/api/client'
import type {
  DeviceListItem,
  MetaCoverage,
  MetaStatusResponse,
  PrefetchResponse,
  SubtargetsResponse,
  TargetsResponse,
  VendorsResponse,
} from '@/api/types'
import { DeviceCombobox } from '@/components/DeviceCombobox'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command'
import { Label } from '@/components/ui/label'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { SOURCE_LABEL, type Source } from '@/lib/source'
import { useApi } from '@/lib/useApi'
import { useApplyResult } from '@/state/applyResult'
import { useDeviceDetail } from '@/state/device'
import { useSpec } from '@/state/spec'

/**
 * 机型定位：三个入口（Target/子目标级联、厂商、关键字搜索）写**同一份** spec 坐标。
 *
 * 已选机型不在入口里各存一份，而是拿坐标去 `GET /api/device` 反查详情 —— 这样
 * 三入口天然一致，配方回填、从历史"另存为配方"之后也能正确显示选中态。
 *
 * `source` 一路传到底（含机型搜索框）：两个源的机型集合不一样
 * （实测 24.10.7 ath79：OpenWrt 372 个机型、ImmortalWrt 360 个），
 * 少传一层就会出现"target 列表是 ImmortalWrt 的、搜索结果却是 OpenWrt 的机型"。
 */
export function DevicePicker({ source }: { source: Source }) {
  const { spec } = useSpec()
  const pick = usePickDevice()

  const [tab, setTab] = useState<'target' | 'vendor' | 'search'>('target')
  const [vendor, setVendor] = useState('')
  const [prefetching, setPrefetching] = useState(false)
  const [prefetchNote, setPrefetchNote] = useState<string | null>(null)
  const [liveCoverage, setLiveCoverage] = useState<MetaCoverage | null>(null)

  const targets = useApi<TargetsResponse>('/targets', { source, version: spec.version }, Boolean(spec.version))
  const subtargets = useApi<SubtargetsResponse>(
    '/subtargets',
    { source, version: spec.version, target: spec.target },
    Boolean(spec.version && spec.target),
  )
  const vendors = useApi<VendorsResponse>('/vendors', { source, version: spec.version }, Boolean(spec.version))

  // 切版本：spec 坐标已被 reducer 清空，入口自己的草稿（厂商）也必须清，否则会拿上个版本的厂商查
  useEffect(() => {
    setVendor('')
    setPrefetching(false)
    setPrefetchNote(null)
    setLiveCoverage(null)
  }, [spec.version])

  // 预取是后台任务，完成结果只在日志里；这里靠轮询 meta-status 的覆盖度看进度
  useEffect(() => {
    if (!prefetching || !spec.version) return
    const timer = setInterval(() => {
      api
        .get<MetaStatusResponse>('/meta-status', { source, version: spec.version })
        .then((res) => {
          setLiveCoverage(res.coverage)
          if (res.coverage.subtargets_with_profiles >= res.coverage.subtargets_total) {
            setPrefetching(false)
            setPrefetchNote('机型数据已补齐，厂商列表已完整')
            vendors.refresh()
          }
        })
        .catch(() => {
          /* 轮询失败不打断，下一轮再试 */
        })
    }, 5000)
    return () => clearInterval(timer)
  }, [prefetching, source, spec.version, vendors.refresh])

  async function startPrefetch() {
    setPrefetchNote(null)
    try {
      const res = await api.post<PrefetchResponse>('/prefetch', undefined, { source, version: spec.version })
      setLiveCoverage(vendors.data?.coverage ?? null)
      setPrefetching(true)
      setPrefetchNote(res.hint ?? '后台补齐中，进度看覆盖度数字')
    } catch (err) {
      const e = err as ApiError
      if (e.status === 409) {
        // 已经有一次在跑，那就跟着看进度，不要报"失败"
        setPrefetching(true)
        setPrefetchNote(`${e.message}（跟着看进度）`)
      } else {
        setPrefetchNote(`启动失败【${e.code}】：${e.message}`)
      }
    }
  }

  const coverage = vendors.data?.coverage ?? liveCoverage
  const incomplete = Boolean(vendors.data && !vendors.data.coverage.complete)

  return (
    <Card data-testid="device-card">
      <CardHeader>
        <CardTitle>2. 定位机型</CardTitle>
        <CardDescription>
          三个入口只是查询路径不同，选中结果都写回同一份坐标；机型、出厂包与可选包候选集都只来自 {SOURCE_LABEL[source]}。
        </CardDescription>
        <CardAction>{!spec.version ? <Badge variant="secondary">请先选版本</Badge> : null}</CardAction>
      </CardHeader>

      <CardContent className="space-y-4">
        <Tabs value={tab} onValueChange={(v) => setTab(v as typeof tab)}>
          <TabsList>
            <TabsTrigger value="target" data-testid="tab-target">
              按 Target / 子目标
            </TabsTrigger>
            <TabsTrigger value="vendor" data-testid="tab-vendor">
              按厂商
            </TabsTrigger>
            <TabsTrigger value="search" data-testid="tab-search">
              搜索机型
            </TabsTrigger>
          </TabsList>

          {/* 入口 1：三级级联 */}
          <TabsContent value="target" className="grid gap-3 md:grid-cols-3">
            <div className="space-y-1.5">
              <Label htmlFor="sel-target">Target</Label>
              <Select
                // 必须始终传字符串（空串 = 未选）。写成 `spec.target || undefined` 会在
                // “受控 / 非受控”之间横跳：切版本把 spec.target 清成 '' 后 prop 变 undefined，
                // Radix 退回它自己的内部值，再选同一个 target 就是“值没变”，onValueChange 不回调——
                // 页面看着选中了，spec 其实没动（实测切到 24.10.7 后点 ath79 就是这个现象）。
                value={spec.target}
                disabled={!spec.version || targets.loading}
                onValueChange={(v) => pick.scope({ target: v, subtarget: '', profile_key: '' })}
              >
                <SelectTrigger id="sel-target" data-testid="select-target">
                  <SelectValue placeholder={targets.loading ? '读取中…' : spec.version ? '选择 target' : '请先选版本'} />
                </SelectTrigger>
                <SelectContent>
                  {targets.data?.targets.map((t) => (
                    <SelectItem key={t.target} value={t.target}>
                      <span className="font-mono">{t.target}</span>
                      <span className="ml-2 text-xs text-muted-foreground">{t.subtarget_count} 个子目标</span>
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>

            <div className="space-y-1.5">
              <Label htmlFor="sel-subtarget">子目标</Label>
              <Select
                value={spec.subtarget}
                disabled={!spec.target || subtargets.loading}
                onValueChange={(v) => pick.scope({ subtarget: v, profile_key: '' })}
              >
                <SelectTrigger id="sel-subtarget" data-testid="select-subtarget">
                  <SelectValue placeholder={subtargets.loading ? '读取中…' : '选择子目标'} />
                </SelectTrigger>
                <SelectContent>
                  {subtargets.data?.subtargets.map((s) => (
                    <SelectItem key={s.subtarget} value={s.subtarget}>
                      <span className="font-mono">{s.subtarget}</span>
                      <span className="ml-2 text-xs text-muted-foreground">
                        {/* arch 未拓时后端给 null；这里不显示，而不是显示 "null" */}
                        {s.arch_packages
                          ? `${s.arch_packages}${s.profile_count !== null ? ` · ${s.profile_count} 机型` : ''}`
                          : s.profile_count !== null
                            ? `${s.profile_count} 机型`
                            : ''}
                      </span>
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>

            <div className="space-y-1.5">
              <Label>机型</Label>
              <DeviceCombobox
                source={source}
                version={spec.version}
                target={spec.target}
                subtarget={spec.subtarget}
                selectedKey={spec.profile_key}
                testid="device-combo-target"
                disabled={!spec.target || !spec.subtarget}
                placeholder={spec.target && spec.subtarget ? '选择或输入机型' : '先选 target 与子目标'}
                onPick={pick.device}
              />
            </div>
          </TabsContent>

          {/* 入口 2：厂商（跨 target，需要全量机型数据才完整） */}
          <TabsContent value="vendor" className="grid gap-3 md:grid-cols-2">
            <div className="space-y-1.5">
              <Label>厂商</Label>
              <VendorCombobox
                version={spec.version}
                value={vendor}
                onChange={setVendor}
                response={vendors.data}
                loading={vendors.loading}
              />
            </div>

            <div className="space-y-1.5">
              <Label>机型</Label>
              <DeviceCombobox
                source={source}
                version={spec.version}
                vendor={vendor || undefined}
                selectedKey={spec.profile_key}
                testid="device-combo-vendor"
                disabled={!vendor}
                placeholder={vendor ? '选择或输入机型' : '先选厂商'}
                onPick={pick.device}
              />
            </div>

            <div className="md:col-span-2">
              <div className="space-y-2 rounded-md border bg-muted/40 p-3">
                <p className="text-sm" data-testid="vendor-coverage">
                  机型数据覆盖：
                  <span className="font-mono">
                    {coverage ? `${coverage.subtargets_with_profiles}/${coverage.subtargets_total}` : '—'}
                  </span>{' '}
                  个子目标
                  {incomplete ? (
                    <Badge variant="secondary" className="ml-2">
                      不完整
                    </Badge>
                  ) : null}
                </p>
                {/* 覆盖不完整时厂商列表只是"冰山一角"，这条提示必须显示（docs/api.md §6） */}
                {vendors.data?.hint ? <p className="text-xs text-muted-foreground">{vendors.data.hint}</p> : null}
                <div className="flex flex-wrap items-center gap-2">
                  <Button size="sm" variant="outline" disabled={prefetching || !incomplete} onClick={startPrefetch} data-testid="prefetch-button">
                    {prefetching ? <Loader2 className="animate-spin" /> : <Sparkles />}
                    {prefetching ? '补齐中…' : '补齐全部机型数据'}
                  </Button>
                  {prefetching && liveCoverage ? (
                    <span className="text-xs text-muted-foreground">
                      已就绪 {liveCoverage.subtargets_with_profiles}/{liveCoverage.subtargets_total}
                    </span>
                  ) : null}
                  {prefetchNote ? (
                    <span className="text-xs text-muted-foreground" data-testid="prefetch-note">
                      {prefetchNote}
                    </span>
                  ) : null}
                </div>
              </div>
            </div>
          </TabsContent>

          {/* 入口 3：关键字 */}
          <TabsContent value="search">
            <div className="space-y-1.5">
              <Label>关键字</Label>
              <DeviceCombobox
                source={source}
                version={spec.version}
                selectedKey={spec.profile_key}
                testid="device-combo-search"
                placeholder="例如 carambola / archer-c7-v2 / tplink（支持官方别名）"
                onPick={pick.device}
              />
              <p className="text-xs text-muted-foreground">
                匹配 profile_key、型号、厂商与官方 supported_devices 别名；命中多个时看清 target/子目标再选。
              </p>
            </div>
          </TabsContent>
        </Tabs>

        <SelectedSummary />
      </CardContent>
    </Card>
  )
}

// ------------------------------------------------------------------ 厂商下拉（本地过滤，一次最多几百条）

function VendorCombobox({
  version,
  value,
  onChange,
  response,
  loading,
}: {
  version: string
  value: string
  onChange: (v: string) => void
  response: VendorsResponse | null
  loading: boolean
}) {
  const [open, setOpen] = useState(false)

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          variant="outline"
          role="combobox"
          aria-expanded={open}
          disabled={!version || loading}
          data-testid="select-vendor"
          className="w-full justify-between font-normal"
        >
          <span className={value ? 'truncate' : 'truncate text-muted-foreground'}>{value || (loading ? '读取中…' : '选择厂商')}</span>
          <ChevronsUpDown className="size-4 shrink-0 opacity-50" />
        </Button>
      </PopoverTrigger>
      <PopoverContent className="w-(--radix-popover-trigger-width) min-w-72 p-0" align="start">
        <Command>
          <CommandInput placeholder="过滤厂商" />
          <CommandList>
            <CommandEmpty>
              {response && response.count > 0
                ? '没有匹配的厂商（列表只覆盖已加载机型数据的子目标，见下方提示）'
                : '还没有厂商数据'}
            </CommandEmpty>
            <CommandGroup>
              {response?.vendors.map((v) => (
                <CommandItem
                  key={v.vendor}
                  value={v.vendor}
                  onSelect={() => {
                    onChange(v.vendor)
                    setOpen(false)
                  }}
                  data-testid="vendor-option"
                >
                  <Check className={v.vendor === value ? 'opacity-100' : 'opacity-0'} />
                  <span className="min-w-0 flex-1 truncate">{v.vendor}</span>
                  <span className="ml-2 shrink-0 text-xs text-muted-foreground">{v.device_count} 机型</span>
                </CommandItem>
              ))}
            </CommandGroup>
          </CommandList>
        </Command>
        {response ? <p className="border-t px-3 py-2 text-xs text-muted-foreground">共 {response.count} 家厂商</p> : null}
      </PopoverContent>
    </Popover>
  )
}

// ------------------------------------------------------------------ 已选机型摘要

function SelectedSummary() {
  const { ready, device } = useDeviceDetail()
  const { scopeMissing, profileMissing, apply } = useApplyResult()

  if (!ready) return <p className="text-sm text-muted-foreground">还没有选中机型。</p>

  if (device.error) {
    return (
      <p className="text-sm text-destructive" data-testid="device-error">
        读不到机型详情【{device.error.code}】：{device.error.message}
      </p>
    )
  }

  if (!device.data) return <p className="text-sm text-muted-foreground">读取机型详情…</p>

  const d = device.data
  const coord = `${d.target}/${d.subtarget}`
  // 套用配方时后端说“这个坐标/机型现在没了”：不替用户改选择，只在这里标红
  const staleFromRecipe = scopeMissing || profileMissing
  return (
    <div
      className={`flex flex-wrap items-center gap-x-4 gap-y-1 rounded-md border px-3 py-2 text-sm ${
        staleFromRecipe ? 'border-destructive bg-destructive/5' : 'border-primary/30 bg-primary/5'
      }`}
      data-testid="device-summary"
      data-stale={staleFromRecipe}
    >
      <span className="font-medium">
        {d.vendor} {d.model}
      </span>
      <span className="font-mono text-xs">{d.profile_key}</span>
      <span className="text-muted-foreground">{coord}</span>
      {scopeMissing ? (
        <Badge variant="destructive" data-testid="device-scope-missing">
          {apply?.resolved_version} 下已没有 {coord}
        </Badge>
      ) : null}
      {profileMissing ? (
        <Badge variant="destructive" data-testid="device-profile-missing">
          机型 {d.profile_key} 已找不到
        </Badge>
      ) : null}
      <span className="text-muted-foreground">
        arch <span className="font-mono">{d.arch_packages}</span>
      </span>
      <span className="text-muted-foreground">出厂包 {d.factory_package_count} 个</span>
      <span className="text-muted-foreground">官方产物 {d.images.length} 项</span>
    </div>
  )
}

// ------------------------------------------------------------------ 写回 spec 的两个动作

function usePickDevice() {
  const { patch } = useSpec()

  return {
    /** 选中一个机型（三入口共用）：坐标 + 清掉跟 arch 绑定的可选包 */
    device: (d: DeviceListItem) =>
      patch({ target: d.target, subtarget: d.subtarget, profile_key: d.profile_key, packages: [] }),
    /** 只改坐标（级联下拉）：往下清 */
    scope: (p: Partial<Pick<DeviceListItem, 'target' | 'subtarget' | 'profile_key'>>) =>
      patch({ ...p, packages: [] }),
  }
}
