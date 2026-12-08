import { useEffect, useMemo, useState } from 'react'
import { Check, ChevronDown, ChevronRight, ChevronsUpDown, Loader2, TriangleAlert, X } from 'lucide-react'

import { api, ApiError } from '@/api/client'
import type {
  MetaStatusResponse,
  CommonPackagesStateResponse,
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
import { INDEX_PARTIAL_HINT, chipAction, commonChips, commonStats, statsLine } from '@/lib/common-packages'
import { i18nWarningMessage, noteTitle, zhText } from '@/lib/pkg-i18n'
import { usePkgI18nStatus, usePkgZhLookup } from '@/lib/usePkgI18n'
import { useCollapsedFlag } from '@/lib/ui-prefs'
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
      <PkgI18nWarningBar />
      <FactoryPackageCard />
      <CustomPackageCard source={source} />
    </>
  )
}

// ------------------------------------------------------------------ 中文名数据源告警条

/**
 * 中文名抓取失败时的显式告警（用户点名要的"别静默"）。
 *
 * 为什么值得占一条横幅：中文名拿不到时界面回退英文，**功能完全正常** —— 如果什么都不说，
 * 用户只会觉得"中文名怎么没了"，不知道是数据源挂了、还是自己没配 .env、还是上游改格式了。
 * 这条横幅把后端的 `last_error` 原文端出来，并给一个「重试」手动触发抓取。
 *
 * 它读的是 `GET /api/packages/i18n/status` 的 `last_error`：非空才渲染，成功抓取后自动消失。
 * 正常时（有版本、没报错）整条不出现，不制造"狼来了"。
 */
function PkgI18nWarningBar() {
  const status = usePkgI18nStatus()
  const [retrying, setRetrying] = useState(false)
  // version 一起传：告警条要区分"从没抓到（只显示英文）"和"有旧数据但更新失败（显示旧中文）"，
  // 后者若误说"回退英文"会让用户困惑。status.data 里本来就带着 version。
  const msg = i18nWarningMessage({ lastError: status.data?.last_error, version: status.data?.version })
  if (!msg) return null

  // 重试按钮的 disabled 还要看 status.updating：后端可能正在后台抓（启动/定时刷新），
  // 这时再点手动更新会吃 409，不如直接把按钮灰掉。
  return (
    <div
      className="flex items-start gap-1.5 rounded-md border border-[var(--warn)]/40 bg-[var(--warn)]/10 px-2 py-1.5 text-xs"
      data-testid="pkg-i18n-warn"
    >
      <TriangleAlert className="mt-0.5 size-3.5 shrink-0 text-warn-foreground" />
      <span className="min-w-0 flex-1">{msg}</span>
      <Button
        variant="outline"
        size="sm"
        className="h-auto shrink-0 px-2 py-0.5 text-xs"
        disabled={retrying || status.data?.updating === true}
        onClick={() => {
          setRetrying(true)
          api
            .post('/packages/i18n/update')
            .then(() => status.refresh())
            // 重试也失败不弹错：refresh 会把最新的 last_error 带回来，横幅文案会更新
            .catch(() => status.refresh())
            .finally(() => setRetrying(false))
        }}
        data-testid="pkg-i18n-retry"
      >
        {retrying ? '更新中…' : '重试'}
      </Button>
    </div>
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
  // 已选包只是名字列表（spec.packages 按后端契约不存 zh），中文名要拿名字去批量问一次。
  // 查不到（miss / 后端没升级 / 网络失败）就是空 map，chip 只显示英文原名，不影响任何功能。
  const zhMap = usePkgZhLookup(selected)

  // 坐标一变，上一个 arch 的版本串就没意义了（同一个包名在两个 arch 下版本可能不同）
  useEffect(() => {
    setVersions({})
  }, [spec.version, arch])

  const index = usePkgIndex(source, spec.version, arch, spec.target, spec.subtarget)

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
        {/* 「常用包」快捷区排在最前：它的用法就是"先点几个，再去搜索框补漏"，
            放在最后要滚过一屏已选 chip 才看到（plans/feat-ui-collapse-common-pkgs-and-sticky-save §1）。
            换序只动 JSX 顺序与分隔线：常用包区自己拉 /api/packages/common-state，
            与搜索框的 /api/packages/search 互不依赖。 */}
        <CommonPackagesArea source={source} retryTick={index.tick} />

        <div className="space-y-1.5 border-t pt-3">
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
                // 中文名（lookup 查的，miss 是 null）：只内联显示，note 走 hover title
                const zh = zhText(zhMap[name]?.zh)
                const note = noteTitle(zhMap[name]?.note)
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
                      title={note ?? undefined}
                    >
                      <span>
                        {name}
                        {zh ? <span className="ml-1 font-sans text-muted-foreground">{zh}</span> : null}
                      </span>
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

// ------------------------------------------------------------------ 「常用包」快捷区

/**
 * 常用包快捷区（plans/feat-common-packages.md §7）。
 *
 * 它解决的是一个很具体的重复劳动：每次构建都要在搜索框里把 `luci-app-ttyd`、
 * `curl`、`kmod-nft-fullcone` 这几个包重新搜一遍、点一遍。清单本身在设置页维护
 * （每源一份、不分版本），这里只负责"按当前机型显示哪些能点、点一下就加一个"。
 *
 * 两条判断规则（决策 5 / 16）值得写在代码旁边，因为它们决定了界面会不会骗人：
 * - **feed（arch 级）索引没就绪 → 整块置灰**。这时候连"包在不在"都判不了，
 *   把 58 个 chip 全点亮让用户乱点，等于让他承担"构建到 make image 阶段才失败"的代价。
 * - **kmods / 机型专属索引挂了 → 不置灰**，只有那一类 chip 带「未校验」。
 *   少一类索引就让整块锁死，用户看到的是"工具坏了"，而事实是"kmod 我判不了"。
 *
 * 一次只加一个（决策 14）：没有「全部添加」按钮。全加会把 58 个包塞进 `PACKAGES=`，
 * 其中必然有几个与当前机型冲突（`autocore` 就不是每个机型都编），
 * 而"哪些其实不该加"这件事后端也判不准（出厂包判据是近似的）。
 *
 * 它在卡片里排在「添加到固件的包」之前（清单是入口，搜索框是补漏）。
 * 整块可折叠：默认展开，折叠状态按源记在 localStorage（`lib/ui-prefs`）。
 * 折叠只影响显示，不影响取数 —— common-state 照旧请求，
 * 否则"折叠时索引建好了"再展开会看到一片空白；折叠态下标题行保留
 * 一行统计摘要（`statsLine`）+「刷新状态」，收起来也不至于什么信号都没了。
 */
function CommonPackagesArea({ source, retryTick }: { source: Source; retryTick: number }) {
  const { spec, patch } = useSpec()
  const { ready, device } = useDeviceDetail()
  const [note, setNote] = useState<string | null>(null)
  const [collapsed, setCollapsed] = useCollapsedFlag(source)

  const version = spec.version
  const target = spec.target
  const subtarget = spec.subtarget
  // 出厂包判据里的"机型专属"那半份来自 profiles.json 的 device_packages，按 profile_key 取
  const profileKey = device.data?.profile_key ?? ''
  const selected = spec.packages
  // 坐标 + profile 变了，旧答案必须整份作废：三类索引里有两类按子目标存，
  // 换机型后还显示上一个子目标的判定，就是拿 mt7620 的结论去回答 mt7621。
  const coordKey = `${source}|${version}|${target}|${subtarget}|${profileKey}`
  // 一次抓取的结果与它属于哪组坐标绑在一起存，界面就不会读到"坐标已经变了但答案还是旧的"
  const [fetched, setFetched] = useState<{ key: string; res: CommonPackagesStateResponse | null; err: string | null } | null>(null)

  useEffect(() => {
    // 机型没定位（没有 target/subtarget）时不取状态：三类索引里有两类是按子目标存的，
    // 坐标不全时问出来的"不存在"是假红，所以连问都不问。
    if (!ready || !version || !target || !subtarget) return
    let cancelled = false
    const ctrl = new AbortController()
    api
      .get<CommonPackagesStateResponse>(
        '/packages/common-state',
        { source, version, target, subtarget, profile: profileKey },
        ctrl.signal,
      )
      .then((res) => {
        if (cancelled) return
        setFetched({ key: coordKey, res, err: null })
      })
      .catch((err: unknown) => {
        if (cancelled || (err as Error)?.name === 'AbortError') return
        const e = err as ApiError
        setFetched({ key: coordKey, res: null, err: `${e?.code ?? 'unknown'}：${e?.message ?? String(err)}` })
      })
    return () => {
      cancelled = true
      ctrl.abort()
    }
    // retryTick：包索引预热结束时 +1。预热刚把索引建好，这一块的判据才从"未校验"变成"能判"；
    // 不做这个联动，用户就得刷新整个页面才能看到常用包区解锁。
  }, [ready, source, version, target, subtarget, profileKey, coordKey, retryTick])

  const state = fetched?.key === coordKey ? fetched.res : null
  const loadErr = fetched?.key === coordKey ? fetched.err : null
  const feedStatus = state?.index?.feed?.status ?? 'missing'
  // 还没拿到当前坐标的答案 = 一个都判不了 → 整块不能点（决策 5）
  const blocked = state === null || feedStatus !== 'ok'
  const chips = commonChips(state, selected, blocked)
  const stats = commonStats(chips)
  const partial = state
    ? (['target', 'kmods'] as const).filter((k) => state.index?.[k]?.status !== 'ok')
    : []
  const conflicts = chips.filter((c) => c.conflict)

  function clickChip(chip: (typeof chips)[number]) {
    const act = chipAction(chip)
    if (act.add) {
      // 追加到末尾：顺序就是用户点击的顺序，构建日志里也按这个顺序读
      patch({ packages: [...spec.packages, chip.name] })
    }
    setNote(act.note)
  }

  return (
    <div className="space-y-1.5" data-testid="common-packages">
      <div className="flex flex-wrap items-center gap-2">
        {/* 整行标题都是点击区：只放一个小箭头的点击面积太小 */}
        <button
          type="button"
          onClick={() => setCollapsed(!collapsed)}
          aria-expanded={!collapsed}
          aria-controls="common-packages-body"
          data-testid="common-packages-toggle"
          className="-ml-1 flex items-center gap-1 rounded px-1 text-sm font-medium hover:bg-accent"
        >
          {collapsed ? <ChevronRight className="size-4" /> : <ChevronDown className="size-4" />}
          常用包
        </button>
        {collapsed ? (
          state ? (
            <span className="text-xs text-muted-foreground" data-testid="common-packages-summary">
              {statsLine(stats)}
            </span>
          ) : null
        ) : (
          <span className="text-xs text-muted-foreground">
            这份清单在设置页维护（每个源一份、不分版本），点一个加一个
          </span>
        )}
        <Button
          variant="outline"
          size="sm"
          className="ml-auto h-auto px-2 py-0.5 text-xs"
          data-testid="common-packages-refresh"
          onClick={() => {
            // 重新问一次状态：索引刚建好、或刚从设置页改了清单回来，都能靠它刷新，
            // 不用刷整个页面（刷页面会把 spec 草稿一起丢掉）
            if (!version || !target || !subtarget) return
            api
              .get<CommonPackagesStateResponse>('/packages/common-state', {
                source,
                version,
                target,
                subtarget,
                profile: profileKey,
              })
              .then((res) => {
                setFetched({ key: coordKey, res, err: null })
              })
              .catch((err: unknown) => setFetched({ key: coordKey, res: null, err: String((err as ApiError)?.message ?? err) }))
          }}
        >
          刷新状态
        </Button>
      </div>

      {collapsed ? null : (
        <div id="common-packages-body" className="space-y-1.5">
        {loadErr ? (
          <p className="text-xs text-destructive" data-testid="common-packages-error">
            读不到常用包状态：{loadErr}
          </p>
        ) : null}

        {!state && !loadErr ? (
          <p className="text-xs text-muted-foreground" data-testid="common-packages-loading">
            正在按当前机型判断这些常用包能不能加…
          </p>
        ) : null}

        {blocked && state ? (
          <p className="text-xs text-muted-foreground" data-testid="common-packages-blocked">
            这个版本的包索引还没建好（当前状态 <span className="font-mono">{feedStatus}</span>），
            现在无法判断某个包在不在，所以这一块先不能点。等包索引建好后点「刷新状态」。
          </p>
        ) : null}

        {state?.list.empty ? (
          <p className="text-xs text-muted-foreground" data-testid="common-packages-empty">
            当前源的常用包清单是空的：去「设置 → 常用包清单」填，或在 <code>.env</code> 里配一份并重启容器。
          </p>
        ) : null}

        {chips.length > 0 ? (
          <div className="flex flex-wrap gap-1" data-testid="common-packages-chips">
            {chips.map((c) => (
              <button
                key={c.name}
                type="button"
                onClick={() => clickChip(c)}
                // 已选中的 chip 再点**不取消**（决策 14：删包走上面的 X），
                // 但视觉上必须显示它是选中态，否则用户会以为"点了没生效"
                aria-pressed={c.selected}
                title={c.hint}
                data-testid={`common-chip-${c.name}`}
                data-state={c.state}
                data-selected={c.selected}
                data-badge={c.badge}
                className={
                  c.selected
                    ? 'inline-flex items-center gap-1 rounded-md border border-primary bg-primary/10 px-2 py-1 font-mono text-xs'
                    : c.clickable
                      ? 'inline-flex items-center gap-1 rounded-md border px-2 py-1 font-mono text-xs hover:bg-accent'
                      : 'inline-flex cursor-not-allowed items-center gap-1 rounded-md border border-dashed px-2 py-1 font-mono text-xs text-muted-foreground opacity-60'
                }
              >
                {c.selected ? <Check className="size-3" /> : null}
                <span>
                  {c.name}
                  {zhText(c.zh) ? <span className="ml-1 font-sans text-muted-foreground">{zhText(c.zh)}</span> : null}
                </span>
                {c.badge ? <span className="text-[10px] text-muted-foreground">[{c.badge}]</span> : null}
              </button>
            ))}
          </div>
        ) : null}

        <div className="space-y-1" data-testid="common-packages-note">
          {state ? <p className="text-xs text-muted-foreground">{statsLine(stats)}</p> : null}
          {note ? <p className="text-xs" data-testid="common-packages-last-action">{note}</p> : null}
          {partial.length > 0 ? (
            <p className="text-xs text-muted-foreground" data-testid="common-packages-partial">
              {INDEX_PARTIAL_HINT}
              （没就绪的：{partial.join('、')}）
              {state?.index?.kmods?.dir ? (
                <>
                  ，内核模块目前用的是内核目录 <span className="font-mono">{state.index.kmods.dir}</span>
                </>
              ) : null}
            </p>
          ) : null}
          {state?.arch_error ? (
            <p className="text-xs text-muted-foreground" data-testid="common-packages-arch-error">
              {state.arch_error}
            </p>
          ) : null}
          {conflicts.length > 0 ? (
            <p className="text-xs" data-testid="common-packages-conflicts">
              {conflicts.map((c) => `${c.name} 与出厂的 ${c.conflict} 冲突`).join('；')}
              ：常用包这里只能加包，换掉它要在上面的「追加或移除」里手填
              {conflicts.map((c) => (
                <span key={c.conflict} className="font-mono">
                  -{c.conflict}
                </span>
              ))}{' '}
              这类减包项。
            </p>
          ) : null}
          {state ? (
            <p className="text-xs text-muted-foreground">
              「已在出厂」的判据是官方 profiles.json 的 <span className="font-mono">{state.factory_basis}</span>（{state.factory_count} 个），
              是近似值：真实镜像还有一层依赖，所以灰显不代表"加了它一定没用"。
            </p>
          ) : null}
        </div>
        </div>
      )}
    </div>
  )
}

// ------------------------------------------------------------------ 出厂包列表（只读）

function FactoryPackages({
  total,
  factory,
  loading,
}: {
  total: number
  factory: { name: string; source: string; zh?: string | null; note?: string | null }[]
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
                <FactoryChip name={p.name} zh={p.zh} note={p.note} groupTitle="机型专属包" />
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
              <FactoryChip name={p.name} zh={p.zh} note={p.note} groupTitle="镜像默认包" />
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

/**
 * 出厂包 chip（灰显、只读）。中文名内联在包名后，note 走 hover title。
 *
 * title 的取值：有 note 用 note（上游的补充说明），没有就退回分组标签（"机型专属包"等）——
 * 分组标签是原来就有的 hover 信息，note 多半为空，直接换成 note 会让大多数 chip 失去 hover 提示。
 */
function FactoryChip({ name, zh, note, groupTitle }: { name: string; zh?: string | null; note?: string | null; groupTitle: string }) {
  const zhVal = zhText(zh)
  return (
    <span
      className="inline-block rounded border border-transparent bg-muted px-1.5 py-0.5 font-mono text-xs text-muted-foreground"
      data-testid={`factory-pkg-${name}`}
      title={noteTitle(note) ?? groupTitle}
    >
      {name}
      {zhVal ? <span className="ml-1 font-sans">{zhVal}</span> : null}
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
                      {/* 中文名内联在包名后（miss 是 null 就不渲染），note 走 hover title */}
                      <span className="min-w-0 flex-1 truncate font-mono text-sm" title={noteTitle(p.note) ?? undefined}>
                        {p.name}
                        {zhText(p.zh) ? <span className="ml-1.5 font-sans text-xs text-muted-foreground">{zhText(p.zh)}</span> : null}
                      </span>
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
  /** 每次预热结束 +1：「常用包」区据此重取状态（索引刚建好，判据才从「未校验」变成「能判」） */
  tick: number
}

/**
 * 选完机型（拿到 arch）就后台预热索引。
 *
 * 先读一次 `GET /api/meta-status` 判断这个 arch 有没有建过（kind=`pkgindex:<arch>`），
 * 因为“首次”和“命中缓存”差的是 40 秒和 40 毫秒：提前知道才能一开始就写“首次建立索引”，
 * 而不是先说一句含糊的“准备中”、完事又改口。预热本身照旧发，前端不自己判断“该不该预热”。
 * 机型坐标（target + subtarget）都拿到了就一起带上：后端会顺手抓**机型专属仓库**和
 * **内核模块仓库**这两类小索引（实测 3.6 KB + 49 KB，不到 1 秒；跟 40 秒的 feed 索引不是一个量级）。
 * 挂在同一个预热请求里、而不是单独做一套"正在抓取"的加载态，是因为为一次不到 1 秒的请求
 * 做转圈只会让界面多一个看不清的东西；它失败时这里多说一句话就够了（决策 8）。
 */
function usePkgIndex(source: Source, version: string, arch: string, target: string, subtarget: string): IndexState {
  const [running, setRunning] = useState(false)
  const [firstTime, setFirstTime] = useState(false)
  const [note, setNote] = useState<string | null>(null)
  const [tick, setTick] = useState(0)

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
    const query: Record<string, string> = { source, version, arch }
    // 两个坐标必须成对给出：后端只在它们同时非空时才去抓那两类按机型的索引
    if (target && subtarget) {
      query.target = target
      query.subtarget = subtarget
    }
    api
      .post<PackageIndexResponse>('/packages/index', undefined, query, ctrl.signal)
      .then((res) => {
        if (cancelled) return
        // 分两条路读：后端 cached 命中时只回 {count, cached}，
        // 直接读 res.feeds.length 会抛 TypeError（被下面的 catch 变成“预热失败”报给用户）。
        // 带了机型坐标时后端走另一条分支：顶层没有 cached，缓存标志在 scopes[] 的 feed 那一项里。
        const feedScope = (res.scopes ?? []).find((s) => s.scope === 'feed')
        if (res.cached || feedScope?.cached) {
          setNote(null)
          return
        }
        const failed = res.failed_feeds ?? []
        // 机型专属 / 内核模块索引抓取失败**不改 feed 索引的成败**：搜索照常可用，
        // 只有 kmod 那一类在「常用包」区标「未校验」（决策 16）。
        const badScopes = (res.scopes ?? []).filter((s) => s.scope !== 'feed' && s.status !== 'ok')
        setNote(
          failed.length > 0
            ? `部分 feed 抓取失败：${failed.map((f) => f.feed).join('、')}，候选可能不全`
            : badScopes.length > 0
              ? `包索引已建好（${res.count} 个包）；${badScopes.map((s) => (s.scope === 'kmods' ? '内核模块' : '机型专属'))}仓库抓取失败，那些包会标「未校验」`
            : `包索引已建好：${res.count} 个包 / ${res.feeds?.length ?? 0} 个 feed`,
        )
      })
      .catch((err: unknown) => {
        if (cancelled || (err as Error)?.name === 'AbortError') return
        const e = err as ApiError
        setNote(e?.code === 'not_indexed' ? null : `包索引预热失败【${e?.code ?? 'unknown'}】：${e?.message ?? String(err)}`)
      })
      .finally(() => {
        if (!cancelled) {
          setRunning(false)
          // 预热结束（成功或失败都算）：常用包区据此重取一次状态。
          // 不联动的话，首次建完索引后用户看到的还是整块"索引没建好"，只能刷整页。
          setTick((t) => t + 1)
        }
      })
    return () => {
      cancelled = true
      ctrl.abort()
    }
  }, [source, version, arch, target, subtarget])

  return { running, firstTime, note, tick }
}
