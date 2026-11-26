/**
 * 网络字段的校验规则。
 *
 * 这里每一条都是照抄后端 `crates/server/src/spec.rs::check()`：field、code、message 都对齐，
 * 好处是"前端拦下来的"和"后端打回的"用同一套渲染代码，用户看到的提示不会一个是中文一个是英文，
 * 也不会出现"前端说 OK、POST 回来 400 却只显示未知错误"。
 * 后端规则改了这里不改，表现是：用户点提交才被后端打回（而不是当场红字）——功能不坏，但白跑一趟网络。
 */
import type { SpecProblem } from '@/api/types'

/** 与 spec.rs::DEFAULT_LAN_IP 一致 */
export const DEFAULT_LAN_IP = '192.168.1.1'

/** 口令在后端响应/日志里的固定掩码，和 spec.rs::mask() 同值 */
export const SECRET_MASK = '***'

export type NetProblem = SpecProblem

/**
 * 点分四段、每段 0~255。
 * 故意不用 `ip()` 那种解析器：JS 的 `Number('0x0a')`、`'1'`（单段当 32 位整数）都能过，
 * 而固件里 uci 的 `option ipaddr` 要的是严格四段。后端同理没用 `Ipv4Addr::parse`。
 */
export function isIpv4(s: string): boolean {
  const parts = s.split('.')
  if (parts.length !== 4) return false
  return parts.every((p) => /^[0-9]{1,3}$/.test(p) && Number(p) <= 255)
}

/** 主机名：字母数字与连字符，不以 - 开头/结尾，≤64 */
export function isHostname(s: string): boolean {
  const t = s.trim()
  return t.length > 0 && t.length <= 64 && /^[A-Za-z0-9-]+$/.test(t) && !t.startsWith('-') && !t.endsWith('-')
}

/** PSK 位数：Rust 的 chars().count() 数的是码点，JS 用展开保持一致（中文 SSID/密码不会数错） */
export function charLen(s: string): number {
  return [...s].length
}

/** 只校网络相关的字段：机型/包/第三方那几个由各自卡片负责，避免同一个错误在两处报两遍 */
type NetSpec = Pick<
  import('@/api/types').BuildSpec,
  'lan_ip' | 'hostname' | 'ipv6' | 'root_password' | 'pppoe' | 'wifi'
>

export function networkErrors(spec: NetSpec): NetProblem[] {
  const out: NetProblem[] = []
  const err = (field: string, code: string, message: string) => out.push({ field, code, message })

  if (!isIpv4(spec.lan_ip)) {
    err('lan_ip', 'invalid_ipv4', `LAN IPv4 地址不合法：${spec.lan_ip}`)
  }

  // 没启用 PPPoE 时账号密码整个不看：留个空账号在 WAN 上是正常的（保持 DHCP）
  if (spec.pppoe.enabled && spec.pppoe.username.trim() === '') {
    err('pppoe.username', 'required', '启用了 PPPoE 就必须填账号')
  }

  // PSK < 8 位是 802.11 的硬要求，wpad 会拒绝起 AP。
  // 现象是"刷完机能连网线，但 WiFi 列表里找不到这个 SSID"，所以宁可当场拦住。
  const klen = charLen(spec.wifi.key)
  if (klen >= 1 && klen < 8) {
    err('wifi.key', 'psk_too_short', `WiFi 密码至少 8 位（当前 ${klen} 位），留空表示不加密`)
  }

  if (spec.hostname !== '' && !isHostname(spec.hostname)) {
    err('hostname', 'invalid_hostname', `主机名只能含字母/数字/-，且不能以 - 开头或结尾：${spec.hostname}`)
  }

  // uci 的配置值是单行的（`option x '...'`）。带换行的值会被静默截断，比直接报错难查得多。
  // 说实话这条在当前表单里点不出来：`<input>` 的 HTML 值清洗会把 \r\n 去掉，后端存配方前也拦。
  // 留着的原因是它属于 spec 校验的一部分 —— 哪天换成 textarea，或者 spec 从配方/草稿/别处灌进来，
  // 少了这一条就变成“前端说 OK、后端 400”。
  for (const [field, v] of [
    ['pppoe.username', spec.pppoe.username],
    ['pppoe.password', spec.pppoe.password],
    ['wifi.ssid', spec.wifi.ssid],
    ['wifi.key', spec.wifi.key],
  ] as const) {
    if (v.includes('\n') || v.includes('\r')) {
      err(field, 'newline_in_value', `${field} 里不能有换行（多半是复制粘贴带进来的）：uci 的配置值是单行的，含换行会被静默改写`)
    }
  }

  return out
}

export function networkWarnings(spec: NetSpec): NetProblem[] {
  const out: NetProblem[] = []
  if (spec.wifi.key === '' && spec.wifi.ssid.trim() !== '') {
    out.push({ field: 'wifi.key', code: 'open_network', message: '只填了 SSID 没填密码：将生成无加密的开放网络' })
  }
  return out
}

/** 后端 field（`wifi.key`）→ data-testid 里的安全片段，点号在 testid 里没问题，但选择器里要转义，索性换掉 */
export function fieldTestId(field: string): string {
  return field.replace(/[.[]/g, '-').replace(/]/g, '')
}
