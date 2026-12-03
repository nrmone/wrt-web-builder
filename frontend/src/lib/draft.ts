import { DEFAULT_IMAGE_FORMATS, DEFAULT_SPEC, type BuildSpec, type ImageFormatsSpec } from '@/api/types'
import { PARTSIZE } from '@/lib/imageformats'
import { draftKey, LEGACY_DRAFT_KEY, type Source } from '@/lib/source'

/**
 * 本地草稿：填一半刷新页面不丢表单。
 *
 * 一条刻意的取舍：**草稿里不存两类口令**（PPPoE 口令、root 明文口令）。
 * 后端本来就不把它们落库（明文只活在进程内存里，见 docs/api.md §11），
 * 前端要是把它们写进 localStorage，就等于把后端刚清掉的东西又存回浏览器里，
 * 而且存的是比数据库更随手能读的地方（同机其他进程、别人登录你的浏览器、任何一段 XSS）。
 * 代价很明确：刷新后这两个框要重填 —— 页面上会把这句话写在旁边，不让人猜。
 *
 * 第二层取舍：**草稿按下载源分开存**（`wrt.draft.immortalwrt.v1` / `wrt.draft.openwrt.v1`）。
 * 共用一份的后果是切页时表单被原样带过去：两边版本号相同（都有 24.10.7），
 * 坐标看着合法、提交后却在包索引那步失败，而且界面上完全看不出这是另一源的草稿。
 */

export interface Draft {
  spec: BuildSpec
  savedAt: number
}

function stripSecrets(spec: BuildSpec): BuildSpec {
  return {
    ...spec,
    pppoe: { ...spec.pppoe, password: '' },
    root_password: '',
  }
}

/** 值不值得存：只填了口令（会被剥掉）或什么都没填，就不写盘、也不说"已保存" */
export function draftWorthSaving(spec: BuildSpec): boolean {
  if (spec.version || spec.target || spec.subtarget || spec.profile_key) return true
  if (spec.packages.length > 0 || spec.thirdparty.some((t) => t.name || t.url || t.packages)) return true
  if (spec.pppoe.enabled || spec.pppoe.username) return true
  if (spec.lan_ip !== DEFAULT_SPEC.lan_ip || spec.hostname) return true
  if (spec.image_formats[PARTSIZE.field] !== DEFAULT_IMAGE_FORMATS[PARTSIZE.field]) return true
  return spec.ipv6 !== DEFAULT_SPEC.ipv6
}

/** 形状校验：字段缺了或类型不对就当没有草稿（旧版本留下的结构不能猜） */
function sane(raw: unknown): BuildSpec | null {
  if (!raw || typeof raw !== 'object') return null
  const d = raw as Record<string, unknown>
  const str = (v: unknown, def = '') => (typeof v === 'string' ? v : def)
  const bool = (v: unknown, def: boolean) => (typeof v === 'boolean' ? v : def)
  // 第 7 步之前的老草稿没有 image_formats：整组按默认值兜底（与后端 serde(default) 同一策略），
  // 单个字段类型不对也回默认，绝不拿老草稿里的怪值去猜
  const formats = (v: unknown): ImageFormatsSpec => {
    const f = (v && typeof v === 'object' ? v : {}) as Record<string, unknown>
    const out = { ...DEFAULT_IMAGE_FORMATS }
    const boolKeys = (Object.keys(out) as (keyof ImageFormatsSpec)[]).filter(
      (k) => k !== PARTSIZE.field,
    ) as Exclude<keyof ImageFormatsSpec, typeof PARTSIZE.field>[]
    for (const k of boolKeys) {
      out[k] = bool(f[k], DEFAULT_IMAGE_FORMATS[k])
    }
    // 根分区大小是三态，不能按 bool 兜底：
    // - `null`（关了滑块）必须原样回来，否则刷新后“跟随机型默认”会悄悄变回“覆盖 300”；
    // - 数字原值保留（**哪怕越界**）：越界该由红字告诉用户，静默改回 300 会出现“我填的 20 怎么变回 300”；
    // - 非数字/老草稿缺字段 → 默认 300。
    const raw = f[PARTSIZE.field]
    out[PARTSIZE.field] =
      raw === null
        ? null
        : typeof raw === 'number' && Number.isFinite(raw)
          ? Math.trunc(raw)
          : DEFAULT_IMAGE_FORMATS[PARTSIZE.field]
    return out
  }
  const p = d.pppoe as Record<string, unknown> | undefined
  // 老草稿里可能还留着 `wifi` 键（无线配置已下线）。下面逐字段构造、不展开 d，
  // 所以它会被自然丢弃；草稿 key 不升版本，其余字段照常读回来。
  if (!p) return null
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
    // 第三方包下载缓存开关：老草稿没这个字段 → false（与后端 serde default 一致）
    thirdparty_refresh: bool(d.thirdparty_refresh, false),
    pppoe: { enabled: bool(p.enabled, false), username: str(p.username), password: '' },
    lan_ip: str(d.lan_ip, DEFAULT_SPEC.lan_ip),
    hostname: str(d.hostname),
    root_password: '',
    ipv6: bool(d.ipv6, true),
    image_formats: formats(d.image_formats),
  }
}

function readRaw(key: string): Draft | null {
  const raw = localStorage.getItem(key)
  if (!raw) return null
  const parsed = JSON.parse(raw) as { spec?: unknown; saved_at?: unknown }
  const spec = sane(parsed?.spec)
  if (!spec) {
    // 结构对不上（老版本留下的）：删掉，别猜
    localStorage.removeItem(key)
    return null
  }
  const savedAt = typeof parsed.saved_at === 'number' ? parsed.saved_at : Math.floor(Date.now() / 1000)
  return { spec, savedAt }
}

export function loadDraft(source: Source): Draft | null {
  try {
    const key = draftKey(source)
    const fresh = readRaw(key)
    if (fresh) return fresh
    // 老 key（改名前只有一个源）只搬一次，并且**只当它是 ImmortalWrt 的草稿**：
    // 老版本只能构建 ImmortalWrt，把它同时搬给 OpenWrt 页，
    // 用户会看到"我从没填过的机型和包"，而且坐标在另一源未必成立。
    if (source === 'immortalwrt') {
      const legacy = readRaw(LEGACY_DRAFT_KEY)
      if (legacy) {
        localStorage.setItem(key, JSON.stringify({ spec: legacy.spec, saved_at: legacy.savedAt }))
        localStorage.removeItem(LEGACY_DRAFT_KEY)
        return legacy
      }
    }
    return null
  } catch {
    // 隐私模式 / 存储被禁：草稿是便利功能，坏了不能让页面起不来
    return null
  }
}

/** 写盘（永远先剥口令）。返回写入的时间戳；不值得存时返回 null 并顺手删掉旧草稿 */
export function saveDraft(source: Source, spec: BuildSpec): number | null {
  if (!draftWorthSaving(spec)) {
    clearDraft(source)
    return null
  }
  const at = Math.floor(Date.now() / 1000)
  try {
    localStorage.setItem(draftKey(source), JSON.stringify({ spec: stripSecrets(spec), saved_at: at }))
    return at
  } catch {
    return null
  }
}

export function clearDraft(source: Source): void {
  try {
    localStorage.removeItem(draftKey(source))
  } catch {
    /* 存储不可用，本来也没有草稿可清 */
  }
}
