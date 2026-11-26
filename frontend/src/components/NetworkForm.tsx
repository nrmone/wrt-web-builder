import { useMemo, useState } from 'react'
import { Eye, EyeOff, TriangleAlert } from 'lucide-react'

import type { SpecProblem } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { fieldTestId, networkErrors, networkWarnings, SECRET_MASK } from '@/lib/network'
import { useApplyResult } from '@/state/applyResult'
import { useSpec } from '@/state/spec'

/**
 * 第 5 步：网络配置。
 *
 * 这一屏的规则全部照抄后端 `spec.rs::check()`（见 `lib/network.ts`）：前端先拦一遍是为了省一趟
 * 往返和让用户知道"改哪个框"，但**真正的判据在后端** —— 前端漏了某条也只是变成"提交后才报错"，
 * 不会出现前端放行、后端却按另一套标准放行/拒绝的情况。
 */
export function NetworkForm({ backendIssues = [] }: { backendIssues?: SpecProblem[] }) {
  const { spec, patch } = useSpec()
  const { apply, secretsFromRecipe } = useApplyResult()

  const errors = useMemo(() => networkErrors(spec), [spec])
  const warnings = useMemo(() => networkWarnings(spec), [spec])

  // 后端打回的网络字段（field 与前端同名，所以能直接挂到同一个框下面）
  const merged = useMemo(() => {
    const map = new Map<string, SpecProblem>()
    for (const e of errors) map.set(e.field, e)
    // 前端算的是同一套规则，同字段以前端为准（后端那份是提交那一刻的快照，可能已经旧了）
    for (const e of backendIssues) if (!map.has(e.field)) map.set(e.field, e)
    return map
  }, [errors, backendIssues])

  const set = (p: Partial<typeof spec>) => patch(p)

  return (
        // data-gate 是给"提交构建"按钮读的：3.8 的提交按钮 disabled 条件里就并上这一项，
    // 这样"前端拦提交"这件事有一个能被 e2e 直接断言的落点，而不是只有一行红字。
    <Card data-testid="network-panel" data-gate={errors.length > 0 ? 'blocked' : 'ok'}>
      <CardHeader>
        <div className="flex items-start justify-between gap-4">
          <div>
            <CardTitle className="text-base">5. 网络配置</CardTitle>
            <CardDescription>
              这些值会写进固件的 uci-defaults 脚本，刷机后第一次开机就生效。留空的项不写，固件保持出厂默认。
            </CardDescription>
          </div>
          {errors.length > 0 ? (
            <Badge variant="destructive" data-testid="network-error-count">
              {errors.length} 处需要修正
            </Badge>
          ) : (
            <Badge variant="secondary" data-testid="network-error-count">
              校验通过
            </Badge>
          )}
        </div>
      </CardHeader>

      <CardContent className="space-y-5">
        {/* ---------- WAN ---------- */}
        <div className="rounded-md border p-3">
          <div className="flex items-center justify-between gap-4">
            <div>
              <Label htmlFor="net-pppoe-enabled" className="text-sm font-medium">
                WAN 口改用 PPPoE 拨号
              </Label>
              <p className="text-xs text-muted-foreground">
                关着就是保持默认的 DHCP 获取上游地址；光猫拨号的场景才需要打开。
              </p>
            </div>
            <Switch
              id="net-pppoe-enabled"
              checked={spec.pppoe.enabled}
              onCheckedChange={(v) => set({ pppoe: { ...spec.pppoe, enabled: v } })}
              data-testid="net-pppoe-enabled"
            />
          </div>

          {spec.pppoe.enabled ? (
            <div className="mt-3 grid gap-3 sm:grid-cols-2">
              <Field
                label="拨号账号"
                id="net-pppoe-username"
                testid="net-pppoe-username"
                value={spec.pppoe.username}
                onChange={(v) => set({ pppoe: { ...spec.pppoe, username: v } })}
                placeholder="operator 提供的账号，例如 user@isp"
                problem={merged.get('pppoe.username')}
              />
              <Field
                label="拨号密码"
                id="net-pppoe-password"
                testid="net-pppoe-password"
                value={spec.pppoe.password}
                onChange={(v) => set({ pppoe: { ...spec.pppoe, password: v } })}
                secret
                problem={merged.get('pppoe.password')}
                refill={Boolean(apply && secretsFromRecipe?.pppoe_password)}
              />
            </div>
          ) : (
            <p className="mt-2 text-xs text-muted-foreground" data-testid="net-pppoe-off-hint">
              未启用 PPPoE：账号密码留空是正常的，不会因此报错。
            </p>
          )}
        </div>

        {/* ---------- 局域网 / 主机名 / IPv6 ---------- */}
        <div className="grid gap-3 sm:grid-cols-3">
          <Field
            label="LAN IPv4 地址"
            id="net-lan-ip"
            testid="net-lan-ip"
            value={spec.lan_ip}
            onChange={(v) => set({ lan_ip: v })}
            inputMode="numeric"
            problem={merged.get('lan_ip')}
          />
          <Field
            label="主机名"
            id="net-hostname"
            testid="net-hostname"
            value={spec.hostname}
            onChange={(v) => set({ hostname: v })}
            placeholder="留空则用固件默认"
            problem={merged.get('hostname')}
          />
          <div className="flex flex-col justify-center gap-1 rounded-md border p-3">
            <div className="flex items-center justify-between gap-2">
              <Label htmlFor="net-ipv6" className="text-sm font-medium">
                启用 IPv6
              </Label>
              <Switch id="net-ipv6" checked={spec.ipv6} onCheckedChange={(v) => set({ ipv6: v })} data-testid="net-ipv6" />
            </div>
            <p className="text-xs text-muted-foreground">{spec.ipv6 ? '下发 IPv6（默认）' : '关闭 IPv6'}</p>
          </div>
        </div>

        {/* ---------- 无线 ---------- */}
        <div className="rounded-md border p-3">
          <p className="text-sm font-medium">无线（2.4G）</p>
          <div className="mt-2 grid gap-3 sm:grid-cols-2">
            <Field
              label="SSID"
              id="net-wifi-ssid"
              testid="net-wifi-ssid"
              value={spec.wifi.ssid}
              onChange={(v) => set({ wifi: { ...spec.wifi, ssid: v } })}
              placeholder="留空则不改无线配置"
              problem={merged.get('wifi.ssid')}
            />
            <Field
              label="WiFi 密码（PSK）"
              id="net-wifi-key"
              testid="net-wifi-key"
              value={spec.wifi.key}
              onChange={(v) => set({ wifi: { ...spec.wifi, key: v } })}
              secret
              problem={merged.get('wifi.key')}
              refill={Boolean(apply && secretsFromRecipe?.wifi_key)}
            />
          </div>
          {warnings.map((w) => (
            <p key={w.code} className="mt-2 flex items-center gap-1.5 text-xs text-warn" data-testid={`net-warning-${w.code}`}>
              <TriangleAlert className="size-3.5 shrink-0" />
              {w.message}
            </p>
          ))}
        </div>

        {/* ---------- root 口令 ---------- */}
        <div className="grid gap-3 sm:grid-cols-2">
          <Field
            label="root 登录口令"
            id="net-root-password"
            testid="net-root-password"
            value={spec.root_password}
            onChange={(v) => set({ root_password: v })}
            secret
            problem={merged.get('root_password')}
            refill={Boolean(apply && secretsFromRecipe?.root_password)}
          />
          <p className="self-end pb-2 text-xs text-muted-foreground">
            口令只做哈希后写进固件（<code className="font-mono">shadow</code> 里的 <code className="font-mono">$6$…</code>），
            服务端不落明文，构建日志里一律显示为 <code className="font-mono">{SECRET_MASK}</code>。
          </p>
        </div>

        <Summary />
      </CardContent>
    </Card>
  )
}

// ------------------------------------------------------------------ 单个字段

function Field(props: {
  label: string
  id: string
  testid: string
  value: string
  onChange: (v: string) => void
  placeholder?: string
  secret?: boolean
  inputMode?: 'text' | 'numeric'
  problem?: SpecProblem
  refill?: boolean
}) {
  const [show, setShow] = useState(false)
  const invalid = !!props.problem

  return (
    <div className="space-y-1">
      <Label htmlFor={props.id}>{props.label}</Label>
      <div className="flex items-center gap-1.5">
        <Input
          id={props.id}
          type={props.secret && !show ? 'password' : 'text'}
          value={props.value}
          onChange={(e) => props.onChange(e.target.value)}
          placeholder={props.placeholder}
          inputMode={props.inputMode}
          autoComplete="new-password"
          aria-invalid={invalid}
          data-testid={props.testid}
          data-invalid={invalid ? 'true' : 'false'}
          className={invalid ? 'border-destructive' : undefined}
        />
        {props.secret ? (
          <button
            type="button"
            onClick={() => setShow((s) => !s)}
            aria-label={show ? '隐藏' : '显示'}
            data-testid={`net-reveal-${fieldTestId(props.testid)}`}
            className="rounded-md p-2 text-muted-foreground hover:bg-muted"
          >
            {show ? <EyeOff className="size-4" /> : <Eye className="size-4" />}
          </button>
        ) : null}
      </div>

      {props.refill ? (
        <p className="text-xs text-warn" data-testid={`net-refill-${fieldTestId(props.testid)}`}>
          配方里原本填过这一项，但配方不保存密码，需要重填
        </p>
      ) : null}

      {props.problem ? (
        <p className="text-xs text-destructive" data-testid={`net-error-${fieldTestId(props.testid)}`} data-code={props.problem.code}>
          [{props.problem.code}] {props.problem.message}
        </p>
      ) : null}
    </div>
  )
}

// ------------------------------------------------------------------ 配置摘要

/**
 * 口令在这里只出现 `***`，绝不出现明文 —— 页面上任何"给人看一眼确认配置"的地方都该走这条路，
 * 而不是把 spec 里的值直接 dump 出来。
 */
function Summary() {
  const { spec } = useSpec()

  const rows: [string, string][] = [
    ['上网方式', spec.pppoe.enabled ? `PPPoE（账号 ${spec.pppoe.username || '未填'}）` : 'DHCP（默认）'],
    ['LAN IPv4', spec.lan_ip || '未填'],
    ['主机名', spec.hostname || '（用固件默认）'],
    [
      '无线',
      spec.wifi.ssid
        ? `SSID ${spec.wifi.ssid} · ${spec.wifi.key ? `加密（密码 ${SECRET_MASK}）` : '开放网络（无加密）'}`
        : '（不改无线）',
    ],
    ['root 口令', spec.root_password ? SECRET_MASK : '（未设置，用固件默认）'],
    ['IPv6', spec.ipv6 ? '启用' : '关闭'],
  ]

  return (
    <div className="rounded-md bg-muted/60 p-3" data-testid="net-summary">
      <p className="text-xs font-medium text-muted-foreground">配置摘要（口令只显示 {SECRET_MASK}）</p>
      <dl className="mt-2 grid gap-x-6 gap-y-1 text-xs sm:grid-cols-2">
        {rows.map(([k, v]) => (
          <div key={k} className="flex gap-2">
            <dt className="w-20 shrink-0 text-muted-foreground">{k}</dt>
            <dd className="font-mono">{v}</dd>
          </div>
        ))}
      </dl>
    </div>
  )
}
