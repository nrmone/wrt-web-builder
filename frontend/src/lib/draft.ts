import { DEFAULT_IMAGE_FORMATS, DEFAULT_SPEC, type BuildSpec, type ImageFormatsSpec } from '@/api/types'

/**
 * 本地草稿：填一半刷新页面不丢表单。
 *
 * 一条刻意的取舍：**草稿里不存三类口令**（PPPoE 口令、WiFi 密钥、root 明文口令）。
 * 后端本来就不把它们落库（明文只活在进程内存里，见 docs/api.md §11），
 * 前端要是把它们写进 localStorage，就等于把后端刚清掉的东西又存回浏览器里，
 * 而且存的是比数据库更随手能读的地方（同机其他进程、别人登录你的浏览器、任何一段 XSS）。
 * 代价很明确：刷新后这三个框要重填 —— 页面上会把这句话写在旁边，不让人猜。
 */
const KEY = 'iwrt.draft.v1'

export interface Draft {
  spec: BuildSpec
  savedAt: number
}

function stripSecrets(spec: BuildSpec): BuildSpec {
  return {
    ...spec,
    pppoe: { ...spec.pppoe, password: '' },
    wifi: { ...spec.wifi, key: '' },
    root_password: '',
  }
}

/** 值不值得存：只填了口令（会被剥掉）或什么都没填，就不写盘、也不说"已保存" */
export function draftWorthSaving(spec: BuildSpec): boolean {
  if (spec.version || spec.target || spec.subtarget || spec.profile_key) return true
  if (spec.packages.length > 0 || spec.thirdparty.some((t) => t.name || t.url || t.packages)) return true
  if (spec.pppoe.enabled || spec.pppoe.username) return true
  if (spec.lan_ip !== DEFAULT_SPEC.lan_ip || spec.hostname) return true
  if (spec.wifi.ssid) return true
  return spec.ipv6 !== DEFAULT_SPEC.ipv6
}

/** 形状校验：字段缺了或类型不对就当没有草稿（旧版本留下的结构不能猜） */
function sane(raw: unknown): BuildSpec | null {
  if (!raw || typeof raw !== 'object') return null
  const d = raw as Record<string, unknown>
  const str = (v: unknown, def = '') => (typeof v === 'string' ? v : def)
  const bool = (v: unknown, def: boolean) => (typeof v === 'boolean' ? v : def)
  // 第 6 步之前的老草稿没有 image_formats：整组按默认值兜底（与后端 serde(default) 同一策略），
  // 单个字段类型不对也回默认，绝不拿老草稿里的怪值去猜
  const formats = (v: unknown): ImageFormatsSpec => {
    const f = (v && typeof v === 'object' ? v : {}) as Record<string, unknown>
    const out = { ...DEFAULT_IMAGE_FORMATS }
    for (const k of Object.keys(out) as (keyof ImageFormatsSpec)[]) {
      out[k] = bool(f[k], DEFAULT_IMAGE_FORMATS[k])
    }
    return out
  }
  const p = d.pppoe as Record<string, unknown> | undefined
  const w = d.wifi as Record<string, unknown> | undefined
  if (!p || !w) return null
  const thirdparty = Array.isArray(d.thirdparty)
    ? d.thirdparty
        .filter((t) => t && typeof t === 'object')
        .map((t) => ({
          name: str((t as Record<string, unknown>).name),
          url: str((t as Record<string, unknown>).url),
          // 老草稿没这个字段 → 空串 = “没填包名”，行为与改前一致（归档全装）
          packages: str((t as Record<string, unknown>).packages),
          note: str((t as Record<string, unknown>).note),
        }))
    : []
  return {
    version: str(d.version),
    target: str(d.target),
    subtarget: str(d.subtarget),
    profile_key: str(d.profile_key),
    packages: Array.isArray(d.packages) ? d.packages.filter((x): x is string => typeof x === 'string') : [],
    thirdparty,
    pppoe: { enabled: bool(p.enabled, false), username: str(p.username), password: '' },
    lan_ip: str(d.lan_ip, DEFAULT_SPEC.lan_ip),
    hostname: str(d.hostname),
    wifi: { ssid: str(w.ssid), key: '' },
    root_password: '',
    ipv6: bool(d.ipv6, true),
    image_formats: formats(d.image_formats),
  }
}

export function loadDraft(): Draft | null {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return null
    const parsed = JSON.parse(raw) as { spec?: unknown; saved_at?: unknown }
    const spec = sane(parsed?.spec)
    if (!spec) {
      localStorage.removeItem(KEY)
      return null
    }
    const savedAt = typeof parsed.saved_at === 'number' ? parsed.saved_at : Math.floor(Date.now() / 1000)
    return { spec, savedAt }
  } catch {
    // 隐私模式 / 存储被禁：草稿是便利功能，坏了不能让页面起不来
    return null
  }
}

/** 写盘（永远先剥口令）。返回写入的时间戳；不值得存时返回 null 并顺手删掉旧草稿 */
export function saveDraft(spec: BuildSpec): number | null {
  if (!draftWorthSaving(spec)) {
    clearDraft()
    return null
  }
  const at = Math.floor(Date.now() / 1000)
  try {
    localStorage.setItem(KEY, JSON.stringify({ spec: stripSecrets(spec), saved_at: at }))
    return at
  } catch {
    return null
  }
}

export function clearDraft(): void {
  try {
    localStorage.removeItem(KEY)
  } catch {
    /* 存储不可用，本来也没有草稿可清 */
  }
}
