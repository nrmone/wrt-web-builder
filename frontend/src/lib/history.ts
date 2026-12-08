import type { BuildSummary, BuildsResponse, ClearPreview, ClearResult } from '@/api/types'
// 相对路径 + `.ts` 后缀：这个文件也要能被 `node --test` 直接跑（没有打包器，
// `@/` 别名在那里解析不了 —— 写别名的后果是单测直接 ERR_MODULE_NOT_FOUND）。
import { fmtBytes } from './format.ts'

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
  // 第 7 步（镜像格式）新增的三种（docs/api.md §15）
  artifact_disabled_by_choice: '官方清单里的这个文件按你勾的镜像格式没生成 —— 预期结果，不是失败',
  artifact_not_in_official_list: '官方清单没有这个文件，是按你选的格式生成的，已放开下载（标注过来源）',
  artifact_compressed_variant: '官方清单列的是未压缩名，这次实际落盘的是同名 .gz —— 去产物列表找那一条下载，不算缺产',
  image_format_unexpected_value: 'ImageBuilder 的 .config 里这个开关的值不是 y（多半是缓存被手改过），按启用对待',
  image_format_boot_noop_on_target: '这个引导开关在本机型上不门控产物（机型 Makefile 不读它或 Kconfig 里没这一项），勾了不会多产任何文件 —— 界面上已置灰',
  // 缓存与残留（见 内部设计记录 04 §9.2）
  image_config_restored: '那份 ImageBuilder 的 .config 与上次写回的不一致（手改或被别的工具改过），已按官方原件恢复，那份改动已丢弃',
  ib_packages_not_purged: '缺官方包清单（老缓存），本次没清 <IB>/packages/ 里的残留包',
  ib_purge_failed: '共享 ImageBuilder 缓存没清成（下一次可能看到上一轮残留的包或半截 rootfs）',
  repo_cache_note: '第三方包下载缓存的一句话提醒（命中情况、写回失败、条目不可信等）',
  repo_cache_pruned: '第三方包下载缓存超了上限，按 LRU 删了几个条目',
  repo_cache_prune_failed: '第三方包缓存体积检查没跑成（磁盘可能继续涨）',
  repo_cache_failed: '第三方包下载缓存目录不可用',
}

export function warningLabel(code: string): string {
  // 老构建里的 `wifi_open_network` / `wifi_key_without_ssid` 已不在表里（无线配置下线）：
  // badge 仍在、文案退化成下面这句，原文没丢 —— 它就在构建日志那一行里。
  return WARNING_LABEL[code] ?? '见构建日志里的这条告警'
}

/** 那次构建的第三方包下载缓存情况（缓存默认复用，不勾开关时后端不比对上游内容） */
export function thirdpartyCacheText(s: BuildSummary | null | undefined, sources: number): string {
  if (sources === 0) return '无第三方包'
  if (!s || s.thirdparty_from_cache === undefined) return '—（该构建没有记录）'
  if (s.thirdparty_refresh) return '本次按要求全部重新下载（新文件已写回缓存）'
  const n = s.thirdparty_from_cache.length
  if (n === 0) return `${sources} 条全部新下载（缓存没命中）`
  if (n === sources) return `${sources} 条全部复用上次下载（没走网络，日志里有 sha 与缓存时间）`
  return `${n}/${sources} 条复用上次下载，其余新下载`
}

/** 共享 ImageBuilder 缓存的残留清理结果（老构建没这几个字段 → 显示“没记录”，不猜） */
export function ibPurgeText(s: BuildSummary | null | undefined): string {
  if (!s || (s.ib_packages_purged === undefined && s.ib_rootfs_purged === undefined)) {
    return '—（该构建没有记录）'
  }
  const pkgs = s.ib_packages_purged ?? 0
  const roots = s.ib_rootfs_purged ?? 0
  const idx = s.ib_index_refreshed ?? 0
  const bits = [`残留包 ${pkgs} 个`, `半截 rootfs ${roots} 个`, `刷掉索引 ${idx} 个`]
  if (s.ib_purge_detail?.before_packages?.length) {
    bits.push(`开头清掉：${s.ib_purge_detail.before_packages.join('、')}`)
  }
  if (s.ib_purge_detail?.allowlist_missing) bits.push('缺官方包清单（老缓存）')
  return bits.join('；')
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

/**
 * 确认框里"会删掉什么"的那几行（`ClearPreview` → 文案）。
 *
 * 为什么逐条列而不是一句"确定要删除吗"：这个操作横跨数据库记录、本地固件文件、
 * 构建机残留、工具链缓存四处，用户点确认前得知道每一处会掉多少。
 * 只给一句"确定吗"，等于让人闭着眼睛签不可逆操作。
 */
export function clearPreviewLines(p: ClearPreview): string[] {
  const lines = [
    `构建记录 ${p.builds} 条（含日志、产物清单、sha256 —— 删了不能复盘）`,
  ]
  if (p.artifact_files > 0) {
    lines.push(`本地产物文件 ${p.artifact_files} 个 / ${fmtBytes(p.artifact_bytes)}（${p.artifact_builds} 条构建的固件文件）`)
  } else {
    lines.push('本地产物文件：没有（固件早被保留策略清掉了，记录还留着）')
  }
  return lines
}

/** 工具链缓存那一行（勾选框的标签）。没勾之前也要说清"勾了会怎样"。 */
export function clearIbLine(p: ClearPreview): string {
  // 扫不动 ≠ 没有。两者都显示成"0 个"的话，用户会以为没东西可清而放过它，
  // 而实际上缓存还占着盘 —— 得把原因说出来。
  if (p.ib_error) return `ImageBuilder 工具链缓存：读不到（${p.ib_error}）`
  if (p.ib_dirs === 0) return `ImageBuilder 工具链缓存：这一源没有缓存组合（0 个）`
  return `同时清除该源的 ImageBuilder 工具链缓存：${p.ib_dirs} 个组合 / ${fmtBytes(p.ib_bytes)}`
}

/** 清除完成后的那句话（列表上面那条提示）。有没删干净的路径时要顶上去说。 */
export function clearResultText(r: ClearResult): string {
  const bits = [`已清除 ${r.deleted_builds} 条构建记录`, `连带删掉 ${r.deleted_events} 行日志`]
  if (r.artifact_dirs > 0) bits.push(`${r.artifact_dirs} 个产物目录 / ${fmtBytes(r.freed_bytes)}`)
  if (r.ib && r.ib_dirs > 0) bits.push(`工具链缓存 ${r.ib_dirs} 个组合 / ${fmtBytes(r.ib_freed_bytes)}`)
  let s = bits.join('，')
  if (r.failed.length) s += `。有 ${r.failed.length} 处没删干净：${r.failed.join('；')}`
  return s
}
