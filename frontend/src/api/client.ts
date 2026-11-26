/**
 * 统一的后端请求层。
 *
 * 契约来自 `docs/api.md` §0：
 * - 成功响应不套 `data` 外壳，直接是资源对象；
 * - 失败统一 `{ error: { code, message, detail } }`，前端**按 code 分支**，不要按文案分支；
 * - 时间戳一律 Unix 秒。
 */

export type ErrorCode =
  // P1 元数据 / 配方
  | 'invalid_request'
  | 'unknown_coordinate'
  | 'upstream_not_found'
  | 'upstream_unreachable'
  | 'upstream_parse_error'
  | 'recipe_not_found'
  | 'recipe_name_conflict'
  | 'not_indexed'
  | 'internal_error'
  // 网络层自造（后端没返回可用错误壳时）
  | 'network_error'
  | 'http_error'
  | string

export interface ApiErrorShell {
  code: ErrorCode
  message: string
  detail?: unknown
}

export class ApiError extends Error {
  readonly status: number
  readonly code: ErrorCode
  readonly detail: unknown

  constructor(status: number, shell: ApiErrorShell) {
    super(shell.message)
    this.name = 'ApiError'
    this.status = status
    this.code = shell.code
    this.detail = shell.detail
  }

  /** `detail.errors[]` 里的字段级错误（3.7 表单标红要用）。 */
  get fieldErrors(): Record<string, string> {
    const detail = this.detail as { errors?: { field?: string; message?: string }[] } | null
    const out: Record<string, string> = {}
    for (const item of detail?.errors ?? []) {
      if (item?.field && item.message) out[item.field] = item.message
    }
    return out
  }
}

export type QueryValue = string | number | boolean | null | undefined
export type Query = Record<string, QueryValue>

/** 拼 query；`null`/`undefined` 自动丢掉，空串保留（后端把空串当"清除该值"的地方不少）。 */
export function buildQuery(query?: Query): string {
  if (!query) return ''
  const sp = new URLSearchParams()
  for (const [key, value] of Object.entries(query)) {
    if (value === null || value === undefined) continue
    sp.set(key, String(value))
  }
  const s = sp.toString()
  return s ? `?${s}` : ''
}

export function apiPath(path: string, query?: Query): string {
  return `/api${path}${buildQuery(query)}`
}

async function request<T>(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  let res: Response
  try {
    res = await fetch(path, {
      method,
      signal,
      headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
  } catch (err) {
    if ((err as Error)?.name === 'AbortError') throw err
    throw new ApiError(0, {
      code: 'network_error',
      message: '无法连接后端服务，请确认服务已启动（默认 8080）',
      detail: String((err as Error)?.message ?? err),
    })
  }

  if (res.status === 204) return undefined as T

  const text = await res.text()
  let parsed: unknown = null
  if (text) {
    try {
      parsed = JSON.parse(text)
    } catch {
      parsed = null
    }
  }

  if (!res.ok) {
    const shell = (parsed as { error?: ApiErrorShell } | null)?.error
    throw new ApiError(res.status, {
      code: shell?.code ?? 'http_error',
      message: shell?.message ?? `请求失败（HTTP ${res.status}）`,
      detail: shell?.detail ?? (parsed ?? text.slice(0, 500)),
    })
  }

  if (parsed === null) {
    throw new ApiError(res.status, {
      code: 'internal_error',
      message: '后端返回了无法解析的内容',
      detail: text.slice(0, 500),
    })
  }
  return parsed as T
}

export const api = {
  get: <T>(path: string, query?: Query, signal?: AbortSignal) =>
    request<T>('GET', apiPath(path, query), undefined, signal),
  post: <T>(path: string, body?: unknown, query?: Query, signal?: AbortSignal) =>
    request<T>('POST', apiPath(path, query), body, signal),
  put: <T>(path: string, body?: unknown, query?: Query, signal?: AbortSignal) =>
    request<T>('PUT', apiPath(path, query), body, signal),
  del: <T>(path: string, query?: Query, signal?: AbortSignal) =>
    request<T>('DELETE', apiPath(path, query), undefined, signal),
}
