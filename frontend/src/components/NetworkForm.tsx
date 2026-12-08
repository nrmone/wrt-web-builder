import { useMemo, useState } from 'react'
import { Eye, EyeOff } from 'lucide-react'

import type { SpecProblem } from '@/api/types'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { fieldTestId, networkErrors, SECRET_MASK } from '@/lib/network'
import { useApplyResult } from '@/state/applyResult'
import { useSpec } from '@/state/spec'

/**
 * 第 7 步：网络配置。
 *
 * 这一屏的规则全部照抄后端 `spec.rs::check()`（见 `lib/network.ts`）：前端先拦一遍是为了省一趟
 * 往返和让用户知道"改哪个框"，但**真正的判据在后端** —— 前端漏了某条也只是变成"提交后才报错"，
 * 不会出现前端放行、后端却按另一套标准放行/拒绝的情况。
 *
 * 卡片里就三行（无线配置已下线，卡片底部的「配置摘要」也删了 ——
 * 那份"口令只显示 `***`"的展示合并到第 10 步提交卡片的 `build-summary`，一处就够）：
 * ① WAN：PPPoE 拨号 ② LAN IP + 主机名 ③ root 口令 + 保留 IPv6。
 */
export function NetworkForm({ backendIssues = [] }: { backendIssues?: SpecProblem[] }) {
  const { spec, patch } = useSpec()
  const { apply, secretsFromRecipe } = useApplyResult()

  const errors = useMemo(() => networkErrors(spec), [spec])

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
            <CardTitle className="text-base">6. 网络配置</CardTitle>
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

      <CardContent className="space-y-4">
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

        {/* ---------- 局域网 IP / 主机名 ---------- */}
        <div className="grid gap-3 sm:grid-cols-2">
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
        </div>

        {/* ---------- root 口令 / 保留 IPv6 ---------- */}
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="space-y-1">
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
            <p className="text-xs text-muted-foreground">
              口令只做哈希后写进固件（<code className="font-mono">shadow</code> 里的 <code className="font-mono">$6$…</code>），
              服务端不落明文，构建日志里一律显示为 <code className="font-mono">{SECRET_MASK}</code>。
            </p>
          </div>

          <div className="flex flex-col justify-center gap-1 rounded-md border p-3">
            <div className="flex items-center justify-between gap-2">
              <Label htmlFor="net-ipv6" className="text-sm font-medium">
                保留 IPv6
              </Label>
              <Switch id="net-ipv6" checked={spec.ipv6} onCheckedChange={(v) => set({ ipv6: v })} data-testid="net-ipv6" />
            </div>
            {/* 两态注释：开 = 什么都不动；关 = 两层彻底禁用，并把「彻底」的边界写在人话里
                （uci 语义层 + 设备层 disable_ipv6，内核仍编译 IPv6、回环 ::1 保留），不吹成内核级禁用 */}
            <p className="text-xs text-muted-foreground">
              {spec.ipv6
                ? '保留 IPv6（默认）：不改官方默认配置，IPv6 照常下发'
                : '会彻底禁用 IPv6：LAN 不再拿到 IPv6 前缀/地址，wan6 停用，每个网口连 link-local（fe80::）都清掉；内核里 IPv6 仍编译在里面（回环 ::1 保留），需要 IPv6 的功能（6in4 隧道、DDNS v6、odhcpd）会失效'}
            </p>
          </div>
        </div>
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
        <p className="text-xs text-warn-foreground" data-testid={`net-refill-${fieldTestId(props.testid)}`}>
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
