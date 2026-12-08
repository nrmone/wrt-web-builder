/**
 * pkg-i18n 展示纯函数的防回归测试。
 *
 * 盯的是两件最容易做错的事：
 * 1. **miss 收敛成 null**：后端口径是"命中给真值、miss 给 null"，但空串也可能从别处漏进来。
 *    这几个函数是前端唯一的判空收口，空串漏下去就会在界面上渲染出一段空白或 "null"。
 * 2. **告警条只在真失败时出现**：没报错就不该渲染告警条 —— 否则用户天天看到一条
 *    "数据源不可用"，狼来了，真出事时反而不看了。
 */
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'

import { i18nSummary, i18nWarningMessage, noteTitle, zhText } from './pkg-i18n.ts'

describe('zhText：内联中文名', () => {
  it('有值就原样给', () => {
    assert.equal(zhText('终端'), '终端')
    assert.equal(zhText('LuCI App'), 'LuCI App')
  })
  it('null / undefined / 空串一律收敛成 null（不是空串）', () => {
    assert.equal(zhText(null), null)
    assert.equal(zhText(undefined), null)
    assert.equal(zhText(''), null)
  })
})

describe('noteTitle：hover 提示', () => {
  it('有 note 就给 note', () => {
    assert.equal(noteTitle('Web 终端管理'), 'Web 终端管理')
  })
  it('note 缺失或空串就不给 title（zh 已内联，不重复）', () => {
    assert.equal(noteTitle(null), null)
    assert.equal(noteTitle(undefined), null)
    assert.equal(noteTitle(''), null)
  })
})

describe('i18nWarningMessage：告警条文案', () => {
  it('没报错就不出告警（null），别制造狼来了', () => {
    assert.equal(i18nWarningMessage({ lastError: null }), null)
    assert.equal(i18nWarningMessage({ lastError: undefined }), null)
    assert.equal(i18nWarningMessage({ lastError: '' }), null)
  })
  it('从没抓到过（version 空）→ 明说"只显示英文包名"，并带上原因', () => {
    const msg = i18nWarningMessage({ lastError: '无法访问官方站：connect refused', version: null })
    assert.ok(msg)
    assert.match(msg!, /还没抓到手/)
    assert.match(msg!, /只显示英文包名/)
    assert.match(msg!, /connect refused/)
  })
  it('有旧数据但最近一次更新失败 → 说"显示的是旧数据"，绝不能误说"回退英文"', () => {
    // 这条盯的是真实坑：界面此刻显示的是旧中文，文案却说"回退英文"会让用户困惑
    const msg = i18nWarningMessage({ lastError: 'connect timeout', version: '2026.12.6' })
    assert.ok(msg)
    assert.match(msg!, /2026\.12\.6/)
    assert.match(msg!, /旧数据/)
    assert.match(msg!, /connect timeout/)
    assert.doesNotMatch(msg!, /英文/)
  })
})

describe('i18nSummary：设置页状态卡摘要', () => {
  it('没抓过就明说"还没抓过"，而不是显示 0 行让人误以为抓过了是空的', () => {
    const s = i18nSummary({ version: null, rowCount: null, fetchedAt: null })
    assert.match(s, /还没成功抓取过/)
  })
  it('抓过就报行数 + 版本', () => {
    const s = i18nSummary({ version: '2026.12.6', rowCount: 277, fetchedAt: 1765000000 })
    assert.match(s, /277/)
    assert.match(s, /2026\.12\.6/)
  })
})
