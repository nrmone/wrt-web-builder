/**
 * 3.3 机型三入口：三条路径都选中同一个机型、写同一份坐标；切版本清空下游。
 * 跑法：node e2e/03-devices.mjs
 *
 * 顺带把"补齐全部机型数据"（POST /api/prefetch + 轮询 meta-status）真跑一遍：
 * 这条路径平时不点就永远没人验过，而厂商入口缺了它就是"厂商只有几家"的假象。
 */
import { BASE, openPage, report, shot } from './helpers.mjs'

const VERSION = process.env.E2E_VERSION ?? '25.12.2'
const DEVICE = '8dev_carambola2'

const { browser, page, problems } = await openPage({ allowSseNoise: true })
let ok = true

await page.goto(BASE, { waitUntil: 'networkidle' })
await page.getByTestId('version-chip').first().waitFor()

// ---------- 0. 没选版本时，机型卡不许操作 ----------
ok &= (await page.getByTestId('device-combo-target').isDisabled()) ? log('未选版本时机型下拉禁用') : fail('未选版本时机型下拉竟然可用')
await page.getByTestId('tab-target').click()
ok &= (await page.getByTestId('select-target').isDisabled()) ? log('未选版本时 target 禁用') : fail('未选版本时 target 可用')
ok &= (await page.locator('main').innerText()).includes('还没有选中机型') ? log('显示"还没有选中机型"') : fail('缺"还没有选中机型"提示')

// ---------- 1. 选版本 → 入口 1 三级级联 ----------
await page.getByTestId('version-chip').filter({ hasText: VERSION }).first().click()
ok &= await waitEnabled('select-target') ? log('选版本后 target 变为可用') : fail('选版本后 target 仍禁用')
await page.getByTestId('select-target').click()
await page.getByRole('option', { name: /ath79/ }).first().click()
ok &= await waitEnabled('select-subtarget') ? log('选了 target 后子目标变为可用') : fail('子目标仍禁用')

const subTrigger = page.getByTestId('select-subtarget')
await subTrigger.click()
// Radix 的 option 里 arch/机型数在嵌套 span，innerText 拿不全，统一取 textContent
const subOptions = await page.getByRole('option').evaluateAll((els) => els.map((e) => e.textContent ?? ''))
const withArch = subOptions.filter((t) => /mips_24kc · \d+ 机型/.test(t))
ok &= withArch.length > 0 ? log(`子目标行带 arch 与机型数：${withArch[0].replace(/\s+/g, ' ')}`) : fail(`没有一条子目标显示 arch/机型数：${JSON.stringify(subOptions)}`)
const noArch = subOptions.filter((t) => !t.includes(' · '))
if (noArch.length > 0) {
  // 已知后端问题（见 PLAN.md「已知问题」）：meta_targets.arch_packages 为 NULL，
  // 而 meta_devices 里同子目标有 364 条 arch=mips_24kc。前端只能降级为只显示名字。
  console.log(`⚠ 已知问题：${noArch.join('、')} 的 arch/机型数为 null，前端降级为只显示名字`)
}
await page.getByRole('option', { name: /generic/ }).first().click()

ok &= await waitEnabled('device-combo-target') ? log('选了子目标后机型下拉变为可用') : fail('机型下拉仍禁用')
ok &= await selectDevice('device-combo-target', 'carambola', DEVICE)

const summary1 = await summary()
ok &= summary1.includes('Carambola2') && summary1.includes('ath79/generic') && summary1.includes('mips_24kc')
  ? log(`入口1 摘要：${summary1}`)
  : fail(`入口1 摘要不对：${summary1}`)

// ---------- 2. 入口 3：关键字搜索（跨 target，含 archer-c7-v2 / tplink） ----------
await page.getByTestId('tab-search').click()
ok &= await selectDevice('device-combo-search', 'c7-v2', 'tplink_archer-c7-v2')
const summary2 = await summary()
ok &= summary2.includes('Archer C7') && summary2.includes('tplink_archer-c7-v2')
  ? log(`入口3 摘要（c7-v2 命中）：${summary2}`)
  : fail(`入口3 c7-v2 摘要不对：${summary2}`)

// tplink 命中很多 → 必须提示"请缩窄关键字"，不能让用户以为只有这些
await openCombo('device-combo-search')
await typeQuery('tplink')
const hint = await page.getByTestId('device-more-hint').innerText()
ok &= /共 \d+ 个匹配.*请缩窄关键字/.test(hint.replace(/\s+/g, ' ')) ? log(`has_more 提示：${hint.replace(/\s+/g, ' ')}`) : fail(`缺 has_more 提示：${hint}`)
await page.keyboard.press('Escape')

// ---------- 3. 入口 2：厂商（含覆盖度提示 + 预取） ----------
await page.getByTestId('tab-vendor').click()
const coverage = await page.getByTestId('vendor-coverage').innerText()
ok &= /机型数据覆盖：\s*\d+\/\d+/.test(coverage.replace(/\s+/g, ' ')) ? log(`覆盖度：${coverage.replace(/\s+/g, ' ')}`) : fail(`覆盖度显示异常：${coverage}`)

const before = await vendorCount()
ok &= before > 0 ? log(`预取前厂商数 = ${before}`) : fail(`预取前厂商数为 0`)

// 覆盖不完整时这条提示必须显示（docs/api.md §6）；已经预取过就跳过相关断言，脚本要能重复跑
const covText = await page.getByTestId('vendor-coverage').innerText()
const coverageIncomplete = covText.includes('不完整')
if (coverageIncomplete) {
  const hintText = await page.locator('main p').filter({ hasText: '厂商列表' }).first().innerText().catch(() => '')
  ok &= hintText.length > 0 ? log(`覆盖不完整提示：${hintText.slice(0, 60)}…`) : fail('缺"厂商列表只覆盖部分子目标"提示')
} else {
  log('机型数据已完整（此前预取过），跳过预取步骤')
}

// 先确认厂商入口本身能用（预取前 ath79/generic 已加载，8devices 在里面）
await page.getByTestId('select-vendor').click()
const has8dev = await page.getByTestId('vendor-option').filter({ hasText: '8devices' }).count()
ok &= has8dev > 0 ? log('厂商下拉含 8devices') : fail('厂商下拉里没有 8devices')
await page.getByTestId('vendor-option').filter({ hasText: '8devices' }).first().click()
ok &= await selectDevice('device-combo-vendor', 'carambola', DEVICE)
const summary3 = await summary()
ok &= summary3.includes(DEVICE) && summary3.includes('Carambola2')
  ? log(`入口2 摘要（厂商路径）：${summary3}`)
  : fail(`入口2 摘要不对：${summary3}`)

// 真跑预取（只有覆盖不完整时才跑；跑过一轮后 coverage complete，脚本仍可重复跑）
if (coverageIncomplete) {
  await page.getByTestId('prefetch-button').click()
  await page.getByTestId('prefetch-note').waitFor({ timeout: 15000 })
  const prefetchNote = await page.getByTestId('prefetch-note').innerText()
  ok &= prefetchNote.length > 0 ? log(`预取已启动：${prefetchNote.slice(0, 70)}…`) : fail('预取无反馈')
  ok &= (await page.getByTestId('prefetch-button').isDisabled()) ? log('预取进行中按钮禁用（避免重复触发）') : fail('预取中按钮没禁用')
  // 等覆盖度推进（最多 3 分钟），完成后厂商列表应刷新
  const deadline = Date.now() + 180000
  let after = before
  while (Date.now() < deadline) {
    await page.waitForTimeout(6000)
    after = await vendorCount()
    if (after > before) break
  }
  ok &= after > before ? log(`预取后厂商数 ${before} → ${after}（覆盖度提示会随之下线）`) : fail(`预取 3 分钟内厂商数没变化（${before} → ${after}）`)
}

await shot(page, '03-devices-vendor.png', false)

// ---------- 4. 切版本清空下游 ----------
await page.getByTestId('version-chip').filter({ hasText: /24\.10\./ }).first().click()
await page.waitForTimeout(800)
const mainText = await page.locator('main').innerText()
ok &= mainText.includes('还没有选中机型') ? log('切版本后回到"还没有选中机型"') : fail('切版本后机型摘要没清空')
await page.getByTestId('tab-target').click() // TabsContent 会卸载非当前页签，要先切回去再读下拉
const targetText = await page.getByTestId('select-target').innerText()
ok &= /选择 target/.test(targetText) ? log('切版本后 target 回到未选') : fail(`切版本后 target 残留：${targetText}`)
const subTargetText = await page.getByTestId('select-subtarget').innerText().catch(() => '')
ok &= subTargetText === '' || /选择子目标/.test(subTargetText) ? log('切版本后子目标回到未选') : fail(`切版本后子目标残留：${subTargetText}`)
const comboText = await page.getByTestId('device-combo-target').innerText()
ok &= !comboText.includes(DEVICE) ? log('切版本后机型下拉清空') : fail(`切版本后机型残留：${comboText}`)

// 再选回目标组合，留给后续步骤
await page.getByTestId('version-chip').filter({ hasText: VERSION }).first().click()
await page.waitForTimeout(300)

const file = await shot(page, '03-devices.png')
ok &= report('03 机型三入口', problems)

console.log(`截图：${file}`)
await browser.close()
process.exit(ok ? 0 : 1)

// ---------------------------------------------------------------- helpers

/** Radix/Popover 的 disabled 是属性，没有 waitFor(state:'enabled')，只能轮询 */
async function waitEnabled(testid, timeout = 20000) {
  const el = page.getByTestId(testid)
  await el.waitFor({ timeout })
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    if (!(await el.isDisabled())) return true
    await page.waitForTimeout(300)
  }
  return false
}

async function openCombo(testid) {
  await page.getByTestId(testid).click()
  await page.getByPlaceholder(/输入关键字/).waitFor({ timeout: 10000 })
}

async function typeQuery(q) {
  const input = page.getByPlaceholder(/输入关键字/)
  await input.fill('')
  await input.type(q, { delay: 40 })
  await page.waitForTimeout(900)
}

/** 在指定入口里搜关键字并选中 profile_key；返回是否成功 */
async function selectDevice(testid, q, profileKey) {
  await openCombo(testid)
  await typeQuery(q)
  const option = page.getByTestId('device-option').filter({ hasText: profileKey }).first()
  const found = await option.count()
  if (found === 0) {
    const shown = await page.getByTestId('device-option').allInnerTexts().catch(() => [])
    fail(`在 ${testid} 搜"${q}"没找到 ${profileKey}，实际显示：${shown.join(' | ').slice(0, 200)}`)
    await page.keyboard.press('Escape')
    return false
  }
  await option.click()
  await page.waitForTimeout(600)
  log(`在 ${testid} 搜"${q}" → 选中 ${profileKey}`)
  return true
}

async function summary() {
  const el = page.getByTestId('device-summary')
  await el.waitFor({ timeout: 10000 })
  return (await el.innerText()).replace(/\s+/g, ' ').trim()
}

/** 读厂商总数（下拉底部的"共 N 家厂商"） */
async function vendorCount() {
  await page.getByTestId('tab-vendor').click()
  await page.getByTestId('select-vendor').click()
  const n = await page
    .getByText(/共 \d+ 家厂商/)
    .first()
    .innerText()
    .catch(() => '')
  await page.keyboard.press('Escape')
  const m = n.match(/(\d+)/)
  return m ? Number(m[1]) : 0
}

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  return false
}
