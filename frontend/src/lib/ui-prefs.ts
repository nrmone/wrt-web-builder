// 相对路径 + `.ts` 后缀：这个文件也要能被 `node --test` 直接跑（没有打包器，`@/` 别名解析不了）
import { useCallback, useState } from 'react'
import type { Source } from './source.ts'

/**
 * 界面偏好（目前只有「常用包」区的折叠状态）按下载源记在 localStorage。
 *
 * 为什么按源分开：两个构建页是两套清单（ImmortalWrt 58 个 / OpenWrt 50 个）与两套 chip 云，
 * 在一页收起是因为那一页太长，不代表另一页也想收起 —— 共用一个开关会串。
 * 命名照 `lib/source.ts:draftKey` 的做法（`wrt.<域>.<源>.v1`），坏值一律当默认值处理：
 * 折叠是便利功能，localStorage 里存了怪值（被人手改过、或以后格式变了）不能让构建页起不来。
 */

export type StorageLike = Pick<Storage, 'getItem' | 'setItem'>

export const collapsedKey = (s: Source): string => `wrt.ui.common-pkgs.${s}.v1`

/** 只有 `'1'` 算折叠；其它值（缺失 / `'0'` / 坏值）都当展开（默认态）。store 抛错也当展开。 */
export function readCollapsed(store: StorageLike, key: string): boolean {
  try {
    return store.getItem(key) === '1'
  } catch {
    // 存储被禁（隐私模式）时 getItem 本身会抛：折叠按默认值处理，不向上炸
    return false
  }
}

/** 写折叠态。存储不可用就安静地什么都不做（下一次进来按默认展开）。 */
export function writeCollapsed(store: StorageLike, key: string, v: boolean): void {
  try {
    store.setItem(key, v ? '1' : '0')
  } catch {
    /* setItem 会因配额满 / 隐私模式抛错：丢了折叠状态是可接受的，页面坏了不是 */
  }
}

/**
 * 组件用的 hook：首帧同步读一次（不闪烁：刷新后折叠就是折叠，不会先展开再收起），
 * 写入时 try/catch。注意访问 `localStorage` 全局本身都可能抛（存储被禁的浏览器），
 * 所以调用点也包在 try/catch 里，`def` 只在这条路走不通时生效。
 */
export function useCollapsedFlag(s: Source, def = false): [boolean, (v: boolean) => void] {
  const key = collapsedKey(s)
  const [collapsed, setCollapsed] = useState<boolean>(() => {
    try {
      return readCollapsed(localStorage, key)
    } catch {
      return def
    }
  })
  const write = useCallback(
    (v: boolean) => {
      setCollapsed(v)
      try {
        writeCollapsed(localStorage, key, v)
      } catch {
        /* 同上：写不进去只影响下次进来的默认值 */
      }
    },
    [key],
  )
  return [collapsed, write]
}
