import type { SettingsResponse } from '@/api/types'
// 相对路径 + `.ts` 后缀：这些 lib 文件也要能被 `node --test` 直接跑（没有打包器，
// `@/` 别名在那里解析不了 —— 写别名的后果是单测直接 ERR_MODULE_NOT_FOUND）。
import { invalidTokens } from './common-packages.ts'

/**
 * 设置页的表单草稿与 PATCH 语义（plans/feat-settings-page §5）。
 *
 * `PUT /api/settings` 是 PATCH：没带的字段保持原值，带了的才写。
 * 所以「保存」不能把整个表单原样发过去 —— 那样每点一次保存都会把**所有**字段重写一遍，
 * 包括用户没动过的口令（空框会被当成「清空口令」）。
 * 这里把「草稿 vs 已存值」的 diff 收成 PATCH 体，只有真改了的字段才进请求。
 * 这条被 lib/settings.test.ts 逐字段钉住（尤其「口令留空 = 不修改」）。
 */

/** 表单草稿：数值一律留字符串（input 的原始值），由 draftErrors 校验、diffPatch 转换。 */
export interface SettingsDraft {
  builder_mode: 'local' | 'ssh'
  ssh_host: string
  ssh_port: string
  ssh_user: string
  ssh_password: string
  /** true = 用户点了「清除口令」，PATCH 里显式传 "" */
  ssh_password_clear: boolean
  ssh_connect_timeout_secs: string
  ib_max_gb: string
  repo_cache_max_gb: string
  keep_build_artifacts: string
  /** 空 = nproc（后端 null） */
  build_jobs: string
  auto_refresh: boolean
  refresh_interval_hours: string
  snapshots_ttl_hours: string
  /** 两份常用包清单（ImmortalWrt / OpenWrt 各一份，互不串） */
  iwrt_common_packages: CommonPackagesDraft
  openwrt_common_packages: CommonPackagesDraft
}

/**
 * 一份常用包清单的草稿。三态（决策 2）就是这里要表达的三种结果：
 * - 没动过 → PATCH 里**不出现**该字段（保持原值）；
 * - 改了文本（包括清成空） → 发字符串，**清空发 `""`**；
 * - 点了「恢复默认」 → 发 `null`（= 回到 `.env` 那份，库里回到 NULL）。
 *
 * 清空发 `""` 而不是 `null` 这一点最容易搞反：发 `null` 的后果是
 * 用户明明清空了清单，构建页的「常用包」区却又把 `.env` 里那 58 个包显示出来，
 * 而设置页上看不出任何异常。
 */
export interface CommonPackagesDraft {
  /** textarea 里的原文（空格/换行分隔都行，后端会归一化） */
  value: string
  /** true = 用户点了「恢复默认」：PATCH 发 null，不发 default 字符串 */
  restore_default: boolean
}

function commonDraft(s: SettingsResponse, key: 'immortalwrt' | 'openwrt'): CommonPackagesDraft {
  // 后端没这个字段（老后端 / 还没升级的库）时给空草稿：卡片会说明，而不是崩在这里
  return { value: s.common_packages?.[key]?.value ?? '', restore_default: false }
}

export function draftFromSettings(s: SettingsResponse): SettingsDraft {
  const n = (v: number | null) => (v === null ? '' : String(v))
  return {
    builder_mode: s.builder_mode,
    ssh_host: s.ssh.host,
    ssh_port: String(s.ssh.port),
    ssh_user: s.ssh.user,
    ssh_password: '',
    ssh_password_clear: false,
    ssh_connect_timeout_secs: String(s.ssh.connect_timeout_secs),
    ib_max_gb: String(s.ib_max_gb),
    repo_cache_max_gb: String(s.repo_cache_max_gb),
    keep_build_artifacts: String(s.keep_build_artifacts),
    build_jobs: n(s.build_jobs),
    auto_refresh: s.auto_refresh,
    refresh_interval_hours: String(s.refresh_interval_hours),
    snapshots_ttl_hours: String(s.snapshots_ttl_hours),
    iwrt_common_packages: commonDraft(s, 'immortalwrt'),
    openwrt_common_packages: commonDraft(s, 'openwrt'),
  }
}

export interface SettingIssue {
  field: string
  message: string
}

/**
 * 前端先把一遍校验（省一趟往返、能把红字挂到具体框上），
 * 但**判据在后端**（`settings::LIMITS`）：这里只按 limits 回显的范围拦，
 * 前端漏了哪条最多变成「保存后才报错」，不会两边标准打架。
 */
export function draftErrors(d: SettingsDraft, limits: SettingsResponse['limits']): SettingIssue[] {
  const out: SettingIssue[] = []
  const num = (field: string, raw: string, opts: { required?: boolean } = {}) => {
    const v = raw.trim()
    if (v === '') {
      // 空 = 恢复代码默认（后端存 NULL）。必填项的空在下面的跨字段规则里另拦。
      if (opts.required) out.push({ field, message: '不能留空（留空会恢复默认，而默认值不在允许范围或没有意义）' })
      return
    }
    if (!/^-?\d+$/.test(v)) {
      out.push({ field, message: '要填整数' })
      return
    }
    const limit = limits[field]
    if (!limit) return
    const x = Number(v)
    if (x < limit.min || x > limit.max) {
      out.push({ field, message: `允许 ${limit.min}-${limit.max}；${limit.hint}` })
    }
  }
  num('ssh_port', d.ssh_port)
  num('ssh_connect_timeout_secs', d.ssh_connect_timeout_secs)
  num('ib_max_gb', d.ib_max_gb)
  num('repo_cache_max_gb', d.repo_cache_max_gb)
  num('keep_build_artifacts', d.keep_build_artifacts)
  num('build_jobs', d.build_jobs)
  num('refresh_interval_hours', d.refresh_interval_hours)
  num('snapshots_ttl_hours', d.snapshots_ttl_hours)

  if (d.builder_mode === 'ssh') {
    if (!d.ssh_host.trim()) out.push({ field: 'ssh_host', message: '切到 ssh 必须填构建机地址，否则每次构建都会停在体检' })
    if (!d.ssh_user.trim()) out.push({ field: 'ssh_user', message: '切到 ssh 必须填构建机用户名，否则每次构建都会停在体检' })
  }
  // 非法名字在前端先点名（后端保存时也会按 field 报错，两边都拦才不会"保存成功但少了一个包"）
  for (const [field, label, e] of [
    ['iwrt_common_packages', 'ImmortalWrt', d.iwrt_common_packages],
    ['openwrt_common_packages', 'OpenWrt', d.openwrt_common_packages],
  ] as const) {
    if (e.restore_default) continue
    const bad = invalidTokens(e.value)
    if (bad.length) {
      out.push({ field, message: `${label} 的清单里有 ${bad.length} 个名字不合法：${bad.map((b) => `${b.token}（${b.reason}）`).join('；')}` })
    }
  }
  return out
}

/**
 * 草稿 vs 已存值 → PATCH 请求体。没变的字段**绝不出现**在体里。
 * 数值空串 → `null`（= 恢复代码默认）；口令只有一种出现方式：填了新值，或点过「清除」。
 */
export function diffPatch(before: SettingsResponse, d: SettingsDraft): Record<string, unknown> {
  const body: Record<string, unknown> = {}
  const eqNum = (saved: number | null, raw: string) => raw.trim() === '' ? saved === null : Number(raw) === saved
  const num = (field: string, saved: number | null, raw: string) => {
    if (eqNum(saved, raw)) return
    const v = raw.trim()
    body[field] = v === '' ? null : Number(v)
  }
  const str = (field: string, saved: string, raw: string) => {
    if (raw.trim() === saved.trim()) return
    body[field] = raw.trim()
  }

  if (d.builder_mode !== before.builder_mode) body.builder_mode = d.builder_mode
  str('ssh_host', before.ssh.host, d.ssh_host)
  num('ssh_port', before.ssh.port, d.ssh_port)
  str('ssh_user', before.ssh.user, d.ssh_user)
  // 口令：填了新值才发；点过「清除」发 ""；什么都没做 = 字段不出现（绝不发空串把口令清掉）
  if (d.ssh_password !== '') body.ssh_password = d.ssh_password
  else if (d.ssh_password_clear) body.ssh_password = ''
  num('ssh_connect_timeout_secs', before.ssh.connect_timeout_secs, d.ssh_connect_timeout_secs)
  num('ib_max_gb', before.ib_max_gb, d.ib_max_gb)
  num('repo_cache_max_gb', before.repo_cache_max_gb, d.repo_cache_max_gb)
  num('keep_build_artifacts', before.keep_build_artifacts, d.keep_build_artifacts)
  num('build_jobs', before.build_jobs, d.build_jobs)
  if (d.auto_refresh !== before.auto_refresh) body.auto_refresh = d.auto_refresh
  num('refresh_interval_hours', before.refresh_interval_hours, d.refresh_interval_hours)
  num('snapshots_ttl_hours', before.snapshots_ttl_hours, d.snapshots_ttl_hours)
  // 常用包：见 CommonPackagesDraft 的三态说明。清空 = `""`，恢复默认 = `null`，没动 = 不出现。
  const common = (field: 'iwrt_common_packages' | 'openwrt_common_packages', key: 'immortalwrt' | 'openwrt', e: CommonPackagesDraft) => {
    if (e.restore_default) {
      body[field] = null
      return
    }
    const saved = before.common_packages?.[key]?.value ?? ''
    if (e.value !== saved) body[field] = e.value
  }
  common('iwrt_common_packages', 'immortalwrt', d.iwrt_common_packages)
  common('openwrt_common_packages', 'openwrt', d.openwrt_common_packages)
  return body
}

/** 测试连接要发的 draft（与 PUT 不同：发**表单当前值**，口令留空则不发 = 用库里已存的）。 */
export function sshTestDraft(d: SettingsDraft): Record<string, unknown> {
  const body: Record<string, unknown> = {
    ssh_host: d.ssh_host,
    ssh_port: Number(d.ssh_port) || null,
    ssh_user: d.ssh_user,
    ssh_connect_timeout_secs: Number(d.ssh_connect_timeout_secs) || null,
  }
  // 关键：口令框留空时**不发送该字段** → 后端用库里已存的口令（改完端口再测不用重输）
  if (d.ssh_password !== '') body.ssh_password = d.ssh_password
  return body
}

/** 「测试连接」失败 code → 下一步方向。code 与 docs/api.md §9 / 体检那张表对齐。 */
export const SSH_TEST_FIX_HINT: Record<string, string> = {
  ssh_connect_failed: '多半是地址/端口/防火墙：在工具所在机器上 `nc -zv <host> <port>` 看端口通不通',
  ssh_auth_failed: '多半是用户名或口令错：先确认账号，再重输口令（本页口令留空 = 用已存口令）',
  ssh_timeout: '端口可能只被防火墙放行了一半，或把「连接超时」调大再试',
}
