/**
 * 包名中文显示的**展示层纯函数**（plans/feat-pkg-i18n-cn-display.md §6）。
 *
 * 这里只放"怎么把后端给的 zh/note 摆出来"，**绝不**再实现一遍 4+5 步回退匹配 ——
 * 那是后端 `crates/server/src/i18n/parse.rs` 的唯一职责（与 `pkglist.rs` 顶部
 * "排序/归一化只在后端一处"同一条决策）。前端自己匹配一份的后果是两边规则漂移：
 * 后端改了 alias，前端还按旧的猜，界面就开始显示错的中文名。
 *
 * 后端口径：命中给真值，**miss 一律 `null`**（不是空串）。所以这里的函数统一把
 * 空串 / 缺失都收敛成 `null`，组件只管"是 null 就不渲染"，不用各自判空串。
 */

/** 后端响应里带中文名的最小形状（search / common-state / device / lookup 都满足）。 */
export interface PkgZhLike {
  zh?: string | null
  note?: string | null
}

/**
 * 内联显示的中文短名：空 / 缺失一律 `null`。
 * 组件据此决定渲不渲染这段，而不是显示空串或字面量 "null"。
 */
export function zhText(zh?: string | null): string | null {
  return zh != null && zh !== '' ? zh : null
}

/**
 * hover 提示（`title` 属性）：优先 note；没有 note 就不给 title。
 * zh 已经内联显示了，这里不重复它 —— title 的意义是补充 note 那句说明。
 */
export function noteTitle(note?: string | null): string | null {
  return note != null && note !== '' ? note : null
}

/**
 * 告警条文案。中文名是**显示增强**：拿不到不该报错、更不该显示错的东西，
 * 但要让用户知道"为什么中文名不对劲"。只在后端真的记了失败原因时给文案。
 *
 * 分两种情况说，**不能混**（plans/feat-pkg-i18n-cn-display.md §6）：
 * - 从没成功抓到过（`version` 空）→ 界面此刻确实只有英文，照实说"只显示英文包名"；
 * - 有旧数据、只是最近一次更新失败 → 界面显示的是**旧中文**，这时若说"回退英文"就是错的
 *   （用户会困惑"不是说显示英文吗，怎么还有中文"）。所以这里说"显示的是 X 版旧数据"。
 *
 * 返回 `null` = 一切正常（没报错），告警条不渲染。
 */
export function i18nWarningMessage(opts: {
  lastError: string | null | undefined
  version?: string | null
}): string | null {
  const { lastError, version } = opts
  if (!lastError) return null
  if (version == null) {
    return `包名中文数据还没抓到手，现在只显示英文包名。原因：${lastError}`
  }
  return `包名中文数据最近一次更新失败，现在显示的是 ${version} 版的旧数据。原因：${lastError}`
}

/**
 * 设置页状态卡的一行摘要。把"本地数据是哪一版、多少行、什么时候抓的"拼成一句人话；
 * 从没抓过时明确说"还没抓过"，而不是显示 0 行让人以为抓过了是空的。
 */
export function i18nSummary(opts: {
  version: string | null | undefined
  rowCount: number | null | undefined
  fetchedAt: number | null | undefined
}): string {
  if (opts.version == null) {
    return '还没成功抓取过中文名数据，当前全部显示英文包名。点「立即更新」拉一次。'
  }
  const rows = opts.rowCount ?? 0
  const when = opts.fetchedAt ? new Date(opts.fetchedAt * 1000).toLocaleString() : '时间未知'
  return `已存 ${rows} 个包的中文名（版本 ${opts.version}），抓取于 ${when}。`
}
