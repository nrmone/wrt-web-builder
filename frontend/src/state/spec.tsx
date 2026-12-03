import { createContext, useCallback, useContext, useEffect, useMemo, useReducer, useRef, useState, type ReactNode } from 'react'

import { DEFAULT_SPEC, type BuildSpec } from '@/api/types'
import { clearDraft, loadDraft, saveDraft, type Draft } from '@/lib/draft'
import type { Source } from '@/lib/source'

type Action =
  | { type: 'patch'; patch: Partial<BuildSpec> }
  | { type: 'selectVersion'; version: string }
  | { type: 'replace'; spec: BuildSpec }

function reducer(state: BuildSpec, action: Action): BuildSpec {
  switch (action.type) {
    case 'patch':
      return { ...state, ...action.patch }
    case 'selectVersion': {
      if (action.version === state.version) return state
      // docs/api.md §2：切版本后必须清空下游，否则会把上一个版本的坐标提交上去。
      // target/subtarget/profile_key/packages 都和版本（机型 arch）绑定，必须清；
      // thirdparty 是用户自填 URL、与版本无关，保留。
      return {
        ...state,
        version: action.version,
        target: '',
        subtarget: '',
        profile_key: '',
        packages: [],
      }
    }
    case 'replace':
      return action.spec
  }
}

interface SpecContextValue {
  spec: BuildSpec
  patch: (patch: Partial<BuildSpec>) => void
  selectVersion: (version: string) => void
  replace: (spec: BuildSpec) => void
  /** 草稿写盘时间（Unix 秒）；null = 本机没有草稿（“只填了口令”也算没有：草稿不存口令） */
  draftSavedAt: number | null
  clearDraftLocal: () => void
}

const SpecContext = createContext<SpecContextValue | null>(null)

export function SpecProvider({ source, children }: { source: Source; children: ReactNode }) {
  // 草稿只在挂载时读一次（useState 的惰性初始化刚好够用，不需要在渲染里碰 ref）。
  // `source` 决定读哪一份：两页各自有草稿，切页不会把另一源的表单搬过来。
  const [boot] = useState<Draft | null>(() => loadDraft(source))
  const [spec, dispatch] = useReducer(reducer, boot?.spec ?? DEFAULT_SPEC)
  const [draftSavedAt, setDraftSavedAt] = useState<number | null>(boot?.savedAt ?? null)
  const firstRun = useRef(true)

  // 配置一变就写盘（剥掉两类口令）。首跳跳过：否则刷新一下就把“上次保存”刷成现在，白骗人
  useEffect(() => {
    if (firstRun.current) {
      firstRun.current = false
      return
    }
    setDraftSavedAt(saveDraft(source, spec))
  }, [spec, source])

  const patch = useCallback((p: Partial<BuildSpec>) => dispatch({ type: 'patch', patch: p }), [])
  const selectVersion = useCallback((version: string) => dispatch({ type: 'selectVersion', version }), [])
  const replace = useCallback((s: BuildSpec) => dispatch({ type: 'replace', spec: s }), [])
  const clearDraftLocal = useCallback(() => {
    clearDraft(source)
    setDraftSavedAt(null)
    dispatch({ type: 'replace', spec: DEFAULT_SPEC })
  }, [source])

  const value = useMemo(
    () => ({ spec, patch, selectVersion, replace, draftSavedAt, clearDraftLocal }),
    [spec, patch, selectVersion, replace, draftSavedAt, clearDraftLocal],
  )
  return <SpecContext.Provider value={value}>{children}</SpecContext.Provider>
}

export function useSpec(): SpecContextValue {
  const ctx = useContext(SpecContext)
  if (!ctx) throw new Error('useSpec 必须在 SpecProvider 内使用')
  return ctx
}
