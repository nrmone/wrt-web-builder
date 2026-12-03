/**
 * 下载源（ImmortalWrt / OpenWrt）在前端唯一的表示方式。
 *
 * 为什么放在 lib 里而不是塞进 `api/types.ts`：它不是后端某个响应字段的结构，
 * 而是"我现在在哪一页"这件事本身。页面壳决定它，往下所有取数都要带上它 ——
 * 两边版本号完全相同（都有 24.10.7、25.12.2），只靠版本号判断"这条数据是谁的"必然出错。
 */
export type Source = 'immortalwrt' | 'openwrt'

export const SOURCES: readonly Source[] = ['immortalwrt', 'openwrt']

export const SOURCE_LABEL: Record<Source, string> = {
  immortalwrt: 'ImmortalWrt',
  openwrt: 'OpenWrt',
}

/** 每个源一句话说明（页头副标题用，避免两页看起来一模一样） */
export const SOURCE_HINT: Record<Source, string> = {
  immortalwrt: '中文社区发行版：出厂带 luci 与中文设置包，包索引与 ImmortalWrt 官方站一致',
  openwrt: '官方上游：包更少但更贴近上游，没有 ImmortalWrt 特有的那几个中文包',
}

/** 对应的 .env 变量名（设置页要指出去哪儿改） */
export const SOURCE_ENV_KEY: Record<Source, string> = {
  immortalwrt: 'IWRT_DOWNLOAD_BASE',
  openwrt: 'OWRT_DOWNLOAD_BASE',
}

export function parseSource(v: unknown): Source | null {
  return v === 'immortalwrt' || v === 'openwrt' ? v : null
}

/** 另一页是哪个源（跨页"有构建在跑"提示要用） */
export function otherSource(s: Source): Source {
  return s === 'immortalwrt' ? 'openwrt' : 'immortalwrt'
}

/**
 * 本地草稿的 key：**每源一份**。
 * 共用一份草稿的后果是在 ImmortalWrt 页填的 ath79/generic + 出厂包含 luci，
 * 切到 OpenWrt 页时被原样带过去，表单看着是填好的，提交后才发现包对不上。
 */
export function draftKey(s: Source): string {
  return `wrt.draft.${s}.v1`
}

/** 改名前的老 key（只读一次，且只当它是 ImmortalWrt 的草稿） */
export const LEGACY_DRAFT_KEY = 'iwrt.draft.v1'
