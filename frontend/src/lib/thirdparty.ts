import type { ThirdpartySpec } from '@/api/types'

/**
 * 第三方包校验。
 *
 * 规则**逐条照抄后端 `spec.rs` 的 `check()` + `build/repo.rs` 的 `safe_filename()`**，
 * 包括 `field` 的写法（`thirdparty[0].url`）和 `code` 的取值。为什么要抄得这么死：
 * 后端 400 时返回的 `detail.errors[]` 用的就是这套 field/code，如果前端自己发明一套 key，
 * “前端错误”和“后端错误”就得写两套定位代码，而这两套一定会走歪 —— 结果是用户提交后被后端
 * 打回时页面上只剩一句“未知错误”。
 *
 * 抄归抄，前端拦的意义是“少跑一趟”：地址根本不是个文件（目录、GitHub 发布页）这种，
 * 后端现在也会以 400 打回（`bad_url_shape`）；但若不在前端拦，用户得先点一次提交、
 * 等一次往返才知道哪一行错了。真正的“包文件本身有问题”（下载 404、解不开、包不合法）
 * 前端无从知道，那部分只会在构建期以 `repo_*` 事件行回来（docs/api.md §15）。
 */

/** 后端只收这几种后缀（对应 `build::repo::classify`） */
export const SUPPORTED_SUFFIXES = ['.ipk', '.apk', '.tar.gz', '.tgz', '.zip']

/**
 * “地址该长成什么样”。与后端 `build/repo.rs::DIRECT_LINK_HINT` 同文案：
 * 两边不一致的话，同一个错会在页面上和构建日志里说出不一样的人话。
 */
const DIRECT_LINK_HINT =
  '要直接指到包文件（.ipk / .apk），或指到一个里面装着 .ipk/.apk 的 .tar.gz / .tgz / .zip 归档；形如 https://github.com/<owner>/<repo>/releases/download/<tag>/<pkg>.apk'

/** 去掉 `?query` / `#frag` 噪声后的最后一段；与后端 `strip_url_noise` + basename 一致 */
export function urlBase(url: string): string {
  const noFrag = url.split(/[?#]/)[0] ?? ''
  return (noFrag.split('/').pop() ?? '').trim()
}

/**
 * 地址形状问：照抄后端 `safe_filename()` 的四条（空 / 没指向文件 / 名字带 `..` / 字符不支持）。
 * 返回 `null` 表示形状没问题（后缀对不对不在这里管）。
 *
 * 为什么单独判“没指向文件”：实测真有人填 GitHub 的**发布页**。不拦的话它会进入队列、
 * 花一分多钟下载，最后才报 `repo_bad_url`，日志里完全看不出是地址填错。
 */
export function urlShapeIssue(url: string): { code: string; message: string } | null {
  const trimmed = url.trim()
  if (!trimmed) return { code: 'bad_url_shape', message: `第三方包地址无法解析：${url}（地址是空的。${DIRECT_LINK_HINT}）` }
  const noFrag = trimmed.split(/[?#]/)[0] ?? ''
  const base = urlBase(trimmed)
  const afterHost = noFrag.split('://')[1] ?? noFrag
  if (!base || !afterHost.includes('/')) {
    const which = base
      ? '地址里没有路径段（只填到了站点域名）'
      : noFrag.endsWith('/')
        ? '这是个目录或网页地址（末尾是 /），不是包文件地址'
        : '地址里没有文件名（末尾是 /，后面又没东西）'
    return { code: 'bad_url_shape', message: `第三方包地址无法解析：${url}（${which}。${DIRECT_LINK_HINT}）` }
  }
  if (base.includes('..') || base.includes('\\')) {
    return { code: 'bad_url_shape', message: `第三方包地址无法解析：${url}（文件名不安全：${base}）` }
  }
  if (!/^[A-Za-z0-9._+~@=-]+$/.test(base)) {
    return {
      code: 'bad_url_shape',
      message: `第三方包地址无法解析：${url}（文件名含不支持的字符（只允许字母数字与 . _ - + ~ @ =）：${base}）`,
    }
  }
  return null
}

/** 后缀不认：单独一个 code，前端要能分辨“后缀不对”与“根本不是文件地址”（与后端同一套） */
export function suffixIssue(url: string): { code: string; message: string } | null {
  const base = urlBase(url)
  const lower = base.toLowerCase()
  if (SUPPORTED_SUFFIXES.some((s) => lower.endsWith(s))) return null
  const noFrag = url.split(/[?#]/)[0] ?? ''
  const page =
    noFrag.includes('/releases') && !noFrag.includes('/releases/download/')
      ? ' 看着像发布页（路径里有 /releases 但没有 /releases/download/）：要在页面的 Assets / 文件列表里右键复制具体文件的直链。'
      : ''
  return {
    code: 'unsupported_suffix',
    message: `第三方包地址的后缀不支持：${base}。支持 ${SUPPORTED_SUFFIXES.join(' / ')}。${DIRECT_LINK_HINT}${page}`,
  }
}

export interface Issue {
  /** 和后端 detail.errors[].field 同格式：thirdparty[0].url / thirdparty[0].packages / thirdparty[0] */
  field: string
  code: string
  message: string
}

/**
 * 「包名」那一格。分隔规则与后端 `build/repo.rs::NAME_FILTER_SEPS` 一模一样
 * （空白 + 半角/全角逗号分号 + 顿号），报错文案也拄后端同一句：
 * 两边各写一份早晚会对不上 —— 对不上的现象是页面上看着合法、构建时才说“包名不存在”。
 */
export function parseNameFilter(raw: string): string[] {
  const out: string[] = []
  for (const tok of (raw ?? '').split(/[\s,，;；、]/)) {
    const t = tok.trim()
    if (t && !out.includes(t)) out.push(t)
  }
  return out
}

/** 与后端 `is_pkg_name` 同规则：首字符字母/数字，其余只允许字母数字与 . _ + - */
export function isPkgName(s: string): boolean {
  return /^[A-Za-z0-9][A-Za-z0-9._+-]*$/.test(s)
}

/** 「包名」填得对不对（留空 = 没问题）；文案与后端 `name_filter_issue` 保持同一句 */
export function nameFilterIssue(raw: string): string | null {
  const bad = (raw ?? '')
    .split(/[\s,，;；、]/)
    .map((s) => s.trim())
    .filter((s) => s && !isPkgName(s))
  if (bad.length === 0) return null
  return (
    `第三方包的包名不对：${bad.map((s) => `「${s}」`).join('、')} 不是合法包名（只允许字母、数字与 . _ + -，多个包名用空格或逗号分隔；` +
    '要的是包名而不是文件名，例如 nikki 而不是 nikki-2026.10.10-r1.apk）'
  )
}

/** 这个地址是不是“里面装好几个包”的归档（归档才有得选，直链没得选） */
export function isArchiveUrl(url: string): boolean {
  const lower = url.trim().toLowerCase()
  return ['.tar.gz', '.tgz', '.zip'].some((s) => lower.endsWith(s))
}

export interface ThirdPartyCheck {
  errors: Issue[]
  warnings: Issue[]
}

export function validateThirdParty(list: ThirdpartySpec[], versionHint = ''): ThirdPartyCheck {
  const errors: Issue[] = []
  const warnings: Issue[] = []

  list.forEach((tp, i) => {
    const name = tp.name.trim()
    const url = tp.url.trim()
    const pkgs = (tp.packages ?? '').trim()

    if (!name && !url && !pkgs) {
      warnings.push({
        field: `thirdparty[${i}]`,
        code: 'empty_entry',
        message: '这一条的显示名、包名和地址都是空的，会被忽略',
      })
    }
    if ((name || pkgs) && !url) {
      errors.push({
        field: `thirdparty[${i}].url`,
        code: 'url_required',
        message: `填了第三方包的${pkgs && !name ? '包名' : '显示名/包名'}就必须填下载地址（只支持 ${SUPPORTED_SUFFIXES.join(' / ')}）`,
      })
    }
    // 「包名」填错在提交时就拦：不拦的话要排队 → 下载几十 MB → 解压 → 跑 make image，
    // 最后才在第三方包阶段以 repo_package_not_found 挂掉，日志里看不出是拼错
    const pkgIssue = nameFilterIssue(pkgs)
    if (pkgIssue) {
      errors.push({ field: `thirdparty[${i}].packages`, code: 'invalid_package_name', message: pkgIssue })
    }
    if (url && !(url.startsWith('http://') || url.startsWith('https://'))) {
      errors.push({
        field: `thirdparty[${i}].url`,
        code: 'invalid_url',
        message: `第三方包地址必须以 http:// 或 https:// 开头：${url}`,
      })
    }
    if (url && (url.startsWith('http://') || url.startsWith('https://'))) {
      // 顺序与后端一致：先形状、后后缀（safe_filename 也是先判“能不能当文件名”再判后缀），
      // 一个地址只报一条，不然同一个输入框下面会叠两句描述同一件事的话。
      const shape = urlShapeIssue(url)
      const suffix = shape ? null : suffixIssue(url)
      const bad = shape ?? suffix
      if (bad) {
        errors.push({ field: `thirdparty[${i}].url`, code: bad.code, message: bad.message })
      }
      // 24.x 官方用 opkg/ipk、25.x 换成了 apk；混用有时确实装得上，所以只警告，见 formatMismatch()
      const mismatch = formatMismatch(versionHint ?? '', url)
      if (mismatch) {
        warnings.push({ field: `thirdparty[${i}].url`, code: 'package_format_mismatch', message: mismatch })
      }
      // 归档 + 没填包名：后端构建时会发 repo_all_packages_selected（带扫到的全部名字）；
      // 这里提前用同一个 code 喊一句，省一趟白跑的构建。
      // 为什么是 warn 不是 error：单个直链本来就没得选，归档里多包也不必然坏（只选一个就能装）。
      if (isArchiveUrl(url) && !pkgs) {
        warnings.push({
          field: `thirdparty[${i}].packages`,
          code: 'repo_all_packages_selected',
          message: '这是个归档：里面扫到的包会全部烘进固件。万一其中两个互斥（典型：都提供同一个虚拟包又互相 conflicts），装包那步会直接失败；建议只填要装的那几个包名。',
        })
      }
    }
    if (url && list.findIndex((x) => x.url.trim() === url) !== i) {
      warnings.push({
        field: `thirdparty[${i}].url`,
        code: 'duplicate_url',
        message: '这个地址前面已经填过一次，重复下载没有意义',
      })
    }
  })

  return { errors, warnings }
}

/** 按行取问题，供编辑器把错误挂到对应输入框下面 */
export function issuesForField<T extends Issue>(list: T[], field: string): T[] {
  return list.filter((x) => x.field === field)
}

/** 包管理器格式提示：24.x 期望 ipk、25.x 期望 apk（对应后端 warn `package_format_mismatch`） */
export function formatMismatch(version: string, url: string): string | null {
  const lower = url.trim().toLowerCase()
  if (!lower) return null
  const major = version.split('.')[0]
  if (major === '25' && lower.endsWith('.ipk')) {
    return `${version} 用 apk 包管理器，这个 .ipk 可能装不上（后端也会给 package_format_mismatch 警告）`
  }
  if (major === '24' && lower.endsWith('.apk')) {
    return `${version} 用 opkg（.ipk），这个 .apk 可能装不上（后端也会给 package_format_mismatch 警告）`
  }
  return null
}
