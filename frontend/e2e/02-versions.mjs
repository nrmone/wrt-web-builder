/**
 * 3.2 版本选择 + 刷新 + fetched_at/stale。
 * 跑法：node e2e/02-versions.mjs
 *
 * 真后端 + 真官方站：刷新按钮真的会打 downloads.immortalwrt.org。
 * "snapshots 过期"这条没法靠真数据稳定复现（取决于上次抓取时间），
 * 所以用路由拦截把 fetched_at 改成 25 小时前，专测前端判定与展示。
 */
import { BASE, openPage, report, shot } from './helpers.mjs'

const { browser, page, problems } = await openPage()
let ok = true

await page.goto(BASE, { waitUntil: 'networkidle' })
await page.getByTestId('version-chip').first().waitFor({ timeout: 15000 })

// ---- 1. 恰好 3 个版本，且不含 rc / SNAPSHOT ----
const chips = page.getByTestId('version-chip')
const count = await chips.count()
ok &= count === 3 ? log(`版本数 = ${count}`) : fail(`版本数应为 3，实际 ${count}`)

const versions = await chips.evaluateAll((els) =>
  els.map((el) => ({ v: el.dataset.version ?? '', text: (el.textContent ?? '').replace(/\s+/g, ' ').trim() })),
)
console.log('   版本清单：', versions.map((x) => x.v).join(' | '))

const hasSnapshots = versions.some((x) => x.v === 'snapshots')
const releases = versions.filter((x) => /^\d+\.\d+\.\d+$/.test(x.v))
ok &= hasSnapshots ? log('含 snapshots') : fail('缺 snapshots')
ok &= releases.length === 2 ? log(`两个正式版最新补丁：${releases.map((x) => x.v).join(' / ')}`) : fail(`正式版应有 2 条且形如 x.y.z：${JSON.stringify(versions)}`)
// 逐个版本必须是 snapshots 或 x.y.z；-rc1 / 25.12-SNAPSHOT / faillogs-24.10 这类目录名一律不许出现
const bogus = versions.filter((x) => x.v !== 'snapshots' && !/^\d+\.\d+\.\d+$/.test(x.v))
ok &= bogus.length === 0 ? log('无 -rc / -SNAPSHOT / 目录名混入') : fail(`异常版本号：${JSON.stringify(bogus)}`)

// ---- 2. fetched_at 提示 ----
const fetched = await page.getByTestId('meta-fetched-at').innerText()
ok &= /抓于\s.+前/.test(fetched) ? log(`fetched_at 提示：${fetched}`) : fail(`fetched_at 提示异常：${fetched}`)

// ---- 3. 选中态 ----
const target = releases[0]?.v ?? 'snapshots'
const clickedChip = page.getByTestId('version-chip').filter({ hasText: target }).first()
await clickedChip.click()
await page.waitForTimeout(200)
const selectedText = await page.getByTestId('selected-version').innerText()
ok &= selectedText === target ? log(`点击选中：${selectedText}`) : fail(`选中值不对：${selectedText} ≠ ${target}`)
const pressed = await clickedChip.getAttribute('aria-pressed')
ok &= pressed === 'true' ? log('aria-pressed=true（可访问性状态跟上了）') : fail(`aria-pressed=${pressed}`)

// ---- 4. 刷新：进行中 + 完成 ----
const respPromise = page.waitForResponse(
  (r) => r.url().includes('/api/refresh') && r.request().method() === 'POST',
  { timeout: 60000 },
)
await page.getByTestId('refresh-versions').click()
const inFlightLabel = await page.getByTestId('refresh-versions').innerText()
const inFlightDisabled = await page.getByTestId('refresh-versions').isDisabled()
ok &= /刷新中/.test(inFlightLabel) && inFlightDisabled ? log(`进行中状态：按钮文案"${inFlightLabel}"、已禁用`) : fail(`进行中状态没显示：${inFlightLabel} disabled=${inFlightDisabled}`)

const resp = await respPromise
const body = await resp.json().catch(() => null)
ok &= resp.status() === 200 && body?.count === 3 ? log(`POST /api/refresh → ${resp.status()}，count=${body?.count}`) : fail(`刷新响应异常：${resp.status()} ${JSON.stringify(body)?.slice(0, 120)}`)

await page.getByTestId('refresh-notice').waitFor({ timeout: 15000 })
const notice = await page.getByTestId('refresh-notice').innerText()
ok &= notice.includes('已刷新') ? log(`完成提示：${notice}`) : fail(`完成提示异常：${notice}`)

// ---- 5. snapshots 过期提示（拦截响应造数据） ----
await page.route('**/api/versions*', async (route) => {
  const res = await route.fetch()
  const json = await res.json()
  const snap = json.versions.find((v) => v.channel === 'snapshots')
  if (snap) snap.fetched_at = Math.floor(Date.now() / 1000) - 25 * 3600
  await route.fulfill({ response: res, json })
})
await page.reload({ waitUntil: 'networkidle' })
await page.getByTestId('version-chip').first().waitFor()
const snapChip = page.getByTestId('version-chip').filter({ hasText: 'snapshots' })
const chipText = await snapChip.innerText()
ok &= chipText.includes('数据可能过期') ? log(`过期标记出现：${chipText.replace(/\s+/g, ' ')}`) : fail(`snapshots 过期标记缺失：${chipText}`)
const releaseChip = page.getByTestId('version-chip').filter({ hasText: /系列最新/ }).first()
const releaseText = await releaseChip.innerText()
ok &= !releaseText.includes('数据可能过期') ? log('正式版不判过期（后端视为不变）') : fail(`正式版被误判过期：${releaseText}`)

await page.unroute('**/api/versions*')
const file = await shot(page, '02-versions.png')
ok &= report('02 版本选择', problems)

console.log(`截图：${file}`)
await browser.close()
process.exit(ok ? 0 : 1)

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  return false
}
