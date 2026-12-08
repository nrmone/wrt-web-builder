import { useCallback, useEffect, useMemo, useState } from 'react'
import { ArrowLeft, Check, PlugZap, Save } from 'lucide-react'

import type { CommonPackagesEntry, SettingsResponse, SourceInfo, SourceTestResult, SshTestResult } from '@/api/types'
import { api, ApiError } from '@/api/client'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { useApi } from '@/lib/useApi'
import { invalidTokens, tokensOf } from '@/lib/common-packages'
import { i18nSummary, i18nWarningMessage } from '@/lib/pkg-i18n'
import { usePkgI18nStatus } from '@/lib/usePkgI18n'
import {
  SSH_TEST_FIX_HINT,
  diffPatch,
  draftErrors,
  draftFromSettings,
  sshTestDraft,
  type CommonPackagesDraft,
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
  // 固定行里的保存结果摘要：按现有状态直接派生，不引入新状态。
  // 没有它的话，滚到最底下点保存会看不到任何反馈（完整的「已保存」alert 在固定行上方、已在屏幕外），
  // 只有按钮变灰，容易被当成"没点上，再点一次"。
  const saveStatus =
    issues.length > 0
      ? `${issues.length} 处需要修正`
      : saveErr
        ? `保存失败：${saveErr}`
        : saveMsg
          ? '已保存'
          : dirty
            ? '有未保存的修改'
            : null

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
      {/* 固定行：整页 6 张卡远超一屏，这行不固定就得一路滚回顶部才能点保存。
          取值不是随手挑的：
          - `top` 用 `--app-header-h`（App.tsx 的 ResizeObserver 实测写入）减 1 px：与 header 底边重叠 1 px 而不是留缝，
            留缝卡片会从缝里穿过去；重叠的 1 px 被 header（z-10）的边框盖住看不出来。
          - `z-[5]`：低于 header（10）、高于普通卡片（无 z）→ 卡片从固定行底下滚过去时被盖住。
          - `bg-background/95 + backdrop-blur + border-b`：跟 header 同一套；不加背景卡片文字会从按钮底下透出来。
          - `-mx-4 px-4`：main 是 `max-w-6xl px-4`，负边距让背景盖住左右内边距，否则两侧各留 16 px 透明条。
          - 兜底 0：万一 ResizeObserver 不可用，退化成"贴到视口顶、被 header 盖住"，功能不坏，只是不好看。 */}
      <div
        data-testid="settings-header"
        className="sticky top-[calc(var(--app-header-h,0px)-1px)] z-[5] -mx-4 flex flex-wrap items-center gap-3 border-b bg-background/95 px-4 py-3 backdrop-blur"
      >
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
          {saveStatus ? (
            <span
              className={`text-xs ${issues.length > 0 || saveErr ? 'text-destructive' : 'text-muted-foreground'}`}
              data-testid="settings-save-status"
            >
              {saveStatus}
            </span>
          ) : null}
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

      {/* 下面三条完整 alert 原样保留：它们要列明细（错误字段清单、保存后的生效范围），
          也是 e2e（13-settings）等的 testid；固定行里的摘要只是"滚到页尾也看得见"的那一行。 */}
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

      {/* ── 包名中文名数据源（只读状态 + 手动更新）── */}
      <PkgI18nStatusCard />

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
                想换更安全的方案（密钥登录 / 系统级凭据）是后话。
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
          <Field label="每个源各保留最近多少条构建的产物" id="keep-artifacts-input" testid="keep-artifacts-input"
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

      {/* ── 卡片 6：常用包清单（两源各一份）── */}
      <CommonPackagesCard
        data={data}
        draft={draft}
        locked={locked}
        problemIwrt={fieldIssue('iwrt_common_packages')}
        problemOwrt={fieldIssue('openwrt_common_packages')}
        setEntry={(key, e) =>
          set(key === 'immortalwrt' ? { iwrt_common_packages: e } : { openwrt_common_packages: e })
        }
      />
    </div>
  )
}

/**
 * 常用包清单卡片（plans/feat-common-packages.md §6）。
 *
 * 这里要小心的只有一件事：**「清空」和「恢复默认」是两回事**，界面上必须分开，
 * 因为它们在 PATCH 里是两个不同的值（`""` 与 `null`）。
 * 弄混的现象很具体：用户在框里删光了包名，本意是"我以后都不要这些包"，
 * 结果保存成 `null`（= 回到 `.env` 那份），构建页第 4 步又把那 58 个包原样列出来。
 *
 * 「恢复默认」只填草稿、不自动保存：点了按钮就直接 PUT 会让"我到底改了什么"
 * 在同一个动作里发生两次（填默认 + 落库），中途出错时用户分不清清单停在哪一步。
 */
function CommonPackagesCard({
  data,
  draft,
  locked,
  problemIwrt,
  problemOwrt,
  setEntry,
}: {
  data: SettingsResponse
  draft: SettingsDraft
  locked: boolean
  problemIwrt?: string
  problemOwrt?: string
  setEntry: (key: 'immortalwrt' | 'openwrt', e: CommonPackagesDraft) => void
}) {
  const entries = data.common_packages
  if (!entries) {
    return (
      <Card data-testid="settings-common-packages-card">
        <CardHeader>
          <CardTitle className="text-base">常用包清单</CardTitle>
          <CardDescription>
            后端没有回 `common_packages` 字段：这个后端的版本还没有这个功能（或数据库没升级到 v9）。
            升级后刷新本页就能编辑，其它设置项不受影响。
          </CardDescription>
        </CardHeader>
      </Card>
    )
  }
  return (
    <Card data-testid="settings-common-packages-card">
      <CardHeader>
        <CardTitle className="text-base">常用包清单</CardTitle>
        <CardDescription>
          构建页第 4 步「常用包」区显示的就是这两份清单。它是<b>不分版本</b>的全局清单
          （ImmortalWrt 一份、OpenWrt 一份）：某个版本装不上的包会在构建页第 4 步标出来，
          而不是在这里按版本各存一份 —— 按版本存的话，光 ImmortalWrt 就要维护几十份清单。
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-4">
        <p className="text-xs text-muted-foreground">
          名字用空格或换行分隔。保存时后端会统一<b>转小写、去掉重复、按层排序</b>
          （<code>luci-*</code> → 其它 → <code>lib*</code> → <code>kmod-*</code>），
          所以下面显示的顺序可能与输入时不同 —— 这是保存后的规范顺序，不是清单被改坏了。
          一份清单里 <b>不能有以 <code>-</code> 开头的名字</b>（<code>-dnsmasq</code> 那种"减包"写法只属于构建页第 4 步的
          「追加或移除」框，混进清单里会让这一行到底是加包还是删包说不清）。
        </p>
        <CommonPackagesField
          entry={entries.immortalwrt}
          draft={draft.iwrt_common_packages}
          locked={locked}
          problem={problemIwrt}
          inputId="settings-common-iwrt"
          onChange={(e) => setEntry('immortalwrt', e)}
        />
        <CommonPackagesField
          entry={entries.openwrt}
          draft={draft.openwrt_common_packages}
          locked={locked}
          problem={problemOwrt}
          inputId="settings-common-owrt"
          onChange={(e) => setEntry('openwrt', e)}
        />
        <Alert>
          <AlertTitle>想用 <code>.env</code> 改默认清单？</AlertTitle>
          <AlertDescription className="space-y-1">
            <p>
              清单的<b>初始默认值来自 <code>.env</code></b>（<code>{entries.immortalwrt.env_key}</code> 与
              <code>{entries.openwrt.env_key}</code>）；
              在本页改过一次之后，库里存的那份就<b>覆盖</b> <code>.env</code>，之后改 <code>.env</code> 不再影响它
              （要点「恢复默认」才回到 <code>.env</code> 那份）。
            </p>
            <p>
              改 <code>.env</code> 要 <code>docker compose up -d</code> 重启容器才生效，
              而且 <code>env_file</code> <b>不支持反斜杠续行</b> —— 一份清单必须写在<b>一行</b>里，
              写成多行会被 compose 拆成好几条无效变量。
            </p>
          </AlertDescription>
        </Alert>
      </CardContent>
    </Card>
  )
}

/** 一份清单：textarea + 条数 + 来源徽章 + 「恢复默认」。 */
function CommonPackagesField({
  entry,
  draft,
  locked,
  problem,
  inputId,
  onChange,
}: {
  entry: CommonPackagesEntry
  draft: CommonPackagesDraft
  locked: boolean
  problem?: string
  inputId: string
  onChange: (e: CommonPackagesDraft) => void
}) {
  const draftCount = tokensOf(draft.value).length
  const bad = invalidTokens(draft.value)
  // 来源徽章必须三态分开：只比"框里空不空"分不出「用户明确清空」与「.env 本来就没配」，
  // 前者的正确下一步是"想恢复就点恢复默认"，后者是"去 .env 配一份"。
  const badge = entry.cleared
    ? { text: '已清空（构建页不显示任何常用包）', variant: 'destructive' as const }
    : entry.from === 'db'
      ? { text: '已自定义（覆盖 .env 默认）', variant: 'secondary' as const }
      : entry.from === 'env'
        ? { text: `用的是 ${entry.env_key} 默认`, variant: 'outline' as const }
        : { text: '清单为空（.env 也没配）', variant: 'destructive' as const }
  return (
    <div className="space-y-1">
      <div className="flex flex-wrap items-center gap-2">
        <Label htmlFor={inputId}>{entry.label}（{entry.count} 个）</Label>
        <span className="text-xs text-muted-foreground">草稿 {draftCount} 个</span>
        <Badge variant={badge.variant} data-testid={`${inputId}-from`}>{badge.text}</Badge>
        {draft.restore_default && (
          <Badge variant="outline" data-testid={`${inputId}-restore-pending`}>保存后回到 .env 那份</Badge>
        )}
      </div>
      <textarea
        id={inputId}
        data-testid={inputId}
        className="min-h-24 w-full rounded-md border bg-background px-3 py-2 font-mono text-xs disabled:opacity-50"
        value={draft.value}
        disabled={locked}
        placeholder="curl luci-app-ssr-plus kmod-nft-fullcone …（空格或换行分隔）"
        onChange={(e) => onChange({ value: e.target.value, restore_default: false })}
      />
      <div className="flex flex-wrap items-center gap-2">
        <Button
          variant="outline"
          size="sm"
          className="h-auto px-2 py-0.5 text-xs"
          data-testid={`${inputId}-restore`}
          disabled={locked || draft.restore_default || !entry.restore_default_available}
          // 「恢复默认」= PATCH 里发 null（库里回到未设状态），不是把 default 字符串塞进框里：
          // 发字符串的话，库里存了一份和 .env 内容相同但来源不同的清单，
          // 之后改 .env 就再也影响不到它，而界面上看不出任何区别。
          onClick={() => onChange({ value: entry.default, restore_default: true })}
        >
          <Check /> 恢复 .env 默认{entry.default_count ? `（${entry.default_count} 个）` : ''}
        </Button>
        {!entry.restore_default_available && (
          <span className="text-xs text-muted-foreground">
            <code>{entry.env_key}</code> 没配默认清单，「恢复默认」等于清空；要恢复请先在 <code>.env</code> 里配一份并重启容器。
          </span>
        )}
      </div>
      {problem && <p className="text-xs text-destructive" data-testid={`${inputId}-error`}>{problem}</p>}
      {!problem && bad.length > 0 && (
        <p className="text-xs text-destructive" data-testid={`${inputId}-bad-tokens`}>
          {bad.length} 个名字不合法：{bad.map((b) => `${b.token}（${b.reason}）`).join('；')}
        </p>
      )}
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

/**
 * 包名中文名数据源状态卡（plans/feat-pkg-i18n-cn-display.md §6）。
 *
 * 为什么放在设置页而不是只在构建页报错：中文名数据源是个**只读外部依赖**（跟下载源同类），
 * 它的地址在 `.env` 里配、抓取成败用户在这里一眼看到，还能手动补一次。构建页那条告警条
 * 只在出错时出现；这张卡是"平时也能看"的常驻状态，两处信息互补、不重复。
 *
 * 状态走 `GET /api/packages/i18n/status`（纯本地读、不碰网络），手动更新走
 * `POST /api/packages/i18n/update`。后端没升级时接口 404，这里如实说"读不到"，不崩。
 */
function PkgI18nStatusCard() {
  const status = usePkgI18nStatus()
  const [updating, setUpdating] = useState(false)
  const s = status.data
  // 与构建页告警条同口径：带上 version 才能区分"从没抓到"与"有旧数据但更新失败"
  const warn = i18nWarningMessage({ lastError: s?.last_error, version: s?.version })

  function updateNow() {
    setUpdating(true)
    api
      .post('/packages/i18n/update')
      .then(() => status.refresh())
      // 更新失败不弹错：refresh 会把最新的 last_error 带回来，warn 行会显示原因
      .catch(() => status.refresh())
      .finally(() => setUpdating(false))
  }

  return (
    <Card data-testid="settings-pkg-i18n-card">
      <CardHeader>
        <CardTitle className="text-base">包名中文名（只读数据源）</CardTitle>
        <CardDescription>
          包名旁边显示的中文名来自上游维护的对照表，<b>只用于显示</b>，不参与构建参数（不会写进
          <span className="font-mono"> PACKAGES=</span>，也不影响包名校验）。服务启动时抓一次、之后随定时刷新顺带更新，
          也可以在这里手动补一次。要换数据源改 <span className="font-mono">.env</span> 里的{' '}
          <span className="font-mono">IWRT_PKG_I18N_BASE</span> 再重启服务。
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        <div className="flex flex-wrap items-center gap-2">
          <Badge variant={s?.using_default ? 'secondary' : 'outline'} data-testid="settings-pkg-i18n-origin">
            {s?.using_default ? '内置默认地址' : `来自 ${s?.env_key ?? 'IWRT_PKG_I18N_BASE'}`}
          </Badge>
          <Button
            size="sm"
            variant="outline"
            className="ml-auto"
            disabled={updating || s?.updating === true}
            onClick={updateNow}
            data-testid="settings-pkg-i18n-update"
          >
            {updating ? '更新中…' : '立即更新'}
          </Button>
        </div>
        <p className="font-mono text-xs break-all text-muted-foreground" data-testid="settings-pkg-i18n-base">
          {s?.base_url ?? '—'}
        </p>
        {s ? (
          <p className="text-xs text-muted-foreground" data-testid="settings-pkg-i18n-summary">
            {i18nSummary({ version: s.version, rowCount: s.row_count, fetchedAt: s.fetched_at })}
          </p>
        ) : status.error ? (
          <p className="text-xs text-muted-foreground" data-testid="settings-pkg-i18n-unavailable">
            读不到中文名数据源状态（接口版本偏旧？）。构建页仍能正常用，只是包名没有中文。
          </p>
        ) : (
          <p className="text-xs text-muted-foreground">正在读取状态…</p>
        )}
        {warn ? (
          <p className="text-xs text-warn-foreground" data-testid="settings-pkg-i18n-error">
            {warn}
          </p>
        ) : null}
      </CardContent>
    </Card>
  )
}
