import { useCallback, useState } from 'react'
import { Activity, Hammer } from 'lucide-react'

import type { HealthResponse, SpecProblem } from '@/api/types'
import { ArtifactPanel } from '@/components/ArtifactPanel'
import { BuildPanel } from '@/components/BuildPanel'
import { DevicePicker } from '@/components/DevicePicker'
import { HistoryPanel } from '@/components/HistoryPanel'
import { ImageFormatPanel } from '@/components/ImageFormatPanel'
import { NetworkForm } from '@/components/NetworkForm'
import { PackagePicker } from '@/components/PackagePicker'
import { RecipePanel } from '@/components/RecipePanel'
import { ThirdPartyEditor } from '@/components/ThirdPartyEditor'
import { VersionPicker } from '@/components/VersionPicker'
import { Badge } from '@/components/ui/badge'
import { fmtTime } from '@/lib/format'
import { useApi } from '@/lib/useApi'
import { ApplyResultProvider } from '@/state/applyResult'
import { DeviceDetailProvider } from '@/state/device'
import { SpecProvider } from '@/state/spec'

export default function App() {
  return (
    <SpecProvider>
      <ApplyResultProvider>
        <Shell />
      </ApplyResultProvider>
    </SpecProvider>
  )
}

function Shell() {
  const health = useApi<HealthResponse>('/health')
  // 后端打回的 field/code（thirdparty[0].url 等），交给对应卡片挂到行上
  const [backendIssues, setBackendIssues] = useState<SpecProblem[]>([])
  // 第 8 步刚提交的那条（实时视图在看它）：历史详情遇到同一条就不再挂第二条日志流
  const [liveBuild, setLiveBuild] = useState<string | null>(null)
  // 第 9/10 步跟着这条构建（产物区 + 历史详情）。初始值取 ?build=<id>：
  // 产物地址（含文件名）是个可以收藏 / 发给别人的链接，也让历史列表有一个现成的入口
  const [openBuild, setOpenBuild] = useState<string | null>(() => new URLSearchParams(window.location.search).get('build'))

  const openFromHistory = useCallback((id: string | null) => {
    setOpenBuild(id)
    const url = new URL(window.location.href)
    if (id) url.searchParams.set('build', id)
    else url.searchParams.delete('build')
    window.history.replaceState(null, '', url.toString())
  }, [])

  return (
    <div className="min-h-dvh bg-muted/40">
      <header className="sticky top-0 z-10 border-b bg-background/95 backdrop-blur supports-[backdrop-filter]:bg-background/80">
        <div className="mx-auto flex max-w-6xl items-center gap-3 px-4 py-3">
          <Hammer className="size-5 text-primary" />
          <h1 className="text-base font-semibold">ImmortalWrt 固件构建工具</h1>
          <span className="text-sm text-muted-foreground">选机型 → 配软件包 → 配网络 → 出固件</span>
          <div className="ml-auto flex items-center gap-2">
            <Activity className="size-4 text-muted-foreground" />
            {health.loading ? (
              <Badge variant="secondary">连接后端中…</Badge>
            ) : health.error ? (
              <Badge variant="destructive">后端不可用：{health.error.message}</Badge>
            ) : (
              <Badge variant="outline" className="text-muted-foreground">
                {health.data?.part} · 数据时间 {fmtTime(health.data?.time)}
              </Badge>
            )}
          </div>
        </div>
      </header>

      <main className="mx-auto max-w-6xl space-y-4 px-4 py-6">
        <VersionPicker />

        {/* 机型详情（arch、出厂包）机型摘要和包选择都要用，在一处拉 */}
        <DeviceDetailProvider>
          <DevicePicker />
          <PackagePicker />
        </DeviceDetailProvider>

        <ThirdPartyEditor backendIssues={backendIssues} />

        <NetworkForm backendIssues={backendIssues} />

        {/* 第 6 步在配方之前：格式选择会影响后面产物区的样子，配方也要把它存进去 */}
        <ImageFormatPanel backendIssues={backendIssues} />

        <RecipePanel onBackendIssues={setBackendIssues} />

        <BuildPanel
          onBackendIssues={setBackendIssues}
          onCreated={(id) => {
            setLiveBuild(id)
            openFromHistory(id) // 提交完就把产物区 / 历史详情切到这条
          }}
        />

        <ArtifactPanel buildId={openBuild} />

        <HistoryPanel openId={openBuild} onOpen={openFromHistory} liveId={liveBuild} />
      </main>
    </div>
  )
}
