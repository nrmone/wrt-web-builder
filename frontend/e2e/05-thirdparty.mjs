/**
 * 3.5 第三方包编辑器：前端校验 + 与后端 check() 的命名对齐。
 * 跑法：node e2e/05-thirdparty.mjs
 *
 * 为什么前端要"照抄"后端的 field/code：后端 POST /api/builds 的 400 里
 * detail.errors[] 用的就是 `thirdparty[0].url` + `invalid_url`（本脚本第 6 步现场抓来对一遍）。
 * 前端只要自创一套 key，"前端错误"和"后端打回"就得写两套挂错误的代码，最后必然退化成"未知错误"。
 *
 * 注意分工：前端只拦"没必要发请求"的错（填了名没填地址、地址不是 http(s)）。
 * "包文件本身不能用"（404 / 解不开 / 不是合法 ipk·apk）前端无从知道，
 * 那是构建期以 repo_* 事件行回来，页面回显在 e2e/08-build.mjs 里验。
 */
import { BASE, openPage, report, shot } from './helpers.mjs'

// 第 6 步故意打一次 400，这条要让 helpers 放行
const { browser, page, problems } = await openPage({ expectedFailures: [/api\/builds/ ] })
let ok = true

await page.goto(BASE, { waitUntil: 'networkidle' })
await page.getByTestId('thirdparty-card').waitFor()
// 先选版本：包格式警告（ipk/apk）是跟版本走的，不选版本就没法判
await page.getByTestId('version-chip').filter({ hasText: '25.12.2' }).first().click()

// ---------- 1. 初始态：没有第三方包 ----------
ok &= (await page.getByTestId(/^thirdparty-row-/).count()) === 0 ? log('初始没有第三方包') : fail('初始就有行')
ok &= (await page.getByTestId('thirdparty-gate').getAttribute('data-blocked')) === 'false' ? log('空列表不构成阻塞') : fail('空列表被当成阻塞')

// ---------- 2. 填了名字没填地址 → 前端拦住（对应后端 url_required） ----------
await page.getByTestId('tp-add').click()
await page.getByTestId('tp-name-0').fill('我的采集工具')
let err = await firstError(0)
ok &= err.code === 'url_required' ? log(`只有名字时报 [${err.code}]：${err.message}`) : fail(`应报 url_required，实际 ${JSON.stringify(err)}`)
ok &= (await page.getByTestId('thirdparty-gate').getAttribute('data-blocked')) === 'true' ? log('gate 标记为阻塞（提交按钮据此禁用）') : fail('gate 没标记阻塞')
ok &= (await page.getByTestId('tp-url-0').getAttribute('aria-invalid')) === 'true' ? log('地址输入框标红（aria-invalid）') : fail('地址框没有 aria-invalid')

// 清空名字 → 名和地址都空，只是警告，不该拦提交
await page.getByTestId('tp-name-0').fill('')
err = await firstWarn(0)
ok &= err.code === 'empty_entry' ? log(`名和地址都空时报 [${err.code}]（不拦提交）：${err.message}`) : fail(`应报 empty_entry 警告，实际 ${JSON.stringify(err)}`)
ok &= (await page.getByTestId('thirdparty-gate').getAttribute('data-blocked')) === 'false' ? log('空条目只警告，不阻塞') : fail('空条目把提交阻塞了')

// ---------- 3. 非 http(s) 地址 → invalid_url ----------
await page.getByTestId('tp-url-0').fill('ftp://repo.example.com/tool_1.0_mips_24kc.ipk')
err = await firstError(0)
ok &= err.code === 'invalid_url' ? log(`非 http(s) 报 [${err.code}]：${err.message}`) : fail(`应报 invalid_url，实际 ${JSON.stringify(err)}`)
ok &= (await page.getByTestId('thirdparty-gate').getAttribute('data-blocked')) === 'true' ? log('非 http(s) 阻塞提交') : fail('非 http(s) 没阻塞')

// ---------- 4. 后缀不支持 → 只警告（后端 check() 也不拦，构建期才 repo_bad_url） ----------
await page.getByTestId('tp-url-0').fill('https://repo.example.com/tool_1.0.deb')
err = await firstWarn(0)
ok &= err.code === 'unsupported_suffix' ? log(`.deb 报 [${err.code}]：${err.message}`) : fail(`应报 unsupported_suffix，实际 ${JSON.stringify(err)}`)
ok &= (await page.getByTestId('thirdparty-gate').getAttribute('data-blocked')) === 'false' ? log('后缀不支持不阻塞（和后端 check() 一致）') : fail('后缀不支持被当成阻塞')

// ---------- 5. 合法 apk → 干净；换成 ipk → 25.x 用 apk，提示格式不符 ----------
await page.getByTestId('tp-url-0').fill('https://repo.example.com/tool_1.0_mips_24kc.apk')
ok &= (await page.getByTestId(`tp-error-0`).count()) === 0 && (await page.getByTestId('tp-warn-0').count()) === 0
  ? log('25.12.2 + https + .apk：无错误无警告')
  : fail(`合法地址却有提示：${JSON.stringify(await firstWarn(0))} ${JSON.stringify(await firstError(0))}`)

await page.getByTestId('tp-url-0').fill('https://repo.example.com/tool_1.0_mips_24kc.ipk')
err = await firstWarn(0)
ok &= err.code === 'package_format_mismatch' ? log(`25.12.2 填 .ipk 提示格式不符：${err.message}`) : fail(`应提示格式不符，实际 ${JSON.stringify(err)}`)

// 反向：24.10.x 用 opkg(.ipk)，同一个 .apk 就该反过来提示
await page.getByTestId('tp-url-0').fill('https://repo.example.com/tool_1.0_mips_24kc.apk')
await page.getByTestId('version-chip').filter({ hasText: /24\.10\./ }).first().click()
await page.waitForTimeout(400)
err = await firstWarn(0)
ok &= err.code === 'package_format_mismatch' && /opkg/.test(err.message)
  ? log(`切到 24.10 后同一个 .apk 反过来提示：${err.message}`)
  : fail(`24.10 + .apk 应有格式警告，实际 ${JSON.stringify(err)}`)
await page.getByTestId('version-chip').filter({ hasText: '25.12.2' }).first().click()
await page.waitForTimeout(400)

// ---------- 6. 和真后端的 field/code 对齐（现场打一次，不抄文档） ----------
const badUrl = 'ftp://repo.example.com/tool_1.0_mips_24kc.apk'
await page.getByTestId('tp-url-0').fill(badUrl) // 让页面上正好是同一份输入
const resp = await page.request.post(`${BASE}/api/builds`, {
  data: {
    version: '25.12.2',
    target: 'ath79',
    subtarget: 'generic',
    profile_key: '8dev_carambola2',
    packages: [],
    thirdparty: [{ name: '我的采集工具', url: badUrl }],
  },
  headers: { 'content-type': 'application/json' },
})
ok &= resp.status() === 400 ? log(`后端确实以 400 打回（HTTP ${resp.status()}）`) : fail(`期望 400，实际 ${resp.status()}`)
const body = await resp.json()
const be = body?.error?.detail?.errors?.[0]
ok &= be?.code === 'invalid_url' && be?.field === 'thirdparty[0].url'
  ? log(`后端 field/code = ${be.field} / ${be.code}，与前端用的同一套 key`)
  : fail(`后端 key 和前端不一致：${JSON.stringify(be)}`)
const fe = await firstError(0)
ok &= fe.code === be?.code ? log('同一条数据，前后端给出同一个 code → 后端错误可以直接挂到同一行') : fail(`code 不一致：前端 ${fe.code} vs 后端 ${be?.code}`)

// ---------- 7. 重复地址警告 ----------
await page.getByTestId('tp-url-0').fill('https://repo.example.com/dup.apk')
await page.getByTestId('tp-add').click()
await page.getByTestId('tp-url-1').fill('https://repo.example.com/dup.apk')
const w1 = await firstWarn(1)
ok &= w1.code === 'duplicate_url' ? log(`重复地址报 [${w1.code}]：${w1.message}`) : fail(`应报 duplicate_url，实际 ${JSON.stringify(w1)}`)

// ---------- 8. 删除 ----------
await page.getByTestId('tp-remove-1').click()
ok &= (await page.getByTestId(/^thirdparty-row-/).count()) === 1 ? log('删除后只剩 1 行') : fail('删除没生效')
await page.getByTestId('tp-remove-0').click()
ok &= (await page.getByTestId(/^thirdparty-row-/).count()) === 0 ? log('删空后回到"没有第三方包"') : fail('删空失败')
ok &= (await page.getByTestId('thirdparty-gate').innerText()).includes('未添加') ? log('gate 回到"未添加"') : fail('gate 文案不对')

// ---------- 9. 第三方包不随切版本清空（地址与机型无关，清空会把用户白填的东西弄没） ----------
await page.getByTestId('tp-add').click()
await page.getByTestId('tp-name-0').fill('要留存的包')
await page.getByTestId('tp-url-0').fill('https://repo.example.com/keep.apk')
const before = await page.locator('main').innerText()
await page.getByTestId('version-chip').filter({ hasText: /24\.10\./ }).first().click()
await page.waitForTimeout(600)
const stillThere = (await page.getByTestId('tp-url-0').inputValue()) === 'https://repo.example.com/keep.apk'
ok &= stillThere ? log('切版本保留第三方包（地址不绑机型 arch）') : fail('切版本把第三方包地址清掉了')
ok &= before.length > 0 ? log('（对照：切版本前页面非空）') : fail('页面为空')

const file = await shot(page, '05-thirdparty.png')
ok &= report('05 第三方包', problems)

console.log(`截图：${file}`)
await browser.close()
process.exit(ok ? 0 : 1)

// ---------------------------------------------------------------- helpers

/** 第 i 行显示出来的错误（code + message），没有就返回 {} */
async function firstError(i) {
  const el = page.getByTestId(`tp-error-${i}`).first()
  if ((await el.count()) === 0) return {}
  return parse(el)
}

async function firstWarn(i) {
  const el = page.getByTestId(`tp-warn-${i}`).first()
  if ((await el.count()) === 0) return {}
  return parse(el)
}

async function parse(el) {
  return { code: await el.getAttribute('data-code'), message: (await el.innerText()).replace(/\s+/g, ' ').trim() }
}

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  return false
}
