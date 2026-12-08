// 相对路径 + `.ts` 后缀：和 lib 里其它被 node --test 直接跑的文件保持一致的引用风格。
import { useEffect, useState } from 'react'

import { api } from '@/api/client'
import type { PkgI18nLookupResponse, PkgI18nStatus } from '@/api/types'
import { useApi } from '@/lib/useApi'
import { useDebounced } from '@/lib/useDebounced'

/**
 * 包名中文名的两个数据 hook（plans/feat-pkg-i18n-cn-display.md §6）。
 *
 * 分工说清楚，免得以后往这里塞别的东西：
 * - `usePkgI18nStatus`：**只读状态**，一次/页。构建页的告警条和设置页的状态卡共用它。
 *   它走 `useApi`（GET + 手动 refresh），不碰网络抓取逻辑 —— 抓取是后端的事。
 * - `usePkgZhLookup`：**已选包批量查名**，POST `/packages/i18n/lookup`，随 names 去抖。
 *   为什么已选包要单独查：search / common-state / device 的响应里自带 zh，但"已选包"
 *   只是名字列表（spec.packages 按后端契约只存包名），没有 zh，只能拿名字去问。
 */

/** 查名结果：name → {zh, note, cat}。只含命中的，miss 的名字不在里面。 */
export type PkgZhMap = Record<string, { zh: string; note: string; cat: string }>

/**
 * GET /api/packages/i18n/status，一次/页。纯本地读、不碰网络，所以拉得勤也没关系；
 * 但这里不轮询 —— 抓取进度靠后端 `updating` 字段 + 手动 refresh 就够，没必要定时刷。
 */
export function usePkgI18nStatus() {
  return useApi<PkgI18nStatus>('/packages/i18n/status')
}

/**
 * 已选包中文名批量解析。
 *
 * 三个刻意的设计：
 * 1. **去抖**：用户连点几个包时 names 变化频繁，逐次发请求既浪费又容易被当成刷接口。
 *    去抖的是 `names.join(',')` 这个字符串（包名不含逗号，join 安全），不是数组本身 ——
 *    数组每次渲染都是新引用，直接 debounce 数组会让计时器永远重置。
 * 2. **失败静默回空 map**：中文名是显示增强，查不到就显示英文原名，不该弹错、更不该阻塞渲染。
 * 3. **切条件即清空**：names 变空（用户删光了已选包）立刻回空 map，不留上一个条件的旧中文名。
 */
export function usePkgZhLookup(names: string[]): PkgZhMap {
  const key = names.join(',')
  const debouncedKey = useDebounced(key, 250)
  const [map, setMap] = useState<PkgZhMap>({})

  useEffect(() => {
    const list = debouncedKey ? debouncedKey.split(',') : []
    if (list.length === 0) {
      setMap({})
      return
    }
    let cancelled = false
    const ctrl = new AbortController()
    api
      .post<PkgI18nLookupResponse>('/packages/i18n/lookup', { names: list }, undefined, ctrl.signal)
      .then((res) => {
        if (!cancelled) setMap(res.items ?? {})
      })
      .catch(() => {
        // 失败静默：显示增强查不到就回退英文，不打扰用户
        if (!cancelled) setMap({})
      })
    return () => {
      cancelled = true
      ctrl.abort()
    }
  }, [debouncedKey])

  return map
}
