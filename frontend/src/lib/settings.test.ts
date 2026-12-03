/**
 * PATCH 语义的单元测试（node --test，Node ≥23.6 原生剥 TS 类型；不加 vitest 依赖）。
 *
 * 为什么单独钉这块：`PUT /api/settings` 是 PATCH，「没传的字段保持原值」。
 * 如果保存时把整个表单原样发过去，用户每点一次「保存」都会把**没动过的口令**发成空串 ——
 * 现象是「只改了并发数，SSH 口令却被清空」，而且界面上完全看不出来。
 * 这类 bug 靠 e2e 很难定位到函数，直接在纯函数上钉死。
 *
 * 运行：`cd frontend && node --test src/lib/`（或 npm run test:unit）。
 */
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'

import { diffPatch, draftErrors, draftFromSettings, sshTestDraft } from './settings.ts'
import type { SettingsResponse } from '../api/types.ts'

const SAVED: SettingsResponse = {
  builder_mode: 'ssh',
  ssh: { host: '192.168.1.9', port: 2223, user: 'builder', password_set: true, password_mask: '••••••••', connect_timeout_secs: 15 },
  ib_max_gb: 20,
  repo_cache_max_gb: 2,
  keep_build_artifacts: 10,
  build_jobs: null,
  auto_refresh: true,
  refresh_interval_hours: 6,
  snapshots_ttl_hours: 24,
  workdir: '/data/builder',
  ib_cache_dir: '/data/ib_cache',
  locked: false,
  limits: {
    ib_max_gb: { min: 1, max: 2000, hint: '太小会在换机型时重新下载' },
    repo_cache_max_gb: { min: 1, max: 2000, hint: '太小会重下' },
    keep_build_artifacts: { min: 0, max: 200, hint: '设 0 产物会被删' },
    build_jobs: { min: 1, max: 64, hint: '留空 = nproc' },
    refresh_interval_hours: { min: 1, max: 168, hint: '0 会死循环' },
    snapshots_ttl_hours: { min: 1, max: 720, hint: '太小会无谓标 stale' },
    ssh_port: { min: 1, max: 65535, hint: '端口范围' },
    ssh_connect_timeout_secs: { min: 1, max: 300, hint: '超时会误报' },
  },
}

describe('diffPatch（PATCH 语义）', () => {
  it('原样草稿 → 空 PATCH（一次多余的字段都不发）', () => {
    assert.deepEqual(diffPatch(SAVED, draftFromSettings(SAVED)), {})
  })

  it('只改 build_jobs → 只发这一个字段，口令绝不出现', () => {
    const d = draftFromSettings(SAVED)
    d.build_jobs = '16'
    assert.deepEqual(diffPatch(SAVED, d), { build_jobs: 16 })
  })

  it('口令留空 = 不修改；填了新值才发；点过「清除」才发空串', () => {
    const untouched = draftFromSettings(SAVED)
    assert.ok(!('ssh_password' in diffPatch(SAVED, untouched)))

    const typed = { ...untouched, ssh_password: 'new-pw' }
    assert.deepEqual(diffPatch(SAVED, typed), { ssh_password: 'new-pw' })

    const cleared = { ...untouched, ssh_password_clear: true }
    assert.deepEqual(diffPatch(SAVED, cleared), { ssh_password: '' })
  })

  it('数值清空 → 发 null（= 恢复代码默认），不是发空串也不是漏字段', () => {
    const saved40 = { ...SAVED, ib_max_gb: 40 }
    const d = draftFromSettings(saved40)
    d.ib_max_gb = ''
    assert.deepEqual(diffPatch(saved40, d), { ib_max_gb: null })
  })

  it('build_jobs 从数值清成空 → null；本来就是 null 再留空 → 不发', () => {
    const saved16 = { ...SAVED, build_jobs: 16 }
    const d = draftFromSettings(saved16)
    d.build_jobs = ''
    assert.deepEqual(diffPatch(saved16, d), { build_jobs: null })

    const same = draftFromSettings(SAVED) // SAVED.build_jobs = null，草稿是 ''
    assert.deepEqual(diffPatch(SAVED, same), {})
  })

  it('切 local + 清 SSH 地址：各字段独立进 PATCH', () => {
    const d = draftFromSettings(SAVED)
    d.builder_mode = 'local'
    d.ssh_host = ''
    assert.deepEqual(diffPatch(SAVED, d), { builder_mode: 'local', ssh_host: '' })
  })

  it('auto_refresh 只在翻转时出现', () => {
    const d = draftFromSettings(SAVED)
    d.auto_refresh = false
    assert.deepEqual(diffPatch(SAVED, d), { auto_refresh: false })
  })
})

describe('draftErrors（前端预拦，判据仍以后端为准）', () => {
  it('超出 limits 的整数按字段报错，范围文案来自后端 limits', () => {
    const d = draftFromSettings(SAVED)
    d.build_jobs = '65'
    d.refresh_interval_hours = '0'
    const errs = draftErrors(d, SAVED.limits)
    const fields = errs.map((e) => e.field)
    assert.ok(fields.includes('build_jobs') && fields.includes('refresh_interval_hours'), JSON.stringify(errs))
    assert.ok(errs.find((e) => e.field === 'build_jobs')!.message.includes('1-64'))
  })

  it('非整数按字段报错', () => {
    const d = draftFromSettings(SAVED)
    d.ib_max_gb = '12.5'
    assert.ok(draftErrors(d, SAVED.limits).some((e) => e.field === 'ib_max_gb'))
  })

  it('ssh 模式下 host/user 为空才拦；local 模式不拦', () => {
    const ssh = draftFromSettings(SAVED)
    ssh.builder_mode = 'ssh'
    ssh.ssh_host = ''
    ssh.ssh_user = ''
    assert.deepEqual(draftErrors(ssh, SAVED.limits).map((e) => e.field).sort(), ['ssh_host', 'ssh_user'])

    const local = { ...ssh, builder_mode: 'local' as const }
    assert.deepEqual(draftErrors(local, SAVED.limits), [])
  })
})

describe('sshTestDraft（测试连接的表单）', () => {
  it('口令留空时不发送该字段（后端用库里已存口令）', () => {
    const d = draftFromSettings(SAVED)
    const body = sshTestDraft(d)
    assert.ok(!('ssh_password' in body))
    assert.equal(body.ssh_port, 2223)
  })

  it('填了新口令就带上', () => {
    const d = { ...draftFromSettings(SAVED), ssh_password: 'typed' }
    assert.equal(sshTestDraft(d).ssh_password, 'typed')
  })
})
