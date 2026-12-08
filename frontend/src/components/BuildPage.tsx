import { useCallback, useState } from 'react'

import type { BuildDetail, SpecProblem } from '@/api/types'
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
import { adoptBuildId, buildParamFromSearch, ownerFromDetail } from '@/lib/deeplink'
import type { Source } from '@/lib/source'
import { useApi } from '@/lib/useApi'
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
  // 第 9/10/11 步跟着这条构建。两个来路，可信度不同（收口规则见 lib/deeplink.ts）：
  // - URL 的 ?build=（收藏 / 发给别人的深链）：只是候选，可能是另一页的构建。
  //   先拿详情接口问一次归属，确认属于本页才交给产物区 / 历史面板；属于另一页
  //   就永久当没有 —— **URL 原样保留**，切回原页会重新读到并自动接回。
  // - 本页自己的动作（刚提交 / 点了本页历史里的一行）：必然属于本页，直接生效。
  const [deep, setDeep] = useState<string | null>(() => buildParamFromSearch(window.location.search))
  const [manual, setManual] = useState<string | null>(null)

  // 归属校验：只对"有 URL 候选、且还没被本页动作替换"的那条发。
  // 详情接口（GET /api/builds/{id}）的 source 字段现成就有，不加接口、不改库。
  // 代价是挂载时多一次本地 SQLite 读的来回；不这样做的替代方案是让两个面板
  // 各自拿详情去判 —— 省这一次请求，但 BuildWatch 的日志流不等详情，另一页的
  // 日志会先流出来一半再被"追认"隐藏，用户会看到一闪而过的错误内容。
  const pendingCheck = deep !== null && deep !== manual ? deep : null
  const check = useApi<BuildDetail>(pendingCheck ? `/builds/${pendingCheck}` : '/builds', undefined, pendingCheck !== null)
  const owner = ownerFromDetail({
    pageSource: source,
    loading: check.loading,
    notFound: check.error?.status === 404,
    detailSource: check.data?.source ?? null,
  })
  // 真正交给下游的 id：校验没回来先当没有（空态，不闪别人的内容）；
  // 404 照旧交下去 —— 那是"这条不存在"，三句"读不到"文案保持现状。
  const openBuild = adoptBuildId({ candidate: manual ?? deep, owner, createdHere: manual !== null })

  const openFromHistory = useCallback((id: string | null) => {
    setManual(id)
    setDeep(id) // URL 马上要写成 id（或清掉），深链候选同步跟上，免得校验对着旧候选再跑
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

      <ArtifactPanel buildId={openBuild} />

      <HistoryPanel
        source={source}
        openId={openBuild}
        onOpen={openFromHistory}
        liveId={liveBuild}
        onCleared={() => {
          // 清完之后指向的构建已经不存在了：产物区、`?build=`、第 9 步的实时视图
          // 三处一起复位。留着任何一个，页面都会对着一个查不到的构建 id 转圈。
          openFromHistory(null)
          setLiveBuild(null)
        }}
      />
    </>
  )
}
