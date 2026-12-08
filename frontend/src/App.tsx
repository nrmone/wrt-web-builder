import { useCallback, useEffect, useRef, useState } from 'react'
import { Activity, Hammer } from 'lucide-react'

import { api } from '@/api/client'
import type { BuildsResponse, HealthResponse } from '@/api/types'
import { BuildPage } from '@/components/BuildPage'
import { SettingsPage } from '@/components/SettingsPage'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { fmtTime } from '@/lib/format'
import { SOURCE_HINT, SOURCE_LABEL, otherSource, type Source } from '@/lib/source'
import { useApi } from '@/lib/useApi'

/**
 * 三个视图：ImmortalWrt 构建 / OpenWrt 构建 / 设置。
 *
 * 两个构建页共用 `BuildPage`（只是 `source` 不同），设置页只有一份 ——
 * 设置里绝大多数项（SSH、缓存上限、保留策略）对两个源是同一件事，
 * 复制两份就会有两份不同的值，构建时到底听谁的说不清。
 *
 * 视图切换用 hash（`#tab=openwrt`），仍然不引 router：只有三个视图，
 * 引 router 要多维护一套 URL 规则，而 `?build=<id>` 已经在 search 里了，
 * 两者要能同时存在（hash 与 search 天然互不干扰）。
 * 代价说清楚：hash 不是正式路由，没有嵌套/参数解析。三个视图之内用不上那些。
 */
type Tab = Source | 'settings'

const BUILD_TABS: readonly Source[] = ['immortalwrt', 'openwrt']

/** 读 hash 里的 tab；写错了或没有就当没有（不报错，落到当前/默认视图）。 */
function hashTab(): Tab | null {
  const raw = new URLSearchParams(window.location.hash.replace(/^#/, '')).get('tab')
  if (raw === 'settings' || raw === 'immortalwrt' || raw === 'openwrt') return raw
  return null
}

function writeHash(tab: Tab): void {
  const url = new URL(window.location.href)
  url.hash = `tab=${tab}`
  // pushState：浏览器后退键能回到上一个视图。用 replaceState 的话"切到 OpenWrt 页"
  // 在历史里不存在，误点一次标签就回不去刚才那条构建的页面。
  window.history.pushState(null, '', url.toString())
}

export default function App() {
  const [tab, setTab] = useState<Tab>(() => hashTab() ?? 'immortalwrt')
  // 设置页退出后回到哪一页：默认 ImmortalWrt（改名前只有一个构建页，行为不变）
  const [lastBuildTab, setLastBuildTab] = useState<Source>(() => (hashTab() === 'openwrt' ? 'openwrt' : 'immortalwrt'))

  const go = useCallback((next: Tab) => {
    writeHash(next)
    setTab(next)
    if (next !== 'settings') setLastBuildTab(next)
  }, [])

  // 手改地址栏、点浏览器前进/后退都走这里（pushState 不触发 hashchange，
  // 但前进后退改 hash 会触发，两条路都覆盖到）
  useEffect(() => {
    const onHash = () => {
      const t = hashTab()
      if (t) {
        setTab(t)
        if (t !== 'settings') setLastBuildTab(t)
      }
    }
    window.addEventListener('hashchange', onHash)
    return () => window.removeEventListener('hashchange', onHash)
  }, [])

  return (
    <div className="min-h-dvh bg-muted/40">
      <Header tab={tab} onGo={go} />
      <main className="mx-auto max-w-6xl space-y-4 px-4 py-6">
        {tab === 'settings' ? (
          <SettingsPage onExit={() => go(lastBuildTab)} />
        ) : (
          // key：切源必须整棵子树重建（Provider 里存的是这一页的表单/机型/套用状态）
          <BuildPage key={tab} source={tab} />
        )}
      </main>
    </div>
  )
}

function Header({ tab, onGo }: { tab: Tab; onGo: (t: Tab) => void }) {
  const health = useApi<HealthResponse>('/health')
  // 把 header 实测高度写进 CSS 变量 `--app-header-h`，设置页的固定保存行据此贴到它下沿。
  // 必须测而不是写死数字：header 里是 flex-wrap，页签 / 健康徽章 / 跨页提示在窄屏会换成两行，
  // 高度从约 56 px 变成 100 px 以上；写死 offset 一旦对上换行的宽度，
  // 要么固定行被 header 压住半截，要么中间露缝、卡片从缝里穿过去。
  const headerRef = useRef<HTMLElement>(null)
  useEffect(() => {
    const el = headerRef.current
    if (!el) return
    const setVar = () => document.documentElement.style.setProperty('--app-header-h', `${el.offsetHeight}px`)
    setVar() // 首帧同步测一次，不等 RO 回调
    if (typeof ResizeObserver === 'undefined') return // 老浏览器：--app-header-h 留缺省 0，设置页兜底成"贴视口顶"
    const ro = new ResizeObserver(setVar)
    ro.observe(el)
    return () => {
      ro.disconnect()
      document.documentElement.style.removeProperty('--app-header-h')
    }
  }, [])
  const source = tab === 'settings' ? null : tab
  const otherQueue = useOtherQueue(tab)
  // 设置页不挂这条提示（这一页没有"另一页"的概念，两个源都在下面的只读区里列着）
  const other = source ? otherSource(source) : null
  // queue 是全局快照，所以要按 running.source / queued[].source 挑出**另一页**那一条；
  // 不挑的话本页正在跑的构建会被显示成"另一页在跑"。
  const runningElsewhere = other && otherQueue?.running?.source === other ? otherQueue.running : null
  const queuedElsewhere = other && otherQueue ? otherQueue.queued.filter((q) => q.source === other) : []

  const sourcesTitle = health.data?.sources
    ?.map((s) => `${s.label}：${s.base_url}${s.using_default ? '（内置默认）' : `（来自 ${s.env_key}）`}`)
    .join('\n')

  return (
    <header ref={headerRef} className="sticky top-0 z-10 border-b bg-background/95 backdrop-blur supports-[backdrop-filter]:bg-background/80">
      <div className="mx-auto flex max-w-6xl flex-wrap items-center gap-3 px-4 py-3">
        <Hammer className="size-5 text-primary" />
        <h1 className="text-base font-semibold">WRT 固件构建工具</h1>
        <span className="text-sm text-muted-foreground">
          {source ? SOURCE_HINT[source] : '设置对两个下载源共用；下载源本身在 .env 里配，这里只读'}
        </span>

        <div className="ml-auto flex flex-wrap items-center gap-2">
          {/* 跨页提示：队列是全局串行的，另一页有构建在跑时这一页也会排队。
              不说清楚的话，用户看着"排队中"会以为这一页卡住了。 */}
          {runningElsewhere && other ? (
            <Badge variant="outline" className="border-warn/60 bg-warn/15 text-warn-foreground" data-testid="other-source-running">
              另一页（{SOURCE_LABEL[other]}）正在构建 {runningElsewhere.version} {runningElsewhere.target}/
              {runningElsewhere.subtarget}
              {runningElsewhere.stage ? ` · ${runningElsewhere.stage}` : ''}
            </Badge>
          ) : queuedElsewhere.length > 0 && other ? (
            <Badge variant="outline" className="border-warn/60 bg-warn/15 text-warn-foreground" data-testid="other-source-queued">
              另一页（{SOURCE_LABEL[other]}）还有 {queuedElsewhere.length} 条排队
            </Badge>
          ) : null}

          <nav className="flex items-center gap-1" aria-label="视图切换">
            {BUILD_TABS.map((s) => (
              <Button
                key={s}
                variant={tab === s ? 'secondary' : 'ghost'}
                size="sm"
                onClick={() => onGo(s)}
                data-testid={`tab-${s}`}
              >
                {SOURCE_LABEL[s]} 构建
              </Button>
            ))}
            <Button
              variant={tab === 'settings' ? 'secondary' : 'ghost'}
              size="sm"
              onClick={() => onGo('settings')}
              // settings-open 是改名前就有的 testid（e2e 在用），保留不删
              data-testid="settings-open"
            >
              设置
            </Button>
          </nav>

          <Activity className="size-4 text-muted-foreground" />
          {health.loading ? (
            <Badge variant="secondary">连接后端中…</Badge>
          ) : health.error ? (
            <Badge variant="destructive">后端不可用：{health.error.message}</Badge>
          ) : (
            <Badge variant="outline" className="text-muted-foreground" title={sourcesTitle}>
              {health.data?.part} · 数据时间 {fmtTime(health.data?.time)}
            </Badge>
          )}
        </div>
      </div>
    </header>
  )
}

/**
 * 另一页那个源的队列快照（每 20 秒一次）。
 *
 * 为什么用 `GET /api/builds?source=…&limit=1` 而不是把两页的历史面板拼起来：
 * 响应里的 `queue` 是后端现算的**全局**快照（含 running/queued 各自的 source），
 * 自己扫列表数位次会把"位次变了"显示成 bug（docs/api.md §10 同一条约定）。
 * `limit=1` 是因为这里只要队列状态，列表由各自页面的历史面板去拉。
 *
 * 20 秒这个数：跨页提示是"顺带知道"级别的信息，比历史面板的 4 秒宽松得多；
 * 太频繁会让两页各打一次查询，纯浪费。
 */
function useOtherQueue(tab: Tab): BuildsResponse['queue'] | null {
  const other = tab === 'settings' ? null : otherSource(tab)
  // other 不变就不必重取（在两个构建页之间来回切会换 key，这才是要重取的情况）
  const [queue, setQueue] = useState<BuildsResponse['queue'] | null>(null)

  useEffect(() => {
    if (!other) return
    let stop = false
    let timer: number | null = null
    const tick = async () => {
      try {
        const res = await api.get<BuildsResponse>('/builds', { source: other, limit: 1 })
        if (!stop) setQueue(res.queue)
      } catch {
        // 这一条纯粹是提示，取不到就安静着，不要在页面上挂一条错误吓唬人
        if (!stop) setQueue(null)
      } finally {
        if (!stop) timer = window.setTimeout(tick, 20000)
      }
    }
    void tick()
    return () => {
      stop = true
      if (timer !== null) window.clearTimeout(timer)
    }
  }, [other])

  // 换页/进设置页时不额外清 state：上面那条查询会按新的 other 重取，
  // 中间那一帧就算留着旧数据，调用方也是按 `running.source === other` 挑的，不会显示错。
  return other ? queue : null
}
