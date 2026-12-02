import { ApiError } from '@/api/client'
import type { Artifact, ArtifactKind } from '@/api/types'

/**
 * 产物列表的显示规则（docs/api.md §13/§14，语义取自 crates/server/src/build/artifact.rs）。
 *
 * 为什么这些判断值得单独抽出来：同一个"下不了"背后是四种完全不同的下一步动作
 * （重新构建 / 看 make image 日志 / 换 sysupgrade / 根本不该出现），前端合并成一句"下载失败"
 * 用户就只能瞎猜。所以这里一行一种，e2e 也按 code 断言。
 */

export const KIND_LABEL: Record<ArtifactKind, string> = {
  sysupgrade: 'sysupgrade（日常升级）',
  factory: 'factory（救砖）',
  kernel: 'kernel / initramfs',
  manifest: 'manifest（装了哪些包）',
  other: '其它',
}

/** 表格顺序：先给用户"要刷的那个"，再给核对用的 manifest，最后才是 ImageBuilder 留下的中间文件 */
const KIND_ORDER: ArtifactKind[] = ['sysupgrade', 'factory', 'kernel', 'manifest', 'other']

export function sortArtifacts(list: Artifact[]): Artifact[] {
  const rank = (a: Artifact) => (a.present ? 0 : 1) * 10 + KIND_ORDER.indexOf(a.kind)
  return [...list].sort((x, y) => rank(x) - rank(y) || x.name.localeCompare(y.name))
}

export interface ArtifactView {
  canDownload: boolean
  /** 给人看的一句话；空串表示没什么要提醒的 */
  note: string
  /** 这行该不该标成"官方原件"（用户最容易误会成"我加的包在这里面"） */
  official: boolean
}

export function artifactView(a: Artifact, artifactsKept: boolean): ArtifactView {
  const official = a.origin === 'official'

  // 保留策略把文件删了：记录、日志、sha256 都还在，只有文件没了（下载接口这时回 409）
  if (!artifactsKept) {
    return { canDownload: false, official, note: '文件已按保留策略清理，记录与日志还在；需要文件请重新构建一次' }
  }
  // 第 6 步（镜像格式）带来的两种 note（迁移 005，机器可读，按它出文案）：
  // 这两种行以前都不存在 —— 放开下载是为了能用，标注是为了别让用户以为官网也有这种文件
  if (a.note === 'not_in_official_list') {
    return {
      canDownload: true,
      official,
      note: '官方清单没有这个文件，本次按你选的格式生成：它是这次构建做出来的真实文件，但官网没有对应记录，也不是搜这个机型会有的常规固件',
    }
  }
  if (a.note === 'disabled_by_choice') {
    return {
      canDownload: false,
      official,
      note: '按你的镜像格式选择未生成（对应格式没勾）—— 预期结果，不是构建失败；想要它就在第 6 步勾上再构建一次',
    }
  }
  // 官方清单写的是未压缩名（ext4-combined-efi.qcow2），但 IB 对 ext4 底盘虚拟盘
  // 总是 gzip 后才落盘（真机实测只有 .qcow2.gz / .vmdk.gz，未压缩名根本不存在）。
  // 这一行只是指路：真正能下载的是同列表里那条 .gz。不指路的话用户会看到
  // 「qcow2 没产出」和「多了个 .gz」两条互相矛盾的提示。
  if (a.note === 'compressed_variant') {
    return {
      canDownload: false,
      official,
      note: '这个未压缩名没有直接落盘：ImageBuilder 把这类虚拟盘 gzip 后才保存，产物列表里找同名的 .gz 那一条下载（内容一样，只是压缩过）',
    }
  }
  if (a.present) {
    return {
      canDownload: true,
      official,
      note: official
        ? '官方原件：ImageBuilder 不产出这类文件（它不重编内核），这份是官方原文件，按官方 sha256 校验过才存进来。里面没有你选的包，也没有你填的网络配置 —— 救砖才用它'
        : '',
    }
  }
  // present=0 的三种情况，后端给的下一步各不相同，别合并
  if (official) {
    return { canDownload: false, official, note: '官方原件这次没抓到（原因见构建日志「产物 / 回传」阶段）；固件本体不受影响，想要它请重新构建' }
  }
  if (a.kind === 'other') {
    return {
      canDownload: false,
      official,
      note: 'ImageBuilder 留下的中间文件，名字不在官方发布清单里：看得到、下不了（只发官方列过的名字，来路不明的字节不发）。与要刷的固件无关',
    }
  }
  return { canDownload: false, official, note: '这次没产出这个文件（构建失败，或 make image 没做出来）：看构建日志「make image」阶段' }
}

/** sha256 太长，表里给头 12 位；点复制拿全串 */
export function shortSha(sha: string | null): string {
  if (!sha) return '—'
  return `${sha.slice(0, 12)}…${sha.slice(-6)}`
}

// ------------------------------------------------------------------ 下载

export interface DownloadOutcome {
  name: string
  bytes: Uint8Array
  /** 响应头 X-Sha256（origin=build 是构建环境算的、origin=official 是官方值） */
  headerSha: string | null
  /** 浏览器重算的 sha256；非安全上下文（http://内网IP）拿不到 crypto.subtle，就是 null */
  localSha: string | null
  /** matched = 浏览器算的与页面/响应头一致；unknown = 算不了，只能人工 sha256sum */
  shaState: 'matched' | 'mismatch' | 'unknown'
}

/** 浏览器能不能自己算 sha256：只有 https 或 localhost 才行（crypto.subtle 在非安全上下文是 undefined） */
export function sha256Available(): boolean {
  return typeof crypto !== 'undefined' && typeof crypto.subtle?.digest === 'function'
}

export async function sha256Hex(bytes: Uint8Array): Promise<string | null> {
  if (!sha256Available()) return null
  const digest = await crypto.subtle.digest('SHA-256', bytes as unknown as ArrayBuffer)
  return Array.from(new Uint8Array(digest))
    .map((b) => b.toString(16).padStart(2, '0'))
    .join('')
}

/**
 * 用 fetch 而不是 `<a href>`：后端的五种结果（200 / 400 名字非法 / 404 没这个产物 /
 * 409 没产出 / 409 官方原件抓取失败 / 409 已被保留策略清理）只有走 fetch 才能把后端的
 * 原文 message 显示在页面上。裸 `<a>` 出错的时候浏览器会直接开一个 JSON 页面，
 * 用户看到的是一个陌生的 JSON，不知道该干什么。
 *
 * 代价：没有浏览器自带的下载进度。固件 10 MB 量级、内网传输，这个代价可以接受。
 */
export async function fetchArtifact(a: Artifact): Promise<DownloadOutcome> {
  let res: Response
  try {
    res = await fetch(a.url)
  } catch (err) {
    throw new ApiError(0, {
      code: 'network_error',
      message: '下载请求发不出去，请确认后端在线',
      detail: String((err as Error)?.message ?? err),
    })
  }
  if (!res.ok) {
    let shell: { code?: string; message?: string; detail?: unknown } | null = null
    try {
      const parsed = (await res.json()) as { error?: { code?: string; message?: string; detail?: unknown } }
      shell = parsed.error ?? null
    } catch {
      /* 代理或网关可能回 HTML，那就只能按状态码说话 */
    }
    throw new ApiError(res.status, {
      code: shell?.code ?? 'http_error',
      message: shell?.message ?? `下载失败（HTTP ${res.status}）`,
      detail: shell?.detail,
    })
  }
  const bytes = new Uint8Array(await res.arrayBuffer())
  const headerSha = res.headers.get('X-Sha256')
  const localSha = await sha256Hex(bytes)
  const expected = a.sha256 || headerSha
  const shaState: DownloadOutcome['shaState'] = !localSha || !expected ? 'unknown' : localSha === expected && (!headerSha || headerSha === expected) ? 'matched' : 'mismatch'
  return { name: a.name, bytes, headerSha, localSha, shaState }
}

/** 触发浏览器保存。文件名用后端给的原名（后端 Content-Disposition 也是这个名字） */
export function saveArtifact(outcome: DownloadOutcome) {
  const blob = new Blob([outcome.bytes as unknown as ArrayBuffer], { type: 'application/octet-stream' })
  const href = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = href
  link.download = outcome.name
  document.body.append(link)
  link.click()
  link.remove()
  // 让浏览器有机会开始读 blob，再回收
  setTimeout(() => URL.revokeObjectURL(href), 10_000)
}

/** 下载成功后该显示什么（shaState 三种各有说法） */
export function downloadNote(outcome: DownloadOutcome, expectedSha: string | null): { text: string; bad: boolean } {
  if (outcome.shaState === 'matched') {
    return { text: `已保存 ${outcome.bytes.byteLength} 字节，浏览器重算的 sha256 与页面这一列一致`, bad: false }
  }
  if (outcome.shaState === 'mismatch') {
    return {
      text:
        '已保存，但 sha256 对不上：' +
        `页面 ${shortSha(expectedSha)} / 响应头 ${outcome.headerSha ?? '无'} / 浏览器算出 ${outcome.localSha ?? '无'} —— 先别刷，重新下载一次`,
      bad: true,
    }
  }
  return {
    text: `已保存 ${outcome.bytes.byteLength} 字节。当前地址不是 HTTPS 也不是 localhost，浏览器不让算 sha256，请自己跑 sha256sum 对照上面那一列`,
    bad: false,
  }
}
