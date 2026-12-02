import type { BuildsResponse } from '@/api/types'

/**
 * 构建历史列表的显示规则（docs/api.md §12）。
 *
 * 队列那三个字段（`queue.running` / `queue.queued` / `queue_position`）是同一份快照，
 * 页头摘要直接用它们，不去扫列表自己数 —— 自己数会把"排队位次变了"当成显示 bug。
 */

export const STATUS_LABEL: Record<string, string> = {
  queued: '排队中',
  running: '构建中',
  succeeded: '成功',
  failed: '失败',
  interrupted: '被中断',
}

/** 常见告警 code 的一句话（照 docs/api.md §15 的"告警 / 错误行 code"表压缩）；表里没有的原样显示 code，不编文案 */
export const WARNING_LABEL: Record<string, string> = {
  ib_does_not_produce: '官方清单里的这个文件 ImageBuilder 不产出，回传时补了官方原件',
  official_reference_unverifiable: '官方清单里没有该文件的 sha256，没法证明没坏，所以没附',
  package_format_mismatch: '第三方包格式和这个版本的包管理器不符（不硬拦）',
  manifest_missing: '没有 .manifest，没法核对固件里到底装了哪些包',
  packages_not_in_manifest: '指定的可选包不在 manifest 里，很可能没装上',
  factory_packages_missing: '出厂包不见了',
  unexpected_packages: 'manifest 里出现了预期之外的包',
  disk_low: '构建环境磁盘水位偏低',
  disk_critical: '构建环境磁盘水位告急',
  transient_retry: 'make image 撞到网络类报错，整条命令重跑了一次',
  residue_left: '收尾有残留（远端构建目录或上传的包）',
  first_boot_install: '第三方包走"首次开机安装"，构建期没验证过能装上',
  wifi_open_network: 'WiFi 是开放网络（填了 SSID 但没密钥）',
  // 第 6 步（镜像格式）新增的三种（docs/api.md §15）
  artifact_disabled_by_choice: '官方清单里的这个文件按你勾的镜像格式没生成 —— 预期结果，不是失败',
  artifact_not_in_official_list: '官方清单没有这个文件，是按你选的格式生成的，已放开下载（标注过来源）',
  artifact_compressed_variant: '官方清单列的是未压缩名，这次实际落盘的是同名 .gz —— 去产物列表找那一条下载，不算缺产',
  image_format_unexpected_value: 'ImageBuilder 的 .config 里这个开关的值不是 y（多半是缓存被手改过），按启用对待',
}

export function warningLabel(code: string): string {
  return WARNING_LABEL[code] ?? '见构建日志里的这条告警'
}

/** 页头那句"正在构建 X，后面还排着 N 个"（来自队列快照，不是扫列表算的） */
export function queueSummary(queue: BuildsResponse['queue'] | undefined): string {
  if (!queue) return '队列状态还没读到'
  const running = queue.running
  const queued = queue.queued?.length ?? 0
  if (!running) return queued > 0 ? `队列里有 ${queued} 条在排队（没有正在构建的）` : '队列是空的'
  return `正在构建 ${running.id}${running.stage ? `（${running.stage}）` : ''}，后面还排着 ${queued} 个`
}

/** `duration_secs` 来自构建摘要；没跑完的构建是 null，不能显示成"0 秒" */
export function durationText(secs: number | null | undefined): string {
  if (secs == null) return '—'
  if (secs < 60) return `${secs} s`
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return s ? `${m} min ${s} s` : `${m} min`
}

/** 产物那一列：可下载几个 / 已清理 / 没有 */
export function artifactText(kept: boolean, count: number): { text: string; pruned: boolean } {
  if (!kept) return { text: count > 0 ? `产物已清理（原记录 ${count} 个）` : '产物已清理', pruned: true }
  if (count === 0) return { text: '没有可下载产物', pruned: false }
  return { text: `${count} 个可下载`, pruned: false }
}

/** 列表里那串坐标：短、可扫，且不会把 subtarget 和机型揉在一起 */
export function coordText(b: { version: string; target: string; subtarget: string; profile_key: string }): string {
  return `${b.version} / ${b.target} / ${b.subtarget} / ${b.profile_key}`
}
