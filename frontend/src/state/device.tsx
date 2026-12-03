import { createContext, useContext, type ReactNode } from 'react'

import type { DeviceDetail } from '@/api/types'
import type { Source } from '@/lib/source'
import { useApi, type UseApiResult } from '@/lib/useApi'
import { useSpec } from '@/state/spec'

/**
 * 已选机型的详情（`GET /api/device`）在多处要用：机型摘要、出厂包灰显、可选包的 arch。
 * 各组件自己 useApi 会把同一个请求发好几遍，所以提到这一层只拉一次。
 */
interface DeviceDetailValue {
  /** 坐标齐不齐（齐了才发请求） */
  ready: boolean
  device: UseApiResult<DeviceDetail>
}

const Ctx = createContext<DeviceDetailValue | null>(null)

export function DeviceDetailProvider({ source, children }: { source: Source; children: ReactNode }) {
  const { spec } = useSpec()
  const ready = Boolean(spec.version && spec.target && spec.subtarget && spec.profile_key)
  const device = useApi<DeviceDetail>(
    '/device',
    { source, version: spec.version, target: spec.target, subtarget: spec.subtarget, profile: spec.profile_key },
    ready,
  )
  return <Ctx.Provider value={{ ready, device }}>{children}</Ctx.Provider>
}

export function useDeviceDetail(): DeviceDetailValue {
  const ctx = useContext(Ctx)
  if (!ctx) throw new Error('useDeviceDetail 必须在 DeviceDetailProvider 内使用')
  return ctx
}
