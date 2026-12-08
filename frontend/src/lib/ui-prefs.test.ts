/**
 * 折叠状态读写的单元测试（node --test，与 settings.test.ts 同一套路）。
 *
 * 钉三件事：
 * ① key 按源分开（两页共用一个开关的话，收起 ImmortalWrt 会把 OpenWrt 页也收起）；
 * ② 只有 '1' 算折叠 —— 缺失、'0'、坏值一律当展开（默认态），存储抛错也当展开；
 * ③ 写不进去不许抛（隐私模式 / 配额满：折叠是便利功能，不能让构建页起不来）。
 *
 * Node 里没有 localStorage 全局，所以测的是接受 StorageLike 的纯函数版；
 * 组件 hook（useCollapsedFlag）只是它们的薄封装。
 */
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'

import { collapsedKey, readCollapsed, writeCollapsed, type StorageLike } from './ui-prefs.ts'

function fakeStore(initial: Record<string, string> = {}): StorageLike & { map: Map<string, string> } {
  const map = new Map(Object.entries(initial))
  return {
    map,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, v),
  }
}

/** 存取本身就会抛的存储（隐私模式 / 被禁用的浏览器）。 */
const throwingStore: StorageLike = {
  getItem: () => {
    throw new Error('SecurityError: storage disabled')
  },
  setItem: () => {
    throw new Error('SecurityError: storage disabled')
  },
}

describe('collapsedKey', () => {
  it('两源两个键，且带 .v1 后缀（与 draftKey 同一命名法）', () => {
    assert.equal(collapsedKey('immortalwrt'), 'wrt.ui.common-pkgs.immortalwrt.v1')
    assert.equal(collapsedKey('openwrt'), 'wrt.ui.common-pkgs.openwrt.v1')
    assert.notEqual(collapsedKey('immortalwrt'), collapsedKey('openwrt'))
  })
})

describe('readCollapsed', () => {
  it("只有 '1' 算折叠", () => {
    assert.equal(readCollapsed(fakeStore({ k: '1' }), 'k'), true)
  })
  it('缺失 / 空串 / 其它值都当展开（坏值不许把页面带崩）', () => {
    for (const v of ['0', '', 'true', 'yes', '01', 'garbage']) {
      assert.equal(readCollapsed(fakeStore({ k: v }), 'k'), false, `坏值 ${JSON.stringify(v)} 应展开`)
    }
    assert.equal(readCollapsed(fakeStore(), 'k'), false, '没存过 = 展开（默认）')
  })
  it('存储抛错时按展开处理，不向上抛', () => {
    assert.equal(readCollapsed(throwingStore, 'k'), false)
  })
})

describe('writeCollapsed', () => {
  it('折叠写 1、展开写 0（往返读回一致）', () => {
    const store = fakeStore()
    writeCollapsed(store, 'k', true)
    assert.equal(store.map.get('k'), '1')
    assert.equal(readCollapsed(store, 'k'), true)
    writeCollapsed(store, 'k', false)
    assert.equal(store.map.get('k'), '0')
    assert.equal(readCollapsed(store, 'k'), false)
  })
  it('写不进去不抛（隐私模式下折叠功能退化为默认值，页面照常起）', () => {
    assert.doesNotThrow(() => writeCollapsed(throwingStore, 'k', true))
  })
})
