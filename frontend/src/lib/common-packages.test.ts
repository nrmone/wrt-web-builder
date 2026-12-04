/**
 * 「常用包」区 chip 状态与统计的单元测试（node --test）。
 *
 * 为什么单独钉：这些判断决定了**能不能点、点了会不会加包**。弄错方向的两种后果都很具体：
 * - 把「未校验」当「不存在」置灰 → 用户加不了其实装得上的 kmod，只能退回手输包名；
 * - 把「已在出厂」当可点 → 反复点同一个包，已选列表里塞进重复项。
 *
 * 排序判据**不在这里测**：清单排序只在后端一处（`crates/server/src/pkglist.rs`），
 * 前端再排一遍一定会有两边顺序不一致的那天。
 */
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'

import { chipAction, commonChips, commonStats, invalidTokens, statsLine, tokensOf } from './common-packages.ts'
import type { CommonPackagesStateResponse } from '../api/types.ts'

const STATE: CommonPackagesStateResponse = {
  source: 'immortalwrt',
  version: '25.12.2',
  target: 'x86',
  subtarget: '64',
  profile: 'x86_64_generic',
  list: { value: 'curl dnsmasq-full zsh kmod-nft-fullcone luci', count: 5, empty: false },
  index: {
    feed: { status: 'ok', count: 9000 },
    target: { status: 'ok', count: 12 },
    kmods: { status: 'ok', count: 480, dir: '6.12.103-1-0413601b' },
  },
  factory_basis: 'default_packages',
  factory_count: 59,
  items: [
    { name: 'curl', state: 'factory' },
    { name: 'dnsmasq-full', state: 'selectable', scope: 'feed', conflict: 'dnsmasq' },
    { name: 'zsh', state: 'selectable', scope: 'feed' },
    { name: 'kmod-nft-fullcone', state: 'selectable', scope: 'kmods' },
    { name: 'luci', state: 'not_in_index', scope: 'feed' },
  ],
}

describe('invalidTokens / tokensOf', () => {
  it('以 - 开头、含中文标点、含斜杠都被点名，且原因各不相同', () => {
    const bad = invalidTokens('curl -dnsmasq luci，zsh a/b')
    assert.deepEqual(bad.map((b) => b.token), ['-dnsmasq', 'luci，zsh', 'a/b'])
    assert.match(bad[0]!.reason, /不能以 - 开头/)
    assert.match(bad[1]!.reason, /中文标点/)
    assert.match(bad[2]!.reason, /只能含字母/)
  })

  it('合法名字一个都不报（含 . _ + @ 与数字开头）', () => {
    assert.deepEqual(invalidTokens('luci-app-argon-config kmod-crypto-lib_chacha20poly1305 6in4 python3.11 tcpdump kmod-rt2800-pci'), [])
  })

  it('首字符必须是字母或数字：`@ssl`、`.hidden`、`+x` 都不合法', () => {
    assert.deepEqual(invalidTokens('@ssl .hidden +x').map((b) => b.token), ['@ssl', '.hidden', '+x'])
  })

  it('tokensOf 去重、小写，但**保持原顺序**（排序是后端的事）', () => {
    assert.deepEqual(tokensOf('zsh curl CURL kmod-b luci-a'), ['zsh', 'curl', 'kmod-b', 'luci-a'])
  })
})

describe('commonChips（四类态 + 已选）', () => {
  it('feed 索引没就绪 → 整块不可点，原因写的是「索引还没建好」', () => {
    const chips = commonChips(STATE, [], true)
    assert.equal(chips.length, 5)
    assert.ok(chips.every((c) => !c.clickable))
    assert.match(chips[0]!.hint, /包索引还没建好/)
  })

  it('kmods / targets 挂了不影响别的 chip：只有那一类带「未校验」并且仍可点', () => {
    const partial: CommonPackagesStateResponse = {
      ...STATE,
      index: { ...STATE.index, kmods: { status: 'failed', count: 0, dir: null } },
      items: STATE.items.map((i) => (i.name.startsWith('kmod') ? { ...i, state: 'unverified' } : i)),
    }
    const chips = commonChips(partial, [], false)
    const kmod = chips.find((c) => c.name === 'kmod-nft-fullcone')!
    assert.equal(kmod.badge, '未校验')
    assert.ok(kmod.clickable, '未校验不是不存在，不能置灰（决策 16）')
    const zsh = chips.find((c) => c.name === 'zsh')!
    assert.equal(zsh.badge, '')
    assert.ok(zsh.clickable)
  })

  it('已在出厂 / 索引没有 → 不可点并带徽章；可添加的没有徽章', () => {
    const chips = commonChips(STATE, [], false)
    // Map + 非空断言：数组下标在 noUncheckedIndexedAccess 下是 `T | undefined`，
    // 取不到名字时应当在这里直接炸，而不是让断言去比对 undefined
    const by = new Map(chips.map((c) => [c.name, c]))
    const curl = by.get('curl')!
    const luci = by.get('luci')!
    const zsh = by.get('zsh')!
    assert.equal(curl.badge, '已在出厂')
    assert.equal(curl.clickable, false)
    assert.match(curl.hint, /近似判据/)
    assert.equal(luci.badge, '索引没有')
    assert.equal(luci.clickable, false)
    assert.equal(zsh.badge, '')
    assert.equal(zsh.clickable, true)
  })

  it('已选中的 chip：不可点（防误删），提示走已选列表的 X；再点也不会取消', () => {
    const chips = commonChips(STATE, ['zsh'], false)
    const zsh = chips.find((c) => c.name === 'zsh')!
    assert.equal(zsh.selected, true)
    assert.equal(zsh.clickable, false)
    assert.match(zsh.hint, /要删用它旁边的 X/)
    assert.deepEqual(chipAction(zsh), { add: false, note: 'zsh 已经在已选列表里了（要删用已选列表里的 X）' })
  })

  it('conflict 会写进提示：换掉出厂的 dnsmasq 还要手填 -dnsmasq', () => {
    const chips = commonChips(STATE, [], false)
    const d = chips.find((c) => c.name === 'dnsmasq-full')!
    assert.equal(d.conflict, 'dnsmasq')
    assert.match(d.hint, /手填 -dnsmasq/)
    const act = chipAction(d)
    assert.equal(act.add, true)
    assert.match(act.note, /手填 -dnsmasq/)
  })

  it('名字非法（老库里存的）→ 不可点，原因来自后端', () => {
    const st: CommonPackagesStateResponse = {
      ...STATE,
      items: [{ name: 'a/b', state: 'invalid', reason: '只能含字母、数字和 `._+@-`' }],
    }
    const c = commonChips(st, [], false)[0]!
    assert.equal(c!.badge, '名字非法')
    assert.equal(c!.clickable, false)
    assert.match(c!.hint, /只能含字母/)
  })

  it('state 为 null（接口还没回来）→ 空列表，不崩', () => {
    assert.deepEqual(commonChips(null, ['zsh'], false), [])
  })
})

describe('统计与动作', () => {
  it('统计把五类分开数，分母是清单条数', () => {
    const chips = commonChips(STATE, ['zsh'], false)
    const s = commonStats(chips)
    assert.equal(s.total, 5)
    assert.equal(s.factory, 1)
    assert.equal(s.missing, 1)
    assert.equal(s.selected, 1)
    // dnsmasq-full 与 kmod-nft-fullcone 可点，zsh 虽可点但已选 → 不计入可添加
    assert.equal(s.addable, 2)
    assert.equal(statsLine(s), '清单 5 / 可添加 2 / 已选 1 / 已在出厂 1 / 索引没有 1')
  })

  it('整块置灰时可添加是 0（界面据此解释"为什么一个都点不动"）', () => {
    const s = commonStats(commonChips(STATE, [], true))
    assert.equal(s.addable, 0)
  })

  it('chipAction：可添加 → 加一个；已选 / 不可点 → 只出提示', () => {
    const chips = commonChips(STATE, [], false)
    const add = chips.find((c) => c.name === 'zsh')!
    assert.equal(chipAction(add).add, true)
    assert.match(chipAction(add).note, /已加入 zsh/)
    const factory = chips.find((c) => c.name === 'curl')!
    assert.equal(chipAction(factory).add, false)
    assert.match(chipAction(factory).note, /curl：/)
  })
})
