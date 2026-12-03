import { useEffect, useMemo, useState } from 'react'
import { Check, ChevronsUpDown, Loader2, TriangleAlert, X } from 'lucide-react'

import { api, ApiError } from '@/api/client'
import type {
  MetaStatusResponse,
  PackageIndexResponse,
  PackageItem,
  PackageSearchResponse,
} from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { KMOD_HINT, isKernelModule, packageRuleErrors } from '@/lib/packages'
import { useDebounced } from '@/lib/useDebounced'
import { useApplyResult } from '@/state/applyResult'
import { useDeviceDetail } from '@/state/device'
import { SOURCE_LABEL, type Source } from '@/lib/source'
import { useSpec } from '@/state/spec'

/**
 * 3.4 出厂包灰显 + 官方可选包，**两张独立卡片**：
 * - 3. 出厂软件包（`factory-package-card`）
 * - 4. 定制软件包（`custom-package-card`）
 *
 * 拆卡的原因很实际：两边信息量都很大（出厂包上百个 chip、已选包带版本与告警），
 * 挤在半栏里滚动区很浅，谁都读不清。拆开后每张卡整幅宽度都归自己用。
 *
 * 两块数据来自不同接口，作用不同，别混：
 * - 出厂包：`GET /api/device` 的 `factory_packages`（灰显、不可取消）。固件里本来就有，
 *   再往 `PACKAGES=` 里写一遍没意义；ImageBuilder 是"叠加"语义，重复写不会出错但会误导用户。
 * - 可选包：`GET /api/packages/search`，候选集严格绑定 (version, arch)，而且后端**已经把出厂包剔掉了**。
 *
 * 包索引按 (version, arch) 一份，首次建索引要下载该 arch 全部 feed（实测 25.12.2/mips_24kc 是
 * 5 个 feed、10045 个包、约 40 s）。所以选完机型就后台 `POST /api/packages/index` 预热，
 * 用户在搜索框看到的现象由这次预热的结果决定，而不是让他干等一次不知所谓的转圈。
 * 预热只由「定制软件包」这张卡发起（出厂卡不需要索引，也不该跟着转）。
 */
/**
 * 选包。`source` 只传到"定制包"那张卡（出厂包来自 `useDeviceDetail()`，那边已按源取）。
 *
 * 为什么必须分源：候选包名列表就是该源的包索引。实测 ImmortalWrt 有
 * `default-settings-chn`、`luci-app-attendedsysupgrade`，OpenWrt 上没有 ——
 * 混在一起会出现"搜索得到、加得进、构建时找不到包"。
 */
export function PackagePicker({ source }: { source: Source }) {
  return (
    <>
      <FactoryPackageCard />
      <CustomPackageCard source={source} />
    </>
  )
}

// ------------------------------------------------------------------ 3. 出厂软件包

function FactoryPackageCard() {
  const { ready, device } = useDeviceDetail()
  const factory = device.data?.factory_packages ?? []

  if (!ready) {
    return (
      <Card data-testid="factory-package-card">
        <CardHeader>
          <CardTitle>3. 出厂软件包</CardTitle>
          <CardDescription>先选机型：出厂包清单按该机型的 arch 与子目标取。</CardDescription>
        </CardHeader>
      </Card>
    )
  }

  return (
    <Card data-testid="factory-package-card">
      <CardHeader>
        <CardTitle>3. 出厂软件包</CardTitle>
        <CardDescription>
          这一张卡只读：灰底的是固件自带的包，不能取消，也不用重复添加。分两组是因为来源不同 ——
          「镜像默认」来自 default_packages（同子目标机型都一样），「机型专属」来自 profiles.json 的 device_packages。
        </CardDescription>
      </CardHeader>
      <CardContent>
        <FactoryPackages
          total={device.data?.factory_package_count ?? factory.length}
          factory={factory}
          loading={device.loading || !device.data}
        />
      </CardContent>
    </Card>
  )
}

// ------------------------------------------------------------------ 4. 定制软件包

function CustomPackageCard({ source }: { source: Source }) {
  const { spec, patch } = useSpec()
  const { ready, device } = useDeviceDetail()
  // 套用配方时被告知“这个包现在官方没了”——不自动剔，但必须标出来（后端 apply 不替用户做决定）
  const { isMissingPackage } = useApplyResult()
  const arch = device.data?.arch_packages ?? ''

  // 版本串只用于展示（spec.packages 按后端契约只存包名）
  const [versions, setVersions] = useState<Record<string, string>>({})

  const factory = device.data?.factory_packages ?? []
  const factoryNames = useMemo(() => new Set(factory.map((p) => p.name)), [factory])
  const selected = spec.packages
  const kmodSelected = selected.filter(isKernelModule)

  // 坐标一变，上一个 arch 的版本串就没意义了（同一个包名在两个 arch 下版本可能不同）
  useEffect(() => {
    setVersions({})
  }, [spec.version, arch])

  const index = usePkgIndex(source, spec.version, arch)

  function add(pkg: PackageItem) {
    if (selected.includes(pkg.name)) return
    setVersions((prev) => ({ ...prev, [pkg.name]: pkg.version }))
    patch({ packages: [...selected, pkg.name] })
  }

  function remove(name: string) {
    patch({ packages: selected.filter((n) => n !== name) })
  }

  if (!ready) {
    return (
      <Card data-testid="custom-package-card">
        <CardHeader>
          <CardTitle>4. 定制软件包</CardTitle>
          <CardDescription>先选机型：可选包候选集按该机型的 arch 取。</CardDescription>
        </CardHeader>
      </Card>
    )
  }

  return (
    <Card data-testid="custom-package-card">
      <CardHeader>
        <CardTitle>4. 定制软件包</CardTitle>
        <CardDescription>
          这里加的包会写进构建命令的 <span className="font-mono">PACKAGES=</span>；候选范围限定 {SOURCE_LABEL[source]} 的
          arch <span className="font-mono">{arch || '—'}</span> 索引，已自动排除出厂包（换个源，包名集合就不同）。
        </CardDescription>
        <CardAction>
          {index.note ? (
            <Badge variant="secondary" data-testid="package-index-note">
              {index.note}
            </Badge>
          ) : null}
        </CardAction>
      </CardHeader>

      <CardContent className="space-y-3">
        <div className="space-y-1.5">
          <p className="text-sm font-medium">添加到固件的包</p>
          <PackageCombobox
            source={source}
            version={spec.version}
            target={spec.target}
            subtarget={spec.subtarget}
            arch={arch}
            selected={selected}
            indexing={index.running}
            firstTime={index.firstTime}
            onPick={add}
          />
          <p className="text-xs text-muted-foreground">
            搜索范围是当前版本 + 该机型 arch 的包索引，已自动排除出厂包；这里只显示包名和版本，没有描述。
          </p>
        </div>

        {selected.length > 0 ? (
          <div className="space-y-2" data-testid="selected-packages">
            <p className="text-xs text-muted-foreground">已选 {selected.length} 个</p>
            <ul className="flex flex-wrap gap-1.5">
              {selected.map((name) => {
                const gone = isMissingPackage(name)
                // 名字本身不合法（-htop / 带空格）：这种值会让构建"成功但结果不对"，标红说清为什么
                const bad = packageRuleErrors([name])[0]
                const danger = gone || Boolean(bad)
                return (
                  <li key={name}>
                    <span
                      className={
                        danger
                          ? 'inline-flex items-center gap-1.5 rounded-md border border-destructive bg-destructive/10 py-1 pr-1 pl-2 font-mono text-xs'
                          : 'inline-flex items-center gap-1.5 rounded-md border bg-muted/50 py-1 pr-1 pl-2 font-mono text-xs'
                      }
                      data-testid={`pkg-chip-${name}`}
                      data-missing={gone}
                      data-rule={bad?.code ?? ''}
                    >
                      <span>{name}</span>
                      {versions[name] ? <span className="text-muted-foreground">{versions[name]}</span> : null}
                      {gone ? <span className="text-destructive">官方已无此包</span> : null}
                      {bad ? (
                        <span className="text-destructive" data-testid={`pkg-rule-${name}`}>
                          [{bad.code}] {bad.message.slice(bad.message.indexOf('：') + 1) || '名字不合法'}
                        </span>
                      ) : null}
                      <button
                        type="button"
                        onClick={() => remove(name)}
                        aria-label={`移除 ${name}`}
                        className="rounded-sm p-0.5 hover:bg-muted-foreground/15"
                        data-testid={`pkg-remove-${name}`}
                      >
                        <X className="size-3" />
                      </button>
                    </span>
                  </li>
                )
              })}
            </ul>
            {kmodSelected.length > 0 ? (
              <p className="flex items-start gap-1.5 rounded-md border border-[var(--warn)]/40 bg-[var(--warn)]/10 px-2 py-1.5 text-xs" data-testid="package-kmod-warn">
                <TriangleAlert className="mt-0.5 size-3.5 shrink-0 text-[var(--warn)]" />
                <span>
                  含 {kmodSelected.length} 个内核模块包（{kmodSelected.join('、')}）。{KMOD_HINT}
                </span>
              </p>
            ) : null}
            {selected.some((n) => factoryNames.has(n)) ? (
              <p className="text-xs text-muted-foreground" data-testid="package-factory-overlap">
                其中 {selected.filter((n) => factoryNames.has(n)).join('、')} 其实已在出厂包里，加不加都一样。
              </p>
            ) : null}
          </div>
        ) : null}
      </CardContent>
    </Card>
  )
}

// ------------------------------------------------------------------ 出厂包列表（只读）

function FactoryPackages({
  total,
  factory,
  loading,
}: {
  total: number
  factory: { name: string; source: string }[]
  loading: boolean
}) {
  const [expanded, setExpanded] = useState(false)
  const imageDefault = factory.filter((p) => p.source === 'image_default')
  const deviceOwn = factory.filter((p) => p.source !== 'image_default')
  const shownImage = expanded ? imageDefault : imageDefault.slice(0, 12)

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <span className="font-medium">出厂包</span>
        <span className="font-mono text-muted-foreground" data-testid="factory-count">
          {loading ? '—' : total}
        </span>
        <Badge variant="secondary" data-testid="factory-group-image">
          镜像默认 {imageDefault.length}
        </Badge>
        <Badge variant="secondary" data-testid="factory-group-device">
          机型专属 {deviceOwn.length}
        </Badge>
      </div>

      {deviceOwn.length > 0 ? (
        <div className="space-y-1">
          <p className="text-xs font-medium text-muted-foreground">机型专属（{deviceOwn.length}）</p>
          <ul className="flex flex-wrap gap-1" data-testid="factory-group-list-device">
            {deviceOwn.map((p) => (
              <li key={`${p.source}:${p.name}`}>
                <FactoryChip name={p.name} title="机型专属包" />
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      <div className="space-y-1">
        <p className="text-xs font-medium text-muted-foreground">镜像默认（{imageDefault.length}）</p>
        {/* 整卡变宽了，滚动区跟着放宽；默认仍只列 12 个，其余靠「展开全部」 */}
        <ul className="flex max-h-56 flex-wrap gap-1 overflow-y-auto" data-testid="factory-group-list-image">
          {shownImage.map((p) => (
            <li key={`${p.source}:${p.name}`}>
              <FactoryChip name={p.name} title="镜像默认包" />
            </li>
          ))}
          {loading ? <li className="text-xs text-muted-foreground">读取机型详情…</li> : null}
        </ul>
        {imageDefault.length > 12 ? (
          <Button variant="ghost" size="sm" onClick={() => setExpanded((v) => !v)} data-testid="factory-toggle">
            {expanded ? '收起' : `展开全部 ${imageDefault.length} 个`}
          </Button>
        ) : null}
      </div>
    </div>
  )
}

function FactoryChip({ name, title }: { name: string; title: string }) {
  return (
    <span
      className="inline-block rounded border border-transparent bg-muted px-1.5 py-0.5 font-mono text-xs text-muted-foreground"
      data-testid={`factory-pkg-${name}`}
      title={title}
    >
      {name}
    </span>
  )
}

// ------------------------------------------------------------------ 可选包搜索

function PackageCombobox({
  source,
  version,
  target,
  subtarget,
  arch,
  selected,
  indexing,
  firstTime,
  onPick,
}: {
  source: Source
  version: string
  target: string
  subtarget: string
  arch: string
  selected: string[]
  indexing: boolean
  firstTime: boolean
  onPick: (pkg: PackageItem) => void
}) {
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  const debounced = useDebounced(query.trim(), 250)
  const [items, setItems] = useState<PackageItem[]>([])
  const [total, setTotal] = useState<number | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<ApiError | null>(null)

  const ready = open && Boolean(version && target && subtarget) && debounced.length > 0

  useEffect(() => {
    if (!ready) {
      setLoading(false)
      return
    }
    const ctrl = new AbortController()
    setLoading(true)
    setError(null)
    api
      .get<PackageSearchResponse>('/packages/search', { source, version, target, subtarget, q: debounced, limit: 30 }, ctrl.signal)
      .then((res) => {
        setItems(res.packages)
        setTotal(res.matched_total)
      })
      .catch((err: unknown) => {
        if ((err as Error)?.name === 'AbortError') return
        setError(err instanceof ApiError ? err : new ApiError(0, { code: 'internal_error', message: String(err) }))
        setItems([])
        setTotal(null)
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setLoading(false)
      })
    return () => ctrl.abort()
  }, [ready, source, version, target, subtarget, debounced])

  // 换 arch / 换机型：清掉上一次的候选，否则会看到别的 arch 的包版本
  useEffect(() => {
    setItems([])
    setTotal(null)
    setError(null)
  }, [arch])

  // matched_total 是索引命中数、不剔出厂包；packages 已剔。两者不一致是后端有意为之，
  // 但用户看到的是"命中 1 个却一条都没显示"，所以这种情况单独说清楚。
  const allInFactory = !loading && !error && items.length === 0 && (total ?? 0) > 0

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          variant="outline"
          role="combobox"
          aria-expanded={open}
          disabled={!version || !target || !subtarget}
          data-testid="package-combo"
          className="w-full justify-between font-normal"
        >
          <span className="truncate text-muted-foreground">
            {version && target && subtarget ? '搜索要安装的包，例如 curl / wpad / luci-app…' : '先选机型'}
          </span>
          {loading ? <Loader2 className="size-4 shrink-0 animate-spin" /> : <ChevronsUpDown className="size-4 shrink-0 opacity-50" />}
        </Button>
      </PopoverTrigger>
      <PopoverContent className="w-(--radix-popover-trigger-width) min-w-96 p-0" align="start">
        {/* 过滤在后端：前端只拿得到本页 30 条，自己过滤会把"没下载到的包"误判成不存在 */}
        <Command shouldFilter={false}>
          <CommandInput placeholder="输入包名关键字" value={query} onValueChange={setQuery} />
          <CommandList>
            {loading && items.length === 0 ? (
              <div className="px-3 py-6 text-center text-sm text-muted-foreground" data-testid="package-search-loading">
                查询中…
              </div>
            ) : null}

            {!loading && error ? (
              <div className="px-3 py-4 text-sm" data-testid="package-search-error">
                <p className="text-destructive">
                  {error.code === 'not_indexed'
                    ? '这个架构的包索引还没建好'
                    : error.code === 'unknown_coordinate'
                      ? '机型坐标失效，请重新选择机型'
                      : `查询失败【${error.code}】`}
                </p>
                <p className="mt-1 text-muted-foreground">{error.message}</p>
              </div>
            ) : null}

            {!loading && !error && items.length === 0 ? (
              <CommandEmpty>
                {allInFactory ? (
                  <span data-testid="package-empty-hint">
                    索引里命中 {total} 个，但都已在出厂固件里，无需重复添加
                  </span>
                ) : debounced ? (
                  <span data-testid="package-empty-hint">
                    {arch} 的索引里没有匹配"{debounced}"的可安装包
                  </span>
                ) : (
                  <span data-testid="package-empty-hint">输入至少 2 个字符</span>
                )}
              </CommandEmpty>
            ) : null}

            {items.length > 0 ? (
              <CommandGroup data-testid="package-options">
                {items.map((p) => {
                  const picked = selected.includes(p.name)
                  return (
                    <CommandItem
                      key={p.name}
                      value={p.name}
                      disabled={picked}
                      onSelect={() => {
                        onPick(p)
                        setQuery('')
                      }}
                      data-testid={`package-option-${p.name}`}
                    >
                      <Check className={picked ? 'opacity-100' : 'opacity-0'} />
                      <span className="min-w-0 flex-1 truncate font-mono text-sm">{p.name}</span>
                      <span className="ml-2 shrink-0 font-mono text-xs text-muted-foreground">{p.version}</span>
                      {isKernelModule(p.name) ? (
                        <Badge variant="secondary" className="ml-2 shrink-0 gap-1 text-[10px]" data-testid="package-kmod-badge">
                          <TriangleAlert className="size-3" />
                          内核模块
                        </Badge>
                      ) : null}
                      <span className="ml-2 shrink-0 text-[10px] text-muted-foreground">{p.feed}</span>
                    </CommandItem>
                  )
                })}
              </CommandGroup>
            ) : null}
          </CommandList>
        </Command>
        {/* 索引没就绪时候选集是不全的，这条得一直在（放在 loading 块里会一闪就没，等于没说） */}
        {indexing && firstTime ? (
          <p className="border-t px-3 py-2 text-xs text-muted-foreground" data-testid="package-index-hint">
            正在首次建立 {arch} 的包索引（该 arch 的全部 feed 都要下载，约几十秒），现在搜到的结果可能不全
          </p>
        ) : null}
        {items.length > 0 && total !== null && total > items.length ? (
          <p className="border-t px-3 py-2 text-xs text-muted-foreground" data-testid="package-more-hint">
            共 {total} 个匹配，这里只显示前 {items.length} 个，请缩窄关键字
          </p>
        ) : null}
      </PopoverContent>
    </Popover>
  )
}

// ------------------------------------------------------------------ 包索引预热

interface IndexState {
  running: boolean
  /** 该 (version, arch) 以前没建过索引（meta-status 里没有 pkgindex:<arch> 条目） */
  firstTime: boolean
  note: string | null
}

/**
 * 选完机型（拿到 arch）就后台预热索引。
 *
 * 先读一次 `GET /api/meta-status` 判断这个 arch 有没有建过（kind=`pkgindex:<arch>`），
 * 因为“首次”和“命中缓存”差的是 40 秒和 40 毫秒：提前知道才能一开始就写“首次建立索引”，
 * 而不是先说一句含糊的“准备中”、完事又改口。预热本身照旧发，前端不自己判断“该不该预热”。
 */
function usePkgIndex(source: Source, version: string, arch: string): IndexState {
  const [running, setRunning] = useState(false)
  const [firstTime, setFirstTime] = useState(false)
  const [note, setNote] = useState<string | null>(null)

  useEffect(() => {
    if (!version || !arch) {
      setRunning(false)
      setFirstTime(false)
      setNote(null)
      return
    }
    let cancelled = false
    const ctrl = new AbortController()

    api
      .get<MetaStatusResponse>('/meta-status', { source, version }, ctrl.signal)
      .then((res) => {
        if (cancelled) return
        const built = res.entries.some((e) => e.kind === `pkgindex:${arch}`)
        setFirstTime(!built)
        setNote(built ? null : `首次建立 ${arch} 的包索引（约几十秒）…`)
      })
      .catch(() => {
        /* 状态读不到不影响预热本身，文案维持中性 */
      })

    setRunning(true)
    api
      .post<PackageIndexResponse>('/packages/index', undefined, { source, version, arch }, ctrl.signal)
      .then((res) => {
        if (cancelled) return
        // 分两条路读：后端 cached 命中时只回 {count, cached}，
        // 直接读 res.feeds.length 会抛 TypeError（被下面的 catch 变成“预热失败”报给用户）。
        if (res.cached) {
          setNote(null)
          return
        }
        const failed = res.failed_feeds ?? []
        setNote(
          failed.length > 0
            ? `部分 feed 抓取失败：${failed.map((f) => f.feed).join('、')}，候选可能不全`
            : `包索引已建好：${res.count} 个包 / ${res.feeds?.length ?? 0} 个 feed`,
        )
      })
      .catch((err: unknown) => {
        if (cancelled || (err as Error)?.name === 'AbortError') return
        const e = err as ApiError
        setNote(e?.code === 'not_indexed' ? null : `包索引预热失败【${e?.code ?? 'unknown'}】：${e?.message ?? String(err)}`)
      })
      .finally(() => {
        if (!cancelled) setRunning(false)
      })
    return () => {
      cancelled = true
      ctrl.abort()
    }
  }, [source, version, arch])

  return { running, firstTime, note }
}
