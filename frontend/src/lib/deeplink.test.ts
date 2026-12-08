/**
 * `?build=` 深链按源收口的单元测试（node --test，原生剥 TS 类型；不加 vitest 依赖）。
 *
 * 为什么单独钉这块：串页 bug 的现场在浏览器里（产物区冒出一条别人的构建），
 * 但判断全在这几个纯函数里 —— 边界写错（比如把"属于另一页"当成"不存在"去静默
 * 404，或把校验中当成确认）不会报错，只会让某一面悄悄漏内容或多报错。
 * e2e 14 第 5 段在浏览器里复核同一条规则，这里先把纯函数钉死。
 *
 * 运行：`cd frontend && npm test`。
 */
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'

import { adoptBuildId, buildParamFromSearch, ownerFromDetail } from './deeplink.ts'

describe('buildParamFromSearch', () => {
  it('从 ?build= 读出候选 id（?build= 在 search 段，#tab= 在 hash 段互不干扰）', () => {
    assert.equal(buildParamFromSearch('?build=b20261206-091911-afecdc'), 'b20261206-091911-afecdc')
  })

  it('没有参数、空串、纯空格都当没有', () => {
    assert.equal(buildParamFromSearch(''), null)
    assert.equal(buildParamFromSearch('?tab=settings'), null)
    assert.equal(buildParamFromSearch('?build='), null)
    assert.equal(buildParamFromSearch('?build=%20%20'), null)
  })

  it('不像构建 id 的值当没有 —— 不为它白打一次校验请求', () => {
    assert.equal(buildParamFromSearch('?build=foo'), null)
    assert.equal(buildParamFromSearch('?build=../../etc/passwd'), null)
    assert.equal(buildParamFromSearch('?build=<script>alert(1)</script>'), null)
    assert.equal(buildParamFromSearch('?build=b20261206 091911 afecdc'), null) // 空格不是 id 的一部分
  })

  it('形状对但已不存在的 id（老书签）必须放行 —— 404 保持现状，别被形状检查吞掉', () => {
    // b0000000-000000-deadbe 不是真实 id，但形状是对的：
    // 它要走完校验落到 missing，让三句"读不到"文案照旧出现
    assert.equal(buildParamFromSearch('?build=b0000000-000000-deadbe'), 'b0000000-000000-deadbe')
  })
})

describe('ownerFromDetail', () => {
  const base = { pageSource: 'openwrt' as const, loading: false, notFound: false }

  it('详情还在飞 → pending（先当没有，不闪别人的内容）', () => {
    assert.equal(ownerFromDetail({ ...base, loading: true, detailSource: null }), 'pending')
  })

  it('详情 404 → missing（这条不存在，交给下游照旧报）', () => {
    assert.equal(ownerFromDetail({ ...base, notFound: true, detailSource: null }), 'missing')
  })

  it('source 与本页一致 → mine', () => {
    assert.equal(ownerFromDetail({ ...base, detailSource: 'openwrt' }), 'mine')
    assert.equal(ownerFromDetail({ ...base, pageSource: 'immortalwrt', detailSource: 'immortalwrt' }), 'mine')
  })

  it('source 与本页不一致 → theirs（串页的那一条，永久当没有）', () => {
    assert.equal(ownerFromDetail({ ...base, detailSource: 'immortalwrt' }), 'theirs')
    assert.equal(ownerFromDetail({ ...base, pageSource: 'immortalwrt', detailSource: 'openwrt' }), 'theirs')
  })

  it('没数据也没报错的兜底 → missing（让下游照旧报，不静默）', () => {
    assert.equal(ownerFromDetail({ ...base, detailSource: null }), 'missing')
  })
})

describe('adoptBuildId —— 定案的四条边界', () => {
  it('边界 1：本页刚提交的 id 立刻生效，不等校验（否则提交完产物区先空一下再冒出来）', () => {
    assert.equal(
      adoptBuildId({ candidate: 'b20261206-091911-afecdc', owner: 'pending', createdHere: true }),
      'b20261206-091911-afecdc',
    )
  })

  it('边界 2：校验中先当没有 —— 空态比闪别人的内容强', () => {
    assert.equal(adoptBuildId({ candidate: 'b20261206-091911-afecdc', owner: 'pending', createdHere: false }), null)
  })

  it('边界 3：属于另一页 → 永久当没有（URL 不动是调用方的事，这里只负责不交下去）', () => {
    assert.equal(adoptBuildId({ candidate: 'b20261206-091911-afecdc', owner: 'theirs', createdHere: false }), null)
  })

  it('边界 4：详情 404 → 照旧交给下游（三句"读不到"文案保持现状，不顺手静默）', () => {
    assert.equal(
      adoptBuildId({ candidate: 'b0000000-000000-deadbe', owner: 'missing', createdHere: false }),
      'b0000000-000000-deadbe',
    )
  })

  it('确认属于本页 → 生效', () => {
    assert.equal(
      adoptBuildId({ candidate: 'b20261206-091911-afecdc', owner: 'mine', createdHere: false }),
      'b20261206-091911-afecdc',
    )
  })

  it('没有候选 → 没有', () => {
    for (const owner of ['mine', 'theirs', 'pending', 'missing'] as const) {
      assert.equal(adoptBuildId({ candidate: null, owner, createdHere: false }), null)
    }
  })
})

describe('整条链路：串页现场复演', () => {
  // 用户撞到的那条：ImmortalWrt 页构建出 b20261206-091911-afecdc，
  // URL 变成 /?build=b20261206-091911-afecdc#tab=immortalwrt，切到 OpenWrt 页。
  const CANDIDATE = 'b20261206-091911-afecdc'

  it('OpenWrt 页冷启动这条深链 → 两个面板都拿不到它（等同没有 ?build=）', () => {
    const candidate = buildParamFromSearch(`?build=${CANDIDATE}`)
    const owner = ownerFromDetail({ pageSource: 'openwrt', loading: false, notFound: false, detailSource: 'immortalwrt' })
    assert.equal(owner, 'theirs')
    assert.equal(adoptBuildId({ candidate, owner, createdHere: false }), null)
  })

  it('切回 ImmortalWrt 页 → 同一个候选接回', () => {
    const candidate = buildParamFromSearch(`?build=${CANDIDATE}`)
    const owner = ownerFromDetail({ pageSource: 'immortalwrt', loading: false, notFound: false, detailSource: 'immortalwrt' })
    assert.equal(owner, 'mine')
    assert.equal(adoptBuildId({ candidate, owner, createdHere: false }), CANDIDATE)
  })

  it('404 深链两页都报（missing 与页面无关）', () => {
    const candidate = buildParamFromSearch('?build=b0000000-000000-deadbe')
    for (const pageSource of ['immortalwrt', 'openwrt'] as const) {
      const owner = ownerFromDetail({ pageSource, loading: false, notFound: true, detailSource: null })
      assert.equal(adoptBuildId({ candidate, owner, createdHere: false }), candidate)
    }
  })
})