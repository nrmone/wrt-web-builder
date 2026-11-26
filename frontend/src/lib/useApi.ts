import { useCallback, useEffect, useRef, useState } from 'react'

import { api, ApiError, buildQuery, type Query } from '@/api/client'

export interface UseApiResult<T> {
  data: T | null
  loading: boolean
  /** 手动 refresh 时保留旧数据，只把这个置 true，用于"刷新中"提示 */
  refreshing: boolean
  error: ApiError | null
  /** 强制重取（保留当前 data 不闪空） */
  refresh: () => void
  /** 主动写入（例如 apply 配方后回填） */
  setData: (next: T | null) => void
}

/**
 * 极简 GET 数据层（docs/02 §1：不引 TanStack Query）。
 *
 * 只保证三件事：按 url 变化自动取、切请求丢弃上一次结果、手动 refresh 不清空旧数据。
 * key 用最终 url 字符串，所以 params 里放普通对象也没问题（比较的是拼出来的串）。
 */
export function useApi<T>(path: string, params?: Query, enabled = true): UseApiResult<T> {
  // 只做依赖 key（url 字符串）；真正发请求交给 api.get，前缀只在那一处拼。
  const key = `${path}${buildQuery(params)}` // 含 path，_k 只是把它带进请求 URL，对后端无害
  const [data, setData] = useState<T | null>(null)
  const [loading, setLoading] = useState(enabled)
  const [refreshing, setRefreshing] = useState(false)
  const [error, setError] = useState<ApiError | null>(null)
  const [nonce, setNonce] = useState(0)
  const mounted = useRef(true)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  useEffect(() => {
    if (!enabled) {
      setLoading(false)
      // 条件不成立（典型场景：切版本后坐标被清空）时旧 data 属于上一个条件，
      // 留着会让页面把“上个机型的出厂包 / arch”当成当前状态显示。
      setData(null)
      setError(null)
      return
    }
    const ctrl = new AbortController()
    const keepData = data !== null
    if (keepData) setRefreshing(true)
    else {
      setLoading(true)
      setError(null)
    }
    api
      .get<T>(path, { ...params, _k: key }, ctrl.signal)
      .then((res) => {
        if (!mounted.current) return
        setData(res)
        setError(null)
      })
      .catch((err: unknown) => {
        if ((err as Error)?.name === 'AbortError' || !mounted.current) return
        setError(err instanceof ApiError ? err : new ApiError(0, { code: 'internal_error', message: String(err) }))
      })
      .finally(() => {
        if (!mounted.current) return
        setLoading(false)
        setRefreshing(false)
      })
    return () => ctrl.abort()
  }, [key, enabled, nonce])

  const refresh = useCallback(() => setNonce((n) => n + 1), [])

  return { data, loading, refreshing, error, refresh, setData }
}
