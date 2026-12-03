import { useCallback, useState } from 'react'

import type { SpecProblem } from '@/api/types'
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
import type { Source } from '@/lib/source'
import { ApplyResultProvider } from '@/state/applyResult'
import { DeviceDetailProvider } from '@/state/device'
import { SpecProvider } from '@/state/spec'

/**
 * 构建页 —— ImmortalWrt 与 OpenWrt 两页**共用这一份布局**（计划里的决策 6）。
 *
 * 为什么不复制两份：两页的差别只有"从哪个站取数据"，卡片顺序、校验、提交流程完全一样。
 * 复制两份的下场是修一处漏一处 —— 比如后来给第三方包加缓存开关，另一份就会忘记加，
 * 而用户只在某一页遇到 bug，很难报清楚。
 *
 * `source` 从最外层传下去，一路到每个取数调用（`/versions`、`/targets`、`/packages/search`、
 * `POST /builds`）。不这样做会怎样：两页长得几乎一样，串了源之后构建是**成功**的，
 * 只是产物来自另一个站 —— 只能从文件名前缀反推，最难查。
 *
 * 调用方必须给 `<BuildPage key={source}>`：三个 Provider（草稿、机型详情、套用结果）
 * 存的都是"这一页的表单状态"，React 复用组件实例就会把另一页的状态带过来
 * （现象：在 ImmortalWrt 页选了 ath79/generic，切到 OpenWrt 页表单还留着，但机型列表已经换了）。
 */
export function BuildPage({ source }: { source: Source }) {
  return (
    <SpecProvider source={source}>
      <ApplyResultProvider>
        <BuildForm source={source} />
      </ApplyResultProvider>
    </SpecProvider>
  )
}

function BuildForm({ source }: { source: Source }) {
  // 后端打回的 field/code（thirdparty[0].url 等），交给对应卡片挂到行上
  const [backendIssues, setBackendIssues] = useState<SpecProblem[]>([])
  // 第 9 步刚提交的那条（实时视图在看它）：历史详情遇到同一条就不再挂第二条日志流
  const [liveBuild, setLiveBuild] = useState<string | null>(null)
  // 第 9/10 步跟着这条构建（产物区 + 历史详情）。初始值取 ?build=<id>：
  // 产物地址（含文件名）是个可以收藏 / 发给别人的链接，也让历史列表有一个现成的入口。
  // 这条链接可能落到"不是它那一源"的页面上（构建 ID 不带源信息），
  // 那种情况由 ArtifactPanel 顶部那条提示说清楚，不在这里跳转或隐藏。
  const [openBuild, setOpenBuild] = useState<string | null>(() => new URLSearchParams(window.location.search).get('build'))

  const openFromHistory = useCallback((id: string | null) => {
    setOpenBuild(id)
    const url = new URL(window.location.href)
    if (id) url.searchParams.set('build', id)
    else url.searchParams.delete('build')
    window.history.replaceState(null, '', url.toString())
  }, [])

  return (
    <>
      <VersionPicker source={source} />

      {/* 机型详情（arch、出厂包）机型摘要、包选择、第 7 步的机型提示都要用，在一处拉 */}
      <DeviceDetailProvider source={source}>
        <DevicePicker source={source} />
        <PackagePicker source={source} />

        <ThirdPartyEditor backendIssues={backendIssues} />

        <NetworkForm backendIssues={backendIssues} />

        {/* 第 7 步在配方之前：格式选择会影响后面产物区的样子，配方也要把它存进去。
            它也要机型详情（“本机型官方出不出 squashfs / ext4”），所以在 Provider 里面 */}
        <ImageFormatPanel backendIssues={backendIssues} />
      </DeviceDetailProvider>

      <RecipePanel source={source} onBackendIssues={setBackendIssues} />

      <BuildPanel
        source={source}
        onBackendIssues={setBackendIssues}
        onCreated={(id) => {
          setLiveBuild(id)
          openFromHistory(id) // 提交完就把产物区 / 历史详情切到这条
        }}
      />

      <ArtifactPanel source={source} buildId={openBuild} />

      <HistoryPanel source={source} openId={openBuild} onOpen={openFromHistory} liveId={liveBuild} />
    </>
  )
}
