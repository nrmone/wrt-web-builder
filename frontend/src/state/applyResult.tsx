import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react'

import type { ApplyResponse, SecretFlags } from '@/api/types'

/**
 * 套用配方的结果。
 *
 * 为什么单独一层：apply 返回的 `missing` 说的是"配方里的东西现在官方没了"，
 * 但后端**不会**帮你从 spec 里剔掉（剔不剔是用户的决定）。所以这份信息得让
 * 机型卡片和包卡片都能读到，把对应的东西标出来，而不是只在配方面板里写一行字。
 */
interface ApplyResultValue {
  apply: ApplyResponse | null
  /** 套用配方时一并记下它“原本填过哪些口令”（apply 响应里没有这个字段，只有配方列表里有） */
  secretsFromRecipe: SecretFlags | null
  setApply: (value: ApplyResponse | null, secretFlags?: SecretFlags | null) => void
  /** 这个可选包在套用后被告知"已经不存在了" */
  isMissingPackage: (name: string) => boolean
  /** 机型坐标整体没了（version 下没有这个 target/subtarget） */
  scopeMissing: boolean
  /** 机型本身没了（改名/下架） */
  profileMissing: boolean
}

const Ctx = createContext<ApplyResultValue | null>(null)

export function ApplyResultProvider({ children }: { children: ReactNode }) {
  const [apply, setApplyState] = useState<ApplyResponse | null>(null)
  const [secretsFromRecipe, setSecrets] = useState<SecretFlags | null>(null)

  // 用户自己改了坐标或包，之前那次“缺失”提示就该下线，否则会一直挂着吓唬人
  const setApply = useCallback((value: ApplyResponse | null, secretFlags?: SecretFlags | null) => {
    setApplyState(value)
    setSecrets(value ? (secretFlags ?? null) : null)
  }, [])

  const value = useMemo<ApplyResultValue>(
    () => ({
      apply,
      secretsFromRecipe,
      setApply,
      isMissingPackage: (name: string) => Boolean(apply?.missing.packages.includes(name)),
      scopeMissing: Boolean(apply?.missing.scope),
      profileMissing: Boolean(apply?.missing.profile),
    }),
    [apply, secretsFromRecipe, setApply],
  )

  return <Ctx.Provider value={value}>{children}</Ctx.Provider>
}

export function useApplyResult(): ApplyResultValue {
  const ctx = useContext(Ctx)
  if (!ctx) throw new Error('useApplyResult 必须在 ApplyResultProvider 内使用')
  return ctx
}
