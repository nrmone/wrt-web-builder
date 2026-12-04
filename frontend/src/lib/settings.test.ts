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
  // 两份常用包清单：ImmortalWrt 已经在设置页存过（from=db），OpenWrt 还是 .env 那份
  common_packages: {
    immortalwrt: {
      source: 'immortalwrt',
      label: 'ImmortalWrt',
      env_key: 'IWRT_COMMON_PACKAGES',
      value: 'curl zsh kmod-nft-fullcone',
      count: 3,
      default: 'curl zsh',
      default_count: 2,
      from: 'db',
      cleared: false,
      restore_default_available: true,
    },
    openwrt: {
      source: 'openwrt',
      label: 'OpenWrt',
      env_key: 'OWRT_COMMON_PACKAGES',
      value: 'curl ddns-scripts',
      count: 2,
      default: 'curl ddns-scripts',
      default_count: 2,
      from: 'env',
      cleared: false,
      restore_default_available: true,
    },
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

  /**
   * 常用包清单的三态（决策 2/21）。这三条钉的是最容易搞反的地方：
   * 清空必须发 `""`，恢复默认必须发 `null` —— 弄反的现象是
   * "用户清空了清单，构建页却又把 .env 那 58 个包显示出来"，界面上看不出任何异常。
   */
  it('常用包：没动 → 不发；改了文本 → 发字符串；清空 → 发 ""；恢复默认 → 发 null', () => {
    const untouched = draftFromSettings(SAVED)
    assert.ok(!('iwrt_common_packages' in diffPatch(SAVED, untouched)), '没动过的清单绝不进 PATCH')
    assert.ok(!('openwrt_common_packages' in diffPatch(SAVED, untouched)))

    const edited = draftFromSettings(SAVED)
    edited.iwrt_common_packages.value = 'curl zsh nano'
    assert.deepEqual(diffPatch(SAVED, edited), { iwrt_common_packages: 'curl zsh nano' })

    const cleared = draftFromSettings(SAVED)
    cleared.iwrt_common_packages.value = ''
    assert.deepEqual(diffPatch(SAVED, cleared), { iwrt_common_packages: '' }, '清空发 ""，发 null 就变成「恢复 .env 默认」')

    const restored = draftFromSettings(SAVED)
    restored.openwrt_common_packages.restore_default = true
    assert.deepEqual(diffPatch(SAVED, restored), { openwrt_common_packages: null }, '「恢复默认」发 null（库里回到 NULL），不是把 default 字符串发回去')
  })

  it('两份清单互不串：只改 OpenWrt 时 ImmortalWrt 不出现在 PATCH 里', () => {
    const d = draftFromSettings(SAVED)
    d.openwrt_common_packages.value = 'curl tcpdump'
    const body = diffPatch(SAVED, d)
    assert.deepEqual(body, { openwrt_common_packages: 'curl tcpdump' })
    assert.ok(!('iwrt_common_packages' in body))
  })

  it('老后端没有 common_packages 字段 → 草稿是空串，PATCH 也不会误发', () => {
    const noField = { ...SAVED } as Partial<SettingsResponse>
    delete noField.common_packages
    const d = draftFromSettings(noField as SettingsResponse)
    assert.equal(d.iwrt_common_packages.value, '')
    assert.deepEqual(diffPatch(noField as SettingsResponse, d), {})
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

  it('常用包：非法名字按字段点名（含 -开头与中文逗号），合法清单不报错', () => {
    const d = draftFromSettings(SAVED)
    d.iwrt_common_packages.value = 'curl -dnsmasq luci，zsh a/b'
    const errs = draftErrors(d, SAVED.limits)
    const e = errs.find((x) => x.field === 'iwrt_common_packages')
    assert.ok(e, `该报错：${JSON.stringify(errs)}`)
    // 要点名到具体名字，否则用户对着 58 个名字找不到哪一个错
    assert.ok(e!.message.includes('-dnsmasq') && e!.message.includes('a/b'), e!.message)
    assert.ok(e!.message.includes('不能以 - 开头'), e!.message)
    assert.ok(!errs.some((x) => x.field === 'openwrt_common_packages'), '另一份清单不受影响')
  })

  it('常用包：空清单是合法值（明确清空），不报错', () => {
    const d = draftFromSettings(SAVED)
    d.iwrt_common_packages.value = '   '
    assert.deepEqual(draftErrors(d, SAVED.limits), [])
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
