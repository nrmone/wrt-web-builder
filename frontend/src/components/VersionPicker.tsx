import { useState } from 'react'
import { AlertTriangle, RefreshCw } from 'lucide-react'

import { api, ApiError } from '@/api/client'
import type { RefreshVersionsResponse, VersionInfo, VersionsResponse } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { fromNow } from '@/lib/format'
import { staleInfo } from '@/lib/meta'
import { SOURCE_LABEL, type Source } from '@/lib/source'
import { useApi } from '@/lib/useApi'
import { useSpec } from '@/state/spec'

type Notice = { level: 'ok' | 'warn' | 'error'; text: string } | null

/**
 * 版本选择 + 元数据刷新。
 *
 * 两条后端约定要在这里落地：
 * - `GET /api/versions` 最多 3 条（snapshots + 最新两个系列的最新补丁版）；
 * - 同一时刻只允许一个刷新在跑（**两个源共用一把锁**），重复触发返回 409（docs/api.md §2）。
 *
 * `source` 必须由这一页给出：两边版本号一模一样（都有 24.10.7 / 25.12.2），
 * 不带源就分不清这条版本是哪一站的，切页时会出现"版本下拉没变、机型列表却空了"。
 */
export function VersionPicker({ source }: { source: Source }) {
  const { spec, selectVersion } = useSpec()
  const versions = useApi<VersionsResponse>('/versions', { source })
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState<Notice>(null)

  async function refreshVersions() {
    setBusy(true)
    setNotice(null)
    try {
      const res = await api.post<RefreshVersionsResponse>('/refresh', undefined, { scope: 'versions', source })
      versions.refresh()
      setNotice({ level: 'ok', text: `元数据已刷新，共 ${res.count} 个版本` })
    } catch (err) {
      const e = err as ApiError
      // 409 = 已经有一个刷新在跑（后端刻意串行，避免同时打官方站）
      if (e.status === 409) setNotice({ level: 'warn', text: `${e.message}` })
      // 官方站连不上时后端保留缓存，页面不能变成空白
      else if (e.code === 'upstream_unreachable') setNotice({ level: 'warn', text: `${e.message}（当前显示的是上次抓取的数据）` })
      else setNotice({ level: 'error', text: `刷新失败【${e.code}】：${e.message}` })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card data-testid="version-card">
      <CardHeader>
        <CardTitle>1. 选择版本</CardTitle>
        <CardDescription>
          snapshots 与最新两个系列的最新补丁版；数据全部来自 {SOURCE_LABEL[source]} 官方目录，本工具不自建版本表。
        </CardDescription>
        <CardAction className="flex items-center gap-2">
          <span className="text-xs text-muted-foreground" data-testid="meta-fetched-at">
            {versions.loading ? '读取元数据状态…' : `数据抓于 ${fromNow(latestFetchedAt(versions.data?.versions))}`}
          </span>
          <Button
            size="sm"
            variant="outline"
            onClick={refreshVersions}
            disabled={busy || versions.loading}
            data-testid="refresh-versions"
          >
            <RefreshCw className={busy ? 'animate-spin' : ''} />
            {busy ? '刷新中…' : '刷新元数据'}
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent className="space-y-3">
        {versions.error ? (
          <p className="text-sm text-destructive" data-testid="versions-error">
            读不到版本列表【{versions.error.code}】：{versions.error.message}
          </p>
        ) : null}

        <div className="flex flex-wrap gap-2">
          {versions.data?.versions.map((v) => (
            <VersionChip
              key={v.version_number}
              info={v}
              selected={spec.version === v.version_number}
              onSelect={() => {
                selectVersion(v.version_number)
                setNotice(null)
              }}
            />
          ))}
        </div>

        {!versions.loading && !versions.error && versions.data && versions.data.versions.length === 0 ? (
          // testid：双源走查要能断言"另一页还没刷新时是空的"，
          // 而不是把 ImmortalWrt 的版本条显示过来（两页版本号完全相同，看不出来）。
          <p className="text-sm text-muted-foreground" data-testid="versions-empty">
            这一页还没有该源的版本，点上方"刷新元数据"重取。
          </p>
        ) : null}

        <p className="text-sm text-muted-foreground">
          已选版本：
          <span className="font-mono" data-testid="selected-version">
            {spec.version || '（未选）'}
          </span>
          {spec.version ? '' : ' —— 先选版本才能定位机型。'}
        </p>

        {notice ? (
          <p
            data-testid="refresh-notice"
            className={
              notice.level === 'ok'
                ? 'text-sm text-muted-foreground'
                : notice.level === 'warn'
                  ? 'flex items-start gap-2 rounded-md bg-warn px-3 py-2 text-sm text-warn-foreground'
                  : 'flex items-start gap-2 rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive'
            }
          >
            {notice.level !== 'ok' ? <AlertTriangle className="mt-0.5 size-4 shrink-0" /> : null}
            {notice.text}
          </p>
        ) : null}
      </CardContent>
    </Card>
  )
}

function VersionChip({ info, selected, onSelect }: { info: VersionInfo; selected: boolean; onSelect: () => void }) {
  const stale = staleInfo(info)
  return (
    <button
      type="button"
      onClick={onSelect}
      aria-pressed={selected}
      data-testid="version-chip"
      data-version={info.version_number}
      className={
        selected
          ? 'flex flex-col items-start gap-1 rounded-lg border border-primary bg-primary/5 px-4 py-2.5 text-left text-sm font-medium ring-1 ring-primary'
          : 'flex flex-col items-start gap-1 rounded-lg border bg-card px-4 py-2.5 text-left text-sm hover:bg-accent'
      }
    >
      <span>{info.display}</span>
      <span className="flex items-center gap-2 text-xs text-muted-foreground">
        {stale.stale ? <Badge className="bg-warn text-warn-foreground hover:bg-warn">数据可能过期</Badge> : null}
        抓于 {fromNow(info.fetched_at)}
      </span>
    </button>
  )
}

function latestFetchedAt(list: VersionInfo[] | undefined): number | null {
  if (!list?.length) return null
  return Math.max(...list.map((v) => v.fetched_at))
}
