import type { ThirdpartySpec } from '@/api/types'

/**
 * 第三方包校验。
 *
 * 规则**逐条照抄后端 `spec.rs` 的 `check()`**，包括 `field` 的写法（`thirdparty[0].url`）和
 * `code` 的取值。为什么要抄得这么死：后端 400 时返回的 `detail.errors[]` 用的就是这套 field/code，
 * 如果前端自己发明一套 key，"前端错误"和"后端错误"就得写两套定位代码，而这两套一定会走歪 ——
 * 结果是用户提交后被后端打回时页面上只剩一句"未知错误"。
 *
 * 抄归抄，前端拦的意义是"少跑一趟"：填了名字没填地址、地址不是 http(s)，
 * 这种没必要发请求。真正的"包文件本身有问题"（下载 404、解不开、包不合法）前端无从知道，
 * 那部分只会在构建期以 `repo_*` 事件行回来（docs/api.md §15）。
 */

/** 后端只收这几种后缀（构建期 repo_bad_url），check() 阶段不拦，所以前端只警告 */
export const SUPPORTED_SUFFIXES = ['.ipk', '.apk', '.tar.gz', '.tgz', '.zip']

export interface Issue {
  /** 和后端 detail.errors[].field 同格式：thirdparty[0].url / thirdparty[0] */
  field: string
  code: string
  message: string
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

    if (!name && !url) {
      warnings.push({
        field: `thirdparty[${i}]`,
        code: 'empty_entry',
        message: '这一条名和地址都是空的，会被忽略',
      })
    }
    if (name && !url) {
      errors.push({
        field: `thirdparty[${i}].url`,
        code: 'url_required',
        message: `填了包名 ${name} 就必须填下载地址（只支持 ${SUPPORTED_SUFFIXES.join('/')}）`,
      })
    }
    if (url && !(url.startsWith('http://') || url.startsWith('https://'))) {
      errors.push({
        field: `thirdparty[${i}].url`,
        code: 'invalid_url',
        message: `第三方包地址必须以 http:// 或 https:// 开头：${url}`,
      })
    }
    if (url && (url.startsWith('http://') || url.startsWith('https://'))) {
      const lower = url.toLowerCase()
      if (!SUPPORTED_SUFFIXES.some((s) => lower.endsWith(s))) {
        warnings.push({
          field: `thirdparty[${i}].url`,
          code: 'unsupported_suffix',
          message: `后缀不在支持列表（${SUPPORTED_SUFFIXES.join('/')}）里，构建时会被判 repo_bad_url`,
        })
      }
      // 24.x 官方用 opkg/ipk、25.x 换成了 apk；混用有时确实装得上，所以只警告，见 formatMismatch()
      const mismatch = formatMismatch(versionHint ?? '', url)
      if (mismatch) {
        warnings.push({ field: `thirdparty[${i}].url`, code: 'package_format_mismatch', message: mismatch })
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
