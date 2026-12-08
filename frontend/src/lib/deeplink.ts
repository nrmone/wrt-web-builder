/**
 * `?build=` 深链的按源收口（计划见 plans/fix-cross-source-build-deeplink.md）。
 *
 * 背景：构建记录列表本来就按源隔离，但 `?build=` 是两页共用的一个 state ——
 * ImmortalWrt 页收藏的深链落到 OpenWrt 页时，那一页也曾把这条构建的产物区 /
 * 历史回放整个渲染出来（只多一句"这条构建属于…"的说明）。现在改成：
 * **每一页只认属于自己这一源的构建**；URL 里是别的页的 id，这一页就当这个
 * 参数不存在（URL 本身原样保留，切回原页能自动接回）。
 *
 * 收口点在 BuildPage 一处：先拿 `GET /api/builds/{id}`（详情自带 `source` 字段）
 * 问一次归属，确认后才交给产物区 / 历史面板。为什么不放到下游各组件自己判：
 * BuildWatch 的日志流不等详情 —— 各自判会让另一页的日志先流出来一半、再被
 * 详情"追认"后隐藏，用户会看到一闪而过的错误内容。
 *
 * 这个文件放的是那套判断里的纯函数部分，四条边界都能脱离浏览器单测
 * （跑法同 history.test.ts：`cd frontend && npm test`）。
 */
import type { Source } from './source.ts'

/** 候选 id 的归属（一次 `GET /api/builds/{id}` 校验的结果） */
export type BuildOwner =
  /** 详情确认属于本页 */
  | 'mine'
  /** 属于另一页 —— 永久当没有，URL 不动 */
  | 'theirs'
  /** 校验还在飞 —— 先当没有；宁可空一下，不闪别人的内容 */
  | 'pending'
  /** 404（老书签 / 已被「清除历史」删掉）—— 这是"这条不存在"而不是"串页"：
   *  照旧交给下游，产物区 / 历史区 / 回放区三句"读不到"文案保持现状 */
  | 'missing'

/**
 * 构建 id 的形状过滤。后端 `new_build_id()` 生成的是
 * `b<YYYYMMDD>-<HHMMSS>-<6 位十六进制>`（如 `b20261206-091911-afecdc`）。
 * 这里只做宽松形状检查：b 开头、其余只含 [0-9a-f-]、长度在合理范围。
 *
 * 为什么不校验日期/时间数字本身：形状对但已不存在的 id（老书签，如
 * `b0000000-000000-deadbe`）必须放行到"读不到这条构建"的报错 ——
 * 那是定案里"404 保持现状"的边界，不能被形状检查悄悄吞掉。
 * 形状检查只挡根本不可能是构建 id 的值（空串、普通单词、路径片段），
 * 免得为它白打一次校验请求，也让"URL 里从来没出现过构建 id"的情况
 * 不弹出一屏错误。
 */
const BUILD_ID_SHAPE = /^b[0-9a-f-]{6,64}$/i

/** 从 URL 的 search 段读候选 id；空串与不像构建 id 的值都当没有。 */
export function buildParamFromSearch(search: string): string | null {
  const raw = new URLSearchParams(search).get('build')?.trim()
  if (!raw) return null
  return BUILD_ID_SHAPE.test(raw) ? raw : null
}

/**
 * 由"详情接口回来了什么"算出候选 id 的归属。
 *
 * `detailSource` 是 `GET /api/builds/{id}` 里的 `source` 字段（记录行自己存着，
 * 详情接口因此不带 `source` 参数 —— 见 docs/api.md §13 / §0）。
 */
export function ownerFromDetail(input: {
  pageSource: Source
  /** 详情请求还在飞（含还没发出） */
  loading: boolean
  /** 详情回来了但是 404：这条 id 不存在 */
  notFound: boolean
  /** 详情里的 source 字段；还没回来就是 null */
  detailSource: string | null
}): BuildOwner {
  if (input.loading) return 'pending'
  if (input.notFound) return 'missing'
  // 没数据也没报错（useApi 三态里不该出现这种）：当"读不到"处理，让下游照旧报
  if (input.detailSource === null) return 'missing'
  return input.detailSource === input.pageSource ? 'mine' : 'theirs'
}

/**
 * 决定交给下游（产物区 / 历史面板）的是哪条 id；返回 null = 这一轮当没有深链。
 *
 * 四条边界（定案表，逐条有单测）：
 * - `createdHere`（本页刚提交 / 本页历史里点的 id）：立刻生效，不等校验 ——
 *   否则提交完产物区会先空一下再冒出来；
 * - `mine`：生效；
 * - `pending`：先当没有（空态），确认后再说；
 * - `theirs`：永久当没有，**不动 URL**（切回原页会重新读到并接回）；
 * - `missing`：照旧交给下游 —— 三句"读不到"文案保持现状，别顺手静默。
 */
export function adoptBuildId(input: {
  candidate: string | null
  owner: BuildOwner
  createdHere: boolean
}): string | null {
  const { candidate, owner, createdHere } = input
  if (!candidate) return null
  if (createdHere || owner === 'mine' || owner === 'missing') return candidate
  return null
}