import { useEffect, useState } from 'react'
import { Check, ChevronsUpDown, Loader2 } from 'lucide-react'

import { api, ApiError } from '@/api/client'
import type { DeviceListItem, DevicesResponse } from '@/api/types'
import { Button } from '@/components/ui/button'
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import type { Source } from '@/lib/source'
import { useDebounced } from '@/lib/useDebounced'

interface Props {
  /** 哪一页在查：候选机型必须只来自这一页对应的源 */
  source: Source
  version: string
  /** 三入口的差别只在于给后端的过滤条件不同，选中结果都写回同一份 spec */
  target?: string
  subtarget?: string
  vendor?: string
  disabled?: boolean
  placeholder?: string
  /** 已选机型（用于按钮上显示） */
  selectedKey?: string
  selectedLabel?: string
  testid: string
  onPick: (device: DeviceListItem) => void
}

/**
 * 机型下拉：关键字搜索走后端（`search_blob` 覆盖 profile_key / model / vendor / 官方别名），
 * 不在前端过滤 5000 行。
 *
 * 后端约定（docs/api.md §4）：
 * - `total` 是过滤后的总数，本页只有 `limit` 条 → `has_more` 时必须提示"请缩窄关键字"；
 * - 查不存在的 target/subtarget 返回 404 `unknown_coordinate`，不是空列表 → 文案要分开，
 *   否则用户分不清"这个子目标真没机型"和"参数传错了"；
 * - 首次查某个 subtarget 会现抓 profiles.json，可能要几秒。
 */
export function DeviceCombobox({
  source,
  version,
  target,
  subtarget,
  vendor,
  disabled,
  placeholder = '搜索机型（型号 / profile_key / 厂商 / 别名）',
  selectedKey,
  selectedLabel,
  testid,
  onPick,
}: Props) {
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  // 250ms 防抖：打字过程中不要每个字符都打一次官方缓存/网络
  const debounced = useDebounced(query.trim(), 250)
  const [items, setItems] = useState<DeviceListItem[]>([])
  const [total, setTotal] = useState<number | null>(null)
  const [hasMore, setHasMore] = useState(false)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<ApiError | null>(null)

  const scoped = Boolean(target && subtarget) || Boolean(vendor)
  const ready = open && Boolean(version) && (scoped || debounced.length > 0)

  useEffect(() => {
    if (!ready) {
      setLoading(false)
      return
    }
    const ctrl = new AbortController()
    setLoading(true)
    setError(null)
    api
      .get<DevicesResponse>(
        '/devices',
        { source, version, target: target || undefined, subtarget: subtarget || undefined, vendor: vendor || undefined, q: debounced || undefined, limit: debounced ? 50 : 200 },
        ctrl.signal,
      )
      .then((res) => {
        setItems(res.devices)
        setTotal(res.total)
        setHasMore(res.has_more)
      })
      .catch((err: unknown) => {
        if ((err as Error)?.name === 'AbortError') return
        setError(err instanceof ApiError ? err : new ApiError(0, { code: 'internal_error', message: String(err) }))
        setItems([])
        setTotal(null)
        setHasMore(false)
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setLoading(false)
      })
    return () => ctrl.abort()
  }, [ready, source, version, target, subtarget, vendor, debounced])

  // 换了入口条件（target/子目标/厂商）就丢掉上一个条件下的结果，避免"看着像没刷新"
  useEffect(() => {
    setItems([])
    setTotal(null)
    setError(null)
  }, [source, target, subtarget, vendor])

  return (
    <div className="space-y-1.5">
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            variant="outline"
            role="combobox"
            aria-expanded={open}
            disabled={disabled || !version}
            data-testid={testid}
            className="w-full justify-between font-normal"
          >
            <span className={selectedKey ? 'truncate font-mono text-sm' : 'truncate text-muted-foreground'}>
              {selectedLabel ?? selectedKey ?? (version ? placeholder : '请先选择版本')}
            </span>
            {loading ? <Loader2 className="size-4 shrink-0 animate-spin" /> : <ChevronsUpDown className="size-4 shrink-0 opacity-50" />}
          </Button>
        </PopoverTrigger>
        <PopoverContent className="w-(--radix-popover-trigger-width) min-w-80 p-0" align="start">
          {/* shouldFilter=false：过滤在后端（search_blob 里有官方别名），前端不再二次过滤 */}
          <Command shouldFilter={false}>
            <CommandInput
              placeholder="输入关键字，例如 carambola / archer c7-v2 / tplink"
              value={query}
              onValueChange={setQuery}
            />
            <CommandList>
              {loading && items.length === 0 ? (
                <div className="px-3 py-6 text-center text-sm text-muted-foreground">
                  查询中…{!scoped && !debounced ? '' : '（首次查某个子目标要现抓 profiles.json，可能要几秒）'}
                </div>
              ) : null}

              {!loading && error ? (
                <div className="px-3 py-4 text-sm">
                  <p className="text-destructive">
                    {error.code === 'unknown_coordinate' ? '这个版本下没有该 target/子目标，请重新选择' : `查询失败【${error.code}】`}
                  </p>
                  <p className="mt-1 text-muted-foreground">{error.message}</p>
                </div>
              ) : null}

              {!loading && !error && items.length === 0 ? (
                <CommandEmpty>
                  {debounced
                    ? `没有匹配"${debounced}"的机型`
                    : scoped
                      ? '这个子目标没有机型数据'
                      : '先输入关键字（机型很多，直接列完没意义）'}
                </CommandEmpty>
              ) : null}

              {items.length > 0 ? (
                <CommandGroup>
                  {items.map((d) => (
                    <CommandItem
                      key={`${d.target}/${d.subtarget}/${d.profile_key}`}
                      value={d.profile_key}
                      keywords={[d.model, d.vendor, `${d.target}/${d.subtarget}`]}
                      onSelect={() => {
                        onPick(d)
                        setOpen(false)
                      }}
                      data-testid="device-option"
                    >
                      <Check className={d.profile_key === selectedKey ? 'opacity-100' : 'opacity-0'} />
                      <span className="min-w-0 flex-1 truncate">
                        {d.vendor} {d.model}
                      </span>
                      <span className="ml-2 shrink-0 font-mono text-xs text-muted-foreground">{d.profile_key}</span>
                    </CommandItem>
                  ))}
                </CommandGroup>
              ) : null}
            </CommandList>
          </Command>
          {hasMore ? (
            <p className="border-t px-3 py-2 text-xs text-muted-foreground" data-testid="device-more-hint">
              共 {total} 个匹配，这里只显示前 {items.length} 个，请缩窄关键字
            </p>
          ) : total !== null && items.length > 0 ? (
            <p className="border-t px-3 py-2 text-xs text-muted-foreground">共 {total} 个匹配</p>
          ) : null}
        </PopoverContent>
      </Popover>
    </div>
  )
}
