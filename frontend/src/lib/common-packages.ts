// 相对路径 + `.ts` 后缀：这个文件也要能被 `node --test` 直接跑（没有打包器，`@/` 别名解析不了）
import type { CommonPackagesStateResponse } from '../api/types.ts'

/**
 * 构建页第 4 步「常用包」区的纯逻辑（plans/feat-common-packages.md §7）。
 *
 * 这里**只判状态、不排序**：清单的排序判据（luci → 其它 → lib → kmod）
 * 只存在于后端一处（`crates/server/src/pkglist.rs`）。两边各排一遍的后果是
 * 页面上的顺序与 `.env` / 设置页里的顺序不一样，用户会以为"保存把我的清单改了"。
 *
 * 状态判定也不在这里做：那是 `GET /api/packages/common-state` 的事（它看的是
 * 当前版本 + 当前机型的三类索引）。前端只做一件事：把后端的态与
 * 「这个名字是不是已经在 spec.packages 里」（本地判，单一真源在前端）合成 chip。
 */

/**
 * 包名规则，与后端 `pkglist::is_valid_token` 一致：
 * 首字符字母或数字，其余可以是字母数字或 `._+@-`。
 * **不许以 `-` 开头** —— `-dnsmasq` 是 ImageBuilder 的减包写法，
 * 它出现在常用包清单里只会让"这行到底加包还是删包"变得说不清。
 */
export const PACKAGE_TOKEN_RE = /^[A-Za-z0-9][A-Za-z0-9._+@-]*$/

/** 输入框里的原文 → 非法名字（带原因）。保存前拦一遍，最终判据仍在后端。 */
export function invalidTokens(raw: string): { token: string; reason: string }[] {
  const out: { token: string; reason: string }[] = []
  for (const t of raw.split(/\s+/)) {
    if (!t) continue
    if (PACKAGE_TOKEN_RE.test(t)) continue
    // 分成三类原因：以 - 开头（多半是把减包写法抄进来了）、含全角标点、含其它字符。
    // 只说"名字非法"的话，用户看不出是打字打成了中文逗号还是抄了 `-pkg`。
    const reason = t.startsWith('-')
      ? '不能以 - 开头（`-包名` 是构建时减包的写法，只能写在第 4 步的「追加或移除」里）'
      : /[，；、　]/.test(t)
        ? '含有中文标点，多半是把逗号直接敲进了清单'
        : '只能含字母、数字和 `._+@-`'
    out.push({ token: t, reason })
  }
  return out
}

/** 输入框原文 → 去重后的名字（**保持原顺序，不排序**）。 */
export function tokensOf(raw: string): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  for (const t of raw.split(/\s+/)) {
    if (!t) continue
    const k = t.toLowerCase()
    if (seen.has(k)) continue
    seen.add(k)
    out.push(k)
  }
  return out
}

/** 整块置灰的唯一条件：feed（arch 级）索引没就绪。见决策 5 / 16。 */
export const INDEX_BLOCKED_HINT = '这个版本的包索引还没建好，现在无法判断包在不在（先去第 1 步建索引，或稍后再试）'

/** kmods / 机型专属索引出问题时的整块提示：不置灰，只说明为什么有些 chip 带「未校验」。 */
export const INDEX_PARTIAL_HINT = '内核模块 / 机型专属仓库的索引没抓到：那些包只能标「未校验」（不是不存在，也不是不能加）'

export interface CommonChip {
  name: string
  /** 后端给的态：selectable / factory / not_in_index / unverified / invalid */
  state: string
  /** 已经在 spec.packages 里（前端本地判） */
  selected: boolean
  /** 与出厂包里的某个包冲突（硬编码经验对：`dnsmasq-full` ↔ `dnsmasq`） */
  conflict?: string
  /** 现在能不能点 */
  clickable: boolean
  /** 点它（或鼠标停上去）时显示的原因 */
  hint: string
  /** 徽章文案：'' = 无徽章 */
  badge: string
  /** 中文名（common-state 带的，只用于展示）；没命中是 null/undefined，组件据此不渲染 */
  zh?: string | null
}

/**
 * 把 common-state 的 items 与「已选包」合成 chip 列表。
 *
 * `blocked` = feed 索引没就绪 → 整块不可点（决策 5：这时候连"在不在"都判不了）。
 * `state === 'unverified'` **不置灰**（决策 16）：少一类索引只该让那一类包带上
 * 「未校验」徽章，而不是把 58 个包全锁住 —— 后者会让用户以为工具坏了。
 */
export function commonChips(
  st: CommonPackagesStateResponse | null,
  selected: string[],
  blocked: boolean,
): CommonChip[] {
  if (!st) return []
  const picked = new Set(selected)
  return st.items.map((it) => {
    const isSel = picked.has(it.name)
    let state = it.state
    let clickable = false
    let hint = ''
    let badge = ''
    if (blocked) {
      clickable = false
      hint = INDEX_BLOCKED_HINT
    } else if (isSel) {
      // 已选中的 chip 再点**不取消**（防误删包，决策 14）：删除走已选列表里的 X
      clickable = false
      hint = '已经在「添加到固件的包」里了；要删用它旁边的 X'
    } else if (state === 'invalid') {
      clickable = false
      hint = it.reason ?? '这个名字不符合包名规则'
      badge = '名字非法'
    } else if (state === 'factory') {
      clickable = false
      hint = '固件里本来就有它（判据是官方 profiles.json 的 default_packages' +
        (it.scope && st.factory_basis.includes('device') ? ' + device_packages' : '') +
        '，是近似判据：真实镜像还有一层依赖，所以"本来就有"不等于"再选没用"）'
      badge = '已在出厂'
    } else if (state === 'not_in_index') {
      clickable = false
      hint = `当前版本 + 当前机型的三类索引里没有这个名字（第三方仓库的包就属于这种情况，构建仍可能装得上）`
      badge = '索引没有'
    } else if (state === 'unverified') {
      clickable = true
      hint = '没法判断它在不在（对应那一类索引没抓到）：可以先加，构建时包名不对会在 make image 阶段失败'
      badge = '未校验'
    } else {
      clickable = true
      hint = '点这里加进「添加到固件的包」（一次一个）'
    }
    if (it.conflict) {
      hint += `；注意它与出厂的 ${it.conflict} 冲突：要换成它，还得在「追加或移除」里手填 -${it.conflict}`
    }
    return {
      name: it.name,
      state,
      selected: isSel,
      ...(it.conflict ? { conflict: it.conflict } : {}),
      clickable,
      hint,
      badge,
      zh: it.zh ?? null,
    }
  })
}

export interface CommonStats {
  total: number
  /** 现在能点的（含未校验） */
  addable: number
  selected: number
  factory: number
  missing: number
  unverified: number
  invalid: number
}

/** 一行统计（`common-packages-note` 用）。分母是清单条数，不是三类索引的包总数。 */
export function commonStats(chips: CommonChip[]): CommonStats {
  const s: CommonStats = { total: chips.length, addable: 0, selected: 0, factory: 0, missing: 0, unverified: 0, invalid: 0 }
  for (const c of chips) {
    if (c.selected) s.selected++
    switch (c.state) {
      case 'factory':
        s.factory++
        break
      case 'not_in_index':
        s.missing++
        break
      case 'unverified':
        s.unverified++
        break
      case 'invalid':
        s.invalid++
        break
      default:
        break
    }
    if (c.clickable && !c.selected) s.addable++
  }
  return s
}

export function statsLine(s: CommonStats): string {
  const parts = [`清单 ${s.total}`]
  parts.push(`可添加 ${s.addable}`)
  parts.push(`已选 ${s.selected}`)
  if (s.factory) parts.push(`已在出厂 ${s.factory}`)
  if (s.missing) parts.push(`索引没有 ${s.missing}`)
  if (s.unverified) parts.push(`未校验 ${s.unverified}`)
  if (s.invalid) parts.push(`名字非法 ${s.invalid}`)
  return parts.join(' / ')
}

/**
 * 点 chip 要做的决定：加一个包，还是只出一句原因。
 * 「已选」与「已在出厂」都返回 `{ add: false }` + 提示（决策 14：一次一个、不批量、不反选）。
 */
export function chipAction(chip: CommonChip): { add: boolean; note: string } {
  if (chip.selected) return { add: false, note: `${chip.name} 已经在已选列表里了（要删用已选列表里的 X）` }
  if (!chip.clickable) return { add: false, note: `${chip.name}：${chip.hint}` }
  return { add: true, note: `已加入 ${chip.name}${chip.conflict ? `；要换掉出厂的 ${chip.conflict}，还要在「追加或移除」里手填 -${chip.conflict}` : ''}` }
}
