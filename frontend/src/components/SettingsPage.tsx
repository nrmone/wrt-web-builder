import { useCallback, useEffect, useMemo, useState } from 'react'
import { ArrowLeft, PlugZap, Save } from 'lucide-react'

import type { SettingsResponse, SourceInfo, SourceTestResult, SshTestResult } from '@/api/types'
import { api, ApiError } from '@/api/client'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { useApi } from '@/lib/useApi'
import {
  SSH_TEST_FIX_HINT,
  diffPatch,
  draftErrors,
  draftFromSettings,
  sshTestDraft,
  type SettingsDraft,
} from '@/lib/settings'

/**
 * 设置页（plans/feat-settings-page §5）。
 *
 * 三条硬规则，都在代码里能看到落点：
 * ① **保存走 PATCH**（`diffPatch`）：只发改过的字段。全量发会把没动过的口令框发成空串，
 *    用户只改了并发数却把 SSH 口令清了，界面上还看不出来。
 * ② **构建在跑不能保存**：`locked` 时全部控件置灰 + 文案说明；后端同场景 409 `build_running`
 *    兜底（前端状态可能滞后一秒，双保险比"猜哪个先"可靠）。
 * ③ **口令只进不出**：GET 永远不回明文（只有掩码），所以口令框没有"回填"一说 ——
 *    留空 = 不修改，旁边放一个「清除已存口令」把显式清空做成独立动作，避免空串歧义。
 */
export function SettingsPage({ onExit }: { onExit: () => void }) {
  const { data, loading, error, refresh, setData } = useApi<SettingsResponse>('/settings')
  const [draft, setDraft] = useState<SettingsDraft | null>(null)
  const [saving, setSaving] = useState(false)
  const [saveMsg, setSaveMsg] = useState<string | null>(null)
  const [saveErr, setSaveErr] = useState<string | null>(null)
  const [backendFields, setBackendFields] = useState<Record<string, string>>({})
  const [testing, setTesting] = useState(false)
  const [test, setTest] = useState<SshTestResult | null>(null)
  // 两个下载源当前生效的基址（后端 sources[] 原样回显，这里不自己拼地址）
  const sources = data?.sources ?? []

  // 新数据到达且用户没有未保存的修改时，草稿跟数据走（locked 轮询不会打断正在编辑的表单）
  useEffect(() => {
    if (!data) return
    setDraft((cur) => (cur && Object.keys(diffPatch(data, cur)).length > 0 ? cur : draftFromSettings(data)))
  }, [data])

  // 页面开着时构建结束了要自动解锁：locked 期间每 5s 重取一次，解锁后停止轮询。
  // 不做这事的后果：用户看着灰按钮不知道什么时候能点，只能手动刷新页面。
  useEffect(() => {
    if (!data?.locked) return
    const t = setInterval(refresh, 5000)
    return () => clearInterval(t)
  }, [data?.locked, refresh])

  const set = useCallback((p: Partial<SettingsDraft>) => {
    setSaveMsg(null)
    setDraft((d) => (d ? { ...d, ...p } : d))
  }, [])

  const issues = useMemo(() => (data && draft ? draftErrors(draft, data.limits) : []), [data, draft])
  const dirty = data && draft ? Object.keys(diffPatch(data, draft)).length > 0 : false
  const locked = data?.locked === true

  async function save() {
    if (!data || !draft || issues.length > 0 || !dirty) return
    setSaving(true)
    setSaveErr(null)
    setBackendFields({})
    try {
      const resp = await apiPut(data, draft)
      setData(resp)
      setDraft(draftFromSettings(resp)) // 口令框清空：它已经被消费掉了
      setSaveMsg('已保存。构建并发 / 保留 / 刷新生效即时；正在排队的构建按开始时的旧值跑完。')
    } catch (err) {
      if (err instanceof ApiError) {
        if (err.code === 'build_running') {
          setSaveErr(err.message)
          refresh() // 立刻把 locked 同步到表单上
        } else {
          setSaveErr(err.message)
          setBackendFields(err.fieldErrors)
        }
      } else {
        setSaveErr(String((err as Error)?.message ?? err))
      }
    } finally {
      setSaving(false)
    }
  }

  async function testConn() {
    if (!draft) return
    setTesting(true)
    setTest(null)
    try {
      setTest(await api.post<SshTestResult>('/settings/ssh-test', sshTestDraft(draft)))
    } catch (err) {
      setTest({
        ok: false,
        code: 'internal_error',
        message: err instanceof ApiError ? err.message : String((err as Error)?.message ?? err),
        fix: '服务没回应这个请求；看后端日志',
        addr: `${draft.ssh_user}@${draft.ssh_host}`,
        duration_ms: 0,
      })
    } finally {
      setTesting(false)
    }
  }

  if (loading || (!data && !error)) {
    return <p className="py-10 text-center text-sm text-muted-foreground">读取设置…</p>
  }
  if (!data || !draft) {
    return (
      <Alert variant="destructive" data-testid="settings-load-error">
        <AlertTitle>读不到设置</AlertTitle>
        <AlertDescription>{error?.message ?? '后端没有回应'}</AlertDescription>
      </Alert>
    )
  }

  const fieldIssue = (f: string) => backendFields[f] ?? issues.find((e) => e.field === f)?.message

  return (
    <div className="space-y-4">
      {/* ── 页头 ── */}
      <div className="flex flex-wrap items-center gap-3">
        <Button variant="outline" size="sm" onClick={onExit} data-testid="settings-back">
          <ArrowLeft /> 返回构建页
        </Button>
        <h2 className="text-base font-semibold">设置</h2>
        <span className="text-sm text-muted-foreground">存在 app.db 的 settings 表，改完即时保存；重启不丢</span>
        <div className="ml-auto flex items-center gap-2">
          {locked && (
            <Badge variant="destructive" data-testid="settings-locked-note">
              有构建正在跑，暂存不能修改
            </Badge>
          )}
          <Button onClick={save} disabled={!dirty || issues.length > 0 || saving || locked} data-testid="settings-save">
            <Save /> {saving ? '保存中…' : '保存'}
          </Button>
        </div>
      </div>

      {/* locked 的后果要说人话：不是"坏了"，是"等这条跑完再改" */}
      {locked && (
        <Alert data-testid="settings-locked-explain">
          <AlertTitle>正在构建中</AlertTitle>
          <AlertDescription>
            构建中途改设置会让这条流水线一半用旧值一半用新值（比如清理阶段按新的保留数删旧产物），行为不可预期。
            等它结束后这里会自动解锁，不用刷新页面。
          </AlertDescription>
        </Alert>
      )}

      {(issues.length > 0 || saveErr || saveMsg) && (
        <div className="space-y-2">
          {issues.length > 0 && (
            <Alert variant="destructive" data-testid="settings-error-summary">
              <AlertTitle>{issues.length} 处需要修正</AlertTitle>
              <AlertDescription>
                <ul className="list-disc pl-4">
                  {issues.map((e) => (
                    <li key={e.field}>{e.field}：{e.message}</li>
                  ))}
                </ul>
              </AlertDescription>
            </Alert>
          )}
          {saveErr && (
            <Alert variant="destructive" data-testid="settings-save-error">
              <AlertTitle>保存失败</AlertTitle>
              <AlertDescription>{saveErr}</AlertDescription>
            </Alert>
          )}
          {saveMsg && (
            <Alert data-testid="settings-save-ok">
              <AlertDescription>{saveMsg}</AlertDescription>
            </Alert>
          )}
        </div>
      )}

      {/* ── 下载源（只读）── */}
      <SourceCards sources={sources} />

      {/* ── 卡片 1：构建位置 ── */}
      <Card>
        <CardHeader>
          <CardTitle className="text-base">构建位置</CardTitle>
          <CardDescription>
            在哪里跑 make。本机 = 直接在工具所在容器里构建（要能出网、磁盘够）；
            ssh = 登录一台构建机跑（工具只负责排队、盯日志、取产物）。
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-3">
          <div className="flex gap-2" role="group" aria-label="构建位置">
            <ModeButton
              active={draft.builder_mode === 'local'}
              disabled={locked}
              onClick={() => set({ builder_mode: 'local' })}
              testid="settings-switch-local"
              label="本机（这个容器）"
            />
            <ModeButton
              active={draft.builder_mode === 'ssh'}
              disabled={locked}
              onClick={() => set({ builder_mode: 'ssh' })}
              testid="settings-switch-ssh"
              label="SSH 构建机"
            />
          </div>
          <p className="text-xs text-muted-foreground">
            切到 SSH 后先点「测试连接」再保存；第一次切过去最容易卡在「构建机上没人预建目录」，
            保存后的体检会把缺的目录名和要执行的命令原样列出来。
          </p>
        </CardContent>
      </Card>

      {/* ── 卡片 2：SSH 连接（选了 ssh 才展开） ── */}
      {draft.builder_mode === 'ssh' ? (
        <Card data-testid="settings-ssh-card">
          <CardHeader>
            <CardTitle className="text-base">SSH 构建机</CardTitle>
            <CardDescription>工具用密码登录构建机（sshpass）。端口不是 22 就改，别去改服务器的 sshd。</CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            <Alert variant="destructive" data-testid="settings-ssh-plaintext">
              <AlertTitle>口令在本机 app.db 里是明文存储</AlertTitle>
              <AlertDescription>
                数据库文件没有加密，拿到 app.db 或能执行 sqlite3 的人都能看到它。
                所以请给构建机建一个<b>专用账号</b>（别用 root、别复用已有账号），并限制它能干的机器。
                想换更安全的方案（密钥登录 / 系统级凭据）是后话，见 内部设计记录 04 §4.2。
              </AlertDescription>
            </Alert>

            <div className="grid gap-3 sm:grid-cols-2">
              <Field label="构建机地址" id="settings-ssh-host" testid="settings-ssh-host"
                value={draft.ssh_host} onChange={(v) => set({ ssh_host: v })}
                placeholder="例如 192.168.1.9" problem={fieldIssue('ssh_host')}
            disabled={locked} />
              <Field label="端口" id="settings-ssh-port" testid="settings-ssh-port"
                value={draft.ssh_port} onChange={(v) => set({ ssh_port: v })}
                problem={fieldIssue('ssh_port')} hint={hintOf(data, 'ssh_port')}
            disabled={locked} />
              <Field label="用户名" id="settings-ssh-user" testid="settings-ssh-user"
                value={draft.ssh_user} onChange={(v) => set({ ssh_user: v })}
                placeholder="构建机上的专用账号" problem={fieldIssue('ssh_user')}
            disabled={locked} />
              <div>
                <Label htmlFor="settings-ssh-password">口令</Label>
                <Input
                  id="settings-ssh-password"
                  type="password"
                  autoComplete="new-password"
                  data-testid="settings-ssh-password"
                  value={draft.ssh_password}
                  disabled={locked}
                  onChange={(e) => set({ ssh_password: e.target.value })}
                  placeholder={data.ssh.password_set ? `已保存（${data.ssh.password_mask}），留空 = 不修改` : '构建机口令'}
                />
                <div className="mt-1 flex items-center gap-2">
                  <p className="text-xs text-muted-foreground">
                    {data.ssh.password_set ? '留空表示不修改；测试连接也会用已存口令。' : '还没设置口令；ssh 模式下没有它每次构建都会停在体检。'}
                  </p>
                  {data.ssh.password_set && !draft.ssh_password_clear && (
                    <Button variant="link" size="sm" className="h-auto p-0 text-xs"
                      disabled={locked} data-testid="settings-ssh-clear"
                      onClick={() => set({ ssh_password_clear: true, ssh_password: '' })}>
                      清除已存口令
                    </Button>
                  )}
                  {draft.ssh_password_clear && (
                    <Badge variant="destructive" data-testid="settings-ssh-clear-pending">保存后将清空口令</Badge>
                  )}
                </div>
              </div>
              <Field label="连接超时（秒）" id="settings-ssh-timeout" testid="settings-ssh-timeout"
                value={draft.ssh_connect_timeout_secs} onChange={(v) => set({ ssh_connect_timeout_secs: v })}
                problem={fieldIssue('ssh_connect_timeout_secs')} hint={hintOf(data, 'ssh_connect_timeout_secs')}
            disabled={locked} />
            </div>

            <div className="space-y-2">
              <Button variant="outline" onClick={testConn} disabled={testing} data-testid="settings-ssh-test">
                <PlugZap /> {testing ? '连接中…' : '测试连接'}
              </Button>
              <p className="text-xs text-muted-foreground">
                测的是<b>表单里当前填的值</b>（还没保存也能量），成功标准是在构建机上跑通 <code>echo iwrt-ok</code>。
              </p>
              {test && (
                <div
                  className={test.ok ? 'rounded-md border border-emerald-500/40 bg-emerald-500/10 p-3' : 'rounded-md border border-destructive/40 bg-destructive/10 p-3'}
                  data-testid="settings-test-result"
                >
                  <div className="flex items-center gap-2 text-sm font-medium">
                    <span data-testid="settings-test-code">{test.ok ? '连接成功' : `失败（${test.code}）`}</span>
                    <span className="text-xs font-normal text-muted-foreground">{test.addr} · {test.duration_ms} ms</span>
                  </div>
                  <p className="mt-1 text-sm">{test.message}</p>
                  {!test.ok && (
                    <p className="mt-1 text-xs text-muted-foreground" data-testid="settings-test-fix">
                      {test.fix}
                      {SSH_TEST_FIX_HINT[test.code] ? ` · ${SSH_TEST_FIX_HINT[test.code]}` : ''}
                    </p>
                  )}
                </div>
              )}
            </div>
          </CardContent>
        </Card>
      ) : data.ssh.host ? (
        <p className="text-xs text-muted-foreground" data-testid="settings-ssh-summary">
          当前选了本机。已保存的 SSH 配置（{data.ssh.user}@{data.ssh.host}:{data.ssh.port}）保持原样，切回「SSH 构建机」可再编辑。
        </p>
      ) : null}

      {/* ── 卡片 3：构建并发与保留 ── */}
      <Card>
        <CardHeader>
          <CardTitle className="text-base">构建并发与保留</CardTitle>
          <CardDescription>这两项改完对<b>下一条</b>构建生效；正在跑的那条按开始时的值跑完。</CardDescription>
        </CardHeader>
        <CardContent className="grid gap-3 sm:grid-cols-2">
          <Field label="构建并发数（make -j）" id="build-jobs-input" testid="build-jobs-input"
            value={draft.build_jobs} onChange={(v) => set({ build_jobs: v })}
            placeholder="留空 = 按构建机 nproc"
            problem={fieldIssue('build_jobs')} hint={hintOf(data, 'build_jobs')}
            disabled={locked} />
          <Field label="保留最近多少条构建的产物" id="keep-artifacts-input" testid="keep-artifacts-input"
            value={draft.keep_build_artifacts} onChange={(v) => set({ keep_build_artifacts: v })}
            problem={fieldIssue('keep_build_artifacts')} hint={hintOf(data, 'keep_build_artifacts')}
            disabled={locked} />
        </CardContent>
      </Card>

      {/* ── 卡片 4：缓存容量与位置 ── */}
      <Card data-testid="settings-cache-card">
        <CardHeader>
          <CardTitle className="text-base">工具链与第三方包缓存</CardTitle>
          <CardDescription>
            容量上限可以调；<b>位置不能改</b> —— 它们从 IWRT_DATA_DIR 派生，只在 .env 里挪整个数据目录。
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="grid gap-3 sm:grid-cols-2">
            <Field label="工具链缓存上限（GB）" id="ib-max-gb-input" testid="ib-max-gb-input"
              value={draft.ib_max_gb} onChange={(v) => set({ ib_max_gb: v })}
              problem={fieldIssue('ib_max_gb')} hint={hintOf(data, 'ib_max_gb')}
            disabled={locked} />
            <Field label="仓库复用缓存上限（GB）" id="repo-cache-max-gb-input" testid="repo-cache-max-gb-input"
              value={draft.repo_cache_max_gb} onChange={(v) => set({ repo_cache_max_gb: v })}
              problem={fieldIssue('repo_cache_max_gb')} hint={hintOf(data, 'repo_cache_max_gb')}
            disabled={locked} />
          </div>
          <dl className="grid gap-1 text-sm" data-testid="settings-cache-paths">
            <div className="flex flex-wrap items-baseline gap-2">
              <dt className="text-muted-foreground">构建工作目录（只读）</dt>
              <dd><code data-testid="settings-workdir">{data.workdir}</code></dd>
            </div>
            <div className="flex flex-wrap items-baseline gap-2">
              <dt className="text-muted-foreground">工具链与第三方包缓存目录（只读）</dt>
              <dd><code data-testid="settings-ib-cache-dir">{data.ib_cache_dir}</code></dd>
            </div>
            <p className="text-xs text-muted-foreground">
              两个目录并列，都由 .env 的 IWRT_DATA_DIR 派生（数据目录本身不在本页出现：数据库就住在它里面）。
            </p>
          </dl>
        </CardContent>
      </Card>

      {/* ── 卡片 5：官方元数据刷新 ── */}
      <Card>
        <CardHeader>
          <CardTitle className="text-base">官方元数据刷新</CardTitle>
          <CardDescription>版本 / 机型 / 包索引这些是从官方站抓来的快照，这里定"多久抓一次、多久算过期"。</CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex items-center justify-between gap-4 rounded-md border p-3">
            <div>
              <Label htmlFor="settings-auto-refresh" className="text-sm font-medium">定时自动刷新</Label>
              <p className="text-xs text-muted-foreground">关掉之后版本页不会自己更新，只能手动刷新。</p>
            </div>
            <Switch id="settings-auto-refresh" data-testid="settings-auto-refresh"
              checked={draft.auto_refresh} disabled={locked}
              onCheckedChange={(v) => set({ auto_refresh: v })} />
          </div>
          <div className="grid gap-3 sm:grid-cols-2">
            <Field label="刷新间隔（小时）" id="refresh-interval-input" testid="refresh-interval-input"
              value={draft.refresh_interval_hours} onChange={(v) => set({ refresh_interval_hours: v })}
              problem={fieldIssue('refresh_interval_hours')} hint={hintOf(data, 'refresh_interval_hours')}
            disabled={locked} />
            <Field label="快照有效期（小时）" id="ttl-input" testid="ttl-input"
              value={draft.snapshots_ttl_hours} onChange={(v) => set({ snapshots_ttl_hours: v })}
              problem={fieldIssue('snapshots_ttl_hours')} hint={hintOf(data, 'snapshots_ttl_hours')}
            disabled={locked} />
          </div>
        </CardContent>
      </Card>
    </div>
  )
}

/** PUT 的调用点单独抽出来：PATCH 体由 diffPatch 生成，别在这里手写字段清单。 */
async function apiPut(before: SettingsResponse, draft: SettingsDraft): Promise<SettingsResponse> {
  return api.put<SettingsResponse>('/settings', diffPatch(before, draft))
}

function ModeButton({ active, disabled, onClick, testid, label }: {
  active: boolean; disabled: boolean; onClick: () => void; testid: string; label: string
}) {
  return (
    <Button
      variant={active ? 'default' : 'outline'}
      size="sm"
      disabled={disabled}
      onClick={onClick}
      data-testid={testid}
      aria-pressed={active}
    >
      {label}
    </Button>
  )
}

/** 范围提示直接来自后端 limits（唯一判据），前端不重复维护数字。 */
function hintOf(s: SettingsResponse, field: string): string | undefined {
  const l = s.limits[field]
  return l ? `允许 ${l.min}-${l.max}。${l.hint}` : undefined
}

function Field({ label, id, testid, value, onChange, placeholder, problem, hint, secret, disabled }: {
  label: string; id: string; testid: string; value: string
  onChange: (v: string) => void; placeholder?: string; problem?: string; hint?: string; secret?: boolean; disabled?: boolean
}) {
  return (
    <div>
      <Label htmlFor={id}>{label}</Label>
      <Input
        id={id}
        type={secret ? 'password' : 'text'}
        data-testid={testid}
        value={value}
        disabled={disabled}
        aria-invalid={problem ? true : undefined}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
      />
      {(problem || hint) && (
        <p className={problem ? 'mt-1 text-xs text-destructive' : 'mt-1 text-xs text-muted-foreground'}
          data-testid={`settings-err-${testid}`}>
          {problem ?? hint}
        </p>
      )}
    </div>
  )
}

// ------------------------------------------------------------------ 下载源（只读）

/**
 * 两个下载源的当前生效地址 + 逐源「测试连接」。
 *
 * 为什么这里只读（决策 2 / 5）：源基址是 .env 里的启动快照，不是 settings 表的字段。
 * 运行时能改的话，同一条构建的 ImageBuilder 与包索引会来自两个不同的站
 * —— 产物是混的，而且看不出来。所以后端 PUT 明确拒绝 `download_base` 一类字段，
 * 这里也不放输入框，只把"去哪儿改"写清楚。
 *
 * 「测试连接」打的是刷新版本列表用的同一个路径（后端共用 `RELEASES_INDEX`）：
 * 只 TCP 连上不叫通，基址少写一层时 HTTP 200 但目录里一个版本号都解析不出来，
 * 用户就会看到"测试通过"然后刷新失败。所以这里必须把解析出的版本数一起显示。
 */
function SourceCards({ sources }: { sources: SourceInfo[] }) {
  const [busy, setBusy] = useState<string | null>(null)
  const [results, setResults] = useState<Record<string, SourceTestResult>>({})

  async function test(source: string) {
    setBusy(source)
    try {
      const res = await api.post<SourceTestResult>('/settings/source-test', { source })
      setResults((prev) => ({ ...prev, [source]: res }))
    } catch (err) {
      // 后端这条永不 500，走到这里只可能是网络层/参数层的问题，仍然按数据显示，不弹错误页
      const e = err instanceof ApiError ? err : null
      setResults((prev) => ({
        ...prev,
        [source]: {
          source,
          label: source,
          base_url: '',
          url: '',
          ok: false,
          elapsed_ms: 0,
          code: e?.code ?? 'network_error',
          message: e?.message ?? String((err as Error)?.message ?? err),
        },
      }))
    } finally {
      setBusy(null)
    }
  }

  if (sources.length === 0) {
    // 后端没回 sources[]：多半是版本没跟上。写出来比空着好，否则用户以为只有一个源
    return (
      <Card data-testid="settings-sources-card">
        <CardHeader>
          <CardTitle className="text-base">下载源</CardTitle>
          <CardDescription>后端没回下载源信息（接口版本偏旧？）。构建页仍能正常用，但这里看不到当前生效的地址。</CardDescription>
        </CardHeader>
      </Card>
    )
  }

  return (
    <Card data-testid="settings-sources-card">
      <CardHeader>
        <CardTitle className="text-base">下载源（只读）</CardTitle>
        <CardDescription>
          两个官方站同时配好，构建页各取各自的数据；互不影响，也不存在"切源"这个动作。
          要换地址就改 <span className="font-mono">.env</span> 里对应的变量再重启服务 ——
          这里改了不会被保存（后端会明确拒绝这类字段）：构建中途换源，会让工具链与包索引来自两个不同的站。
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        {sources.map((s) => {
          const r = results[s.source]
          return (
            <div key={s.source} className="space-y-1.5 rounded-md border p-3" data-testid={`settings-source-${s.source}`}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-sm font-medium">{s.label}</span>
                <Badge variant={s.using_default ? 'secondary' : 'outline'} data-testid={`settings-source-${s.source}-origin`}>
                  {s.using_default ? '内置默认地址' : `来自 ${s.env_key}`}
                </Badge>
                <Button
                  size="sm"
                  variant="outline"
                  className="ml-auto"
                  disabled={busy !== null}
                  onClick={() => test(s.source)}
                  data-testid={`settings-source-${s.source}-test`}
                >
                  <PlugZap /> {busy === s.source ? '测试中…' : '测试连接'}
                </Button>
              </div>
              <p className="font-mono text-xs break-all text-muted-foreground" data-testid={`settings-source-${s.source}-base`}>
                {s.base_url}
              </p>
              <p className="text-xs text-muted-foreground">
                改它：<span className="font-mono">{s.env_key}</span>（未设置或留空就用内置默认{' '}
                <span className="font-mono">{s.default_base_url}</span>；填了非法地址会回落成内置默认并在服务日志里报错）
              </p>
              {r ? (
                <p
                  className={
                    r.ok
                      ? 'text-xs text-primary'
                      : 'text-xs text-destructive'
                  }
                  data-testid={`settings-source-${s.source}-result`}
                >
                  {r.ok
                    ? `通了：${r.elapsed_ms} ms，/releases/ 里解析到 ${r.version_entries ?? 0} 个版本目录`
                    : `不通【${r.code ?? 'unknown'}】：${r.message ?? ''}（打的是 ${r.url || s.base_url}）`}
                </p>
              ) : (
                <p className="text-xs text-muted-foreground">
                  没测过。测试打的是刷新版本列表用的同一个路径（含 <span className="font-mono">releases/</span>），
                  连不上或解析不出版本都会照实说。
                </p>
              )}
            </div>
          )
        })}
      </CardContent>
    </Card>
  )
}
