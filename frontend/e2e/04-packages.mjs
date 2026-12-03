/**
 * 3.4 出厂包灰显 + 可选包 Combobox。
 * 跑法：node e2e/04-packages.mjs   （需要后端在 8080、vite 在 5173）
 *
 * 必须验的四件事：
 * 1) 出厂包的数量与分组和 `GET /api/device` 一字不差（灰显是"不能取消"的东西，数字错了整页都不能信）；
 * 2) 加包后出现在已选列表，并带版本串；
 * 3) 候选严格绑 (version, arch)，且后端剔掉的出厂包要说清楚为什么"命中了却没得选"；
 * 4) kmod 类包有警告；"首次建索引"这条路径的提示会出现也会撤走。
 *
 * 另外锁住拆卡这件事本身：**3. 出厂软件包**（`factory-package-card`）与 **4. 定制软件包**
 * （`custom-package-card`）是两张独立卡片 —— 出厂卡里没有搜索框、索引预热提示只挂在定制卡上。
 * 为什么要机器守住：两张卡共用一份"可选包"心智，一旦哪天又把它们塞回一张卡，
 * 半栏里那点滚动高度会让上百个出厂 chip 和带版本的已选 chips 全都读不清，而页面不会报错。
 *
 * 关于 4）的取舍：真·首次建索引要下该 arch 全部 feed（实测 25.12.2/mips_24kc：5 个 feed、
 * 10045 个包、约 40 s），而两个版本的 mips_24kc 都已建过，每次回归都下一遍不现实。
 * 所以这里用路由拦截造出"meta-status 说没建过 + 预热请求还在飞"的状态，验 UI 状态机
 * （提示出现 → 预热回来 → 提示撤走）。真跑的证据：
 *   POST /api/packages/index?version=25.12.2&arch=mips_24kc → 201 {"cached":false,"count":10045}
 */
import { BASE, SRC, focusShot, openPage, report, shot } from './helpers.mjs'

const V_A = '25.12.2'
const V_B = '24.10.7'
const DEVICE = '8dev_carambola2'

/** 当前选中的版本；用来保证"接口核对"和 UI 用的是同一个条件 */
let version = V_A

const { browser, page, problems } = await openPage()
let ok = true

await page.goto(BASE, { waitUntil: 'networkidle' })
await page.getByTestId('version-chip').first().waitFor()

// ---------- 0. 没选机型时，包卡片不给操作 ----------
ok &= (await page.getByTestId('package-combo').isDisabled().catch(() => true))
  ? log('未选机型时可选包下拉不可用')
  : fail('未选机型时可选包下拉竟然可用')

// ---------- 0b. 拆卡：两张独立卡片，职责不串 ----------
{
  const factoryCards = await page.getByTestId('factory-package-card').count()
  const customCards = await page.getByTestId('custom-package-card').count()
  ok &= factoryCards === 1 && customCards === 1
    ? log('选包区是两张独立卡片：factory-package-card + custom-package-card')
    : fail(`两张卡片没到位（出厂 ${factoryCards} / 定制 ${customCards}）`)
  ok &= (await page.getByTestId('package-card').count()) === 0
    ? log('旧的合并卡片 package-card 已不存在')
    : fail('页面上还有旧的 package-card')
  // CardTitle 是 <div data-slot="card-title">，不是 heading —— 按 slot 取标题
  const factoryTitle = await page.getByTestId('factory-package-card').locator('[data-slot="card-title"]').innerText()
  const customTitle = await page.getByTestId('custom-package-card').locator('[data-slot="card-title"]').innerText()
  ok &= factoryTitle.includes('3. 出厂软件包') && customTitle.includes('4. 定制软件包')
    ? log(`标题与步骤号对得上：「${factoryTitle}」/「${customTitle}」`)
    : fail(`标题不对：${factoryTitle} / ${customTitle}`)
}

// ---------- 1. 出厂包：数量与分组必须和 /api/device 对上 ----------
// 预热的响应比 pickDevice 的等待条件还快，监听器得先挂上，不然只能等到下一次换版本才响
const indexWait = page.waitForResponse((r) => r.url().includes('/api/packages/index'), { timeout: 120_000 })
await pickDevice(V_A)

{
  const resp = await indexWait
  const body = await resp.json().catch(() => ({}))
  await page.waitForTimeout(500)
  const notes = await page.getByTestId('package-index-note').allInnerTexts()
  const bad = notes.filter((t) => /预热失败|Cannot read|undefined|is not a/.test(t))
  ok &= resp.status() < 400 && bad.length === 0
    ? log(`包索引预热正常收场（HTTP ${resp.status()}, cached=${body.cached}, count=${body.count}），页面上没有“预热失败”这类提示`)
    : fail(`包索引预热异常：HTTP ${resp.status()} body=${JSON.stringify(body).slice(0, 140)} 提示=${bad.join(' | ')}`)
  // 后端 cached 命中只回 {count, cached}，这里顺手把“字段不是都有”记在测试里
  ok &= body.cached === true && body.feeds === undefined
    ? log('确认 cached 命中的响应确实不带 feeds（前端不能当必有字段读）')
    : log(`cached 响应字段：${Object.keys(body).join(', ')}`)
}

const apiDevice = await (
  await page.request.get(`${BASE}/api/device?source=${SRC}&version=${V_A}&target=ath79&subtarget=generic&profile=${DEVICE}`)
).json()

{
  // 出厂卡是只读清单：搜索框、索引提示、已选区都属于定制卡，出厂卡里一个都不该有
  const factoryCard = page.getByTestId('factory-package-card')
  const customCard = page.getByTestId('custom-package-card')
  ok &= (await factoryCard.getByTestId('package-combo').count()) === 0
    ? log('出厂卡里没有搜索框（搜索只属于定制卡）')
    : fail('出厂卡里出现了搜索框')
  ok &= (await factoryCard.getByTestId('package-index-note').count()) === 0
    ? log('索引预热提示不挂在出厂卡上')
    : fail('出厂卡上出现了索引预热提示')
  ok &= (await customCard.getByTestId('package-index-note').count()) <= 1
    ? log('索引预热提示最多一处，且在定制卡上')
    : fail('索引预热提示出现在多处')
  // 留一张出厂卡的图：拆卡后"整幅宽度列上百个 chip"是这次改动的目的，光有断言没法用眼睛确认
  await focusShot(page, 'factory-package-card', '04-factory-card.png')
}

const shownTotal = Number(await page.getByTestId('factory-count').innerText())
ok &= shownTotal === apiDevice.factory_package_count
  ? log(`出厂包总数一致：页面 ${shownTotal} = 接口 ${apiDevice.factory_package_count}`)
  : fail(`出厂包总数不一致：页面 ${shownTotal} vs 接口 ${apiDevice.factory_package_count}`)

const groups = await groupCounts()
const apiImageDefault = apiDevice.factory_packages.filter((p) => p.source === 'image_default').length
const apiDeviceOwn = apiDevice.factory_packages.filter((p) => p.source !== 'image_default').length
ok &= groups.image === apiImageDefault && groups.device === apiDeviceOwn
  ? log(`分组一致：镜像默认 ${groups.image}、机型专属 ${groups.device}（接口 ${apiImageDefault}/${apiDeviceOwn}）`)
  : fail(`分组不一致：页面 ${JSON.stringify(groups)} vs 接口 ${apiImageDefault}/${apiDeviceOwn}`)
ok &= groups.image + groups.device === shownTotal
  ? log('两个分组之和 == 总数（没有第三种来源被吞掉）')
  : fail(`分组之和 ${groups.image + groups.device} != 总数 ${shownTotal}`)

for (const name of apiDevice.factory_packages.filter((p) => p.source !== 'image_default').map((p) => p.name)) {
  const el = page.getByTestId('factory-pkg-' + name)
  const title = await el.getAttribute('title')
  // 只有几个包，收起状态也必须看得见，否则用户不知道自己机型多带了什么
  ok &= title === '机型专属包' && (await el.isVisible())
    ? log(`机型专属包 ${name} 单独成组、收起时也可见`)
    : fail(`机型专属包 ${name} 显示异常：title="${title}" 可见=${await el.isVisible()}`)
}

// 灰显 + 不可取消：没有移除按钮，也不该出现在已选区
const sample = 'base-files'
ok &= (await page.getByTestId('pkg-remove-' + sample).count()) === 0
  ? log(`出厂包 ${sample} 没有移除按钮`)
  : fail(`出厂包 ${sample} 竟然可以被移除`)
const chipBg = await page.getByTestId('factory-pkg-' + sample).evaluate((el) => getComputedStyle(el).backgroundColor)
const bodyBg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor)
ok &= chipBg !== bodyBg ? log(`出厂包灰显（${chipBg} 区别于页面底色 ${bodyBg}）`) : fail(`出厂包没有灰显底色（${chipBg}）`)

const toggle = page.getByTestId('factory-toggle')
if (await toggle.count()) await toggle.click()
const expandedCount = await page.getByTestId(/^factory-pkg-/).count()
ok &= expandedCount === apiDevice.factory_packages.length
  ? log(`展开全部后条数 = ${expandedCount}`)
  : fail(`展开全部后条数 ${expandedCount} != ${apiDevice.factory_packages.length}`)

// ---------- 2. 加 curl：出现在已选列表并带版本 ----------
await addPackage('curl')
const chipText = (await page.getByTestId('pkg-chip-curl').innerText()).replace(/\s+/g, ' ')
ok &= (await page.getByTestId('custom-package-card').getByTestId('selected-packages').count()) === 1
  ? log('已选包区（selected-packages）在定制卡里')
  : fail('已选包区不在定制卡里（或不在卡片上）')
const apiCurlVersion = (await apiSearch('curl')).packages.find((p) => p.name === 'curl')?.version ?? ''
ok &= apiCurlVersion && chipText.includes(apiCurlVersion)
  ? log(`已选区 curl 带版本：${chipText}（与 /api/packages/search 一致）`)
  : fail(`curl 的版本没显示或不对：chip="${chipText}" 接口=${apiCurlVersion}`)

// ---------- 3. 候选绑 arch、剔出厂包；空态要说清原因 ----------
const wpad = await apiSearch('wpad')
ok &= wpad.packages.length > 0 && wpad.packages.every((p) => p.version)
  ? log(`wpad 候选 ${wpad.packages.length} 个都带版本串（例：${wpad.packages[0].name}@${wpad.packages[0].version}）`)
  : fail(`wpad 候选异常：${JSON.stringify(wpad.packages.slice(0, 3))}`)
ok &= !wpad.packages.some((p) => p.name === 'wpad-openssl') && apiDevice.factory_packages.some((p) => p.name === 'wpad-openssl')
  ? log('wpad-openssl 属出厂包 → 已从候选剔除（docs/api.md §5），页面改用"已在出厂固件里"解释')
  : fail('wpad-openssl 的剔除逻辑与接口不一致')

await openCombo()
await typeQuery('wpad-openssl')
const empty = await page.getByTestId('package-empty-hint').innerText()
ok &= /都已在出厂固件里/.test(empty) ? log(`命中全被剔除时的空态：${empty}`) : fail(`wpad-openssl 空态文案不对：${empty}`)
await page.keyboard.press('Escape')

// ---------- 4. kmod 警告 ----------
await openCombo()
await typeQuery('kmod')
const names = await optionNames()
const kmodName = names.find((n) => n === 'kmod' || n.startsWith('kmod-'))
ok &= kmodName ? log(`候选里的内核模块包：${kmodName}（候选：${names.slice(0, 6).join(', ')}）`) : fail(`搜 kmod 没出现内核模块包：${names.slice(0, 8).join(', ')}`)
ok &= kmodName && (await page.getByTestId(`package-option-${kmodName}`).getByTestId('package-kmod-badge').count()) > 0
  ? log('该候选带"内核模块"标记')
  : fail('内核模块候选没有标记')
await page.getByTestId('package-option-' + kmodName).click()
await page.keyboard.press('Escape')
const warn = await page.getByTestId('package-kmod-warn').innerText()
ok &= warn.includes(kmodName) && /内核模块/.test(warn)
  ? log(`已选后警告：${warn.replace(/\s+/g, ' ').slice(0, 90)}…`)
  : fail(`kmod 警告不对：${warn}`)

// 演示完就撤掉，别把没用的内核模块带进后面那次真机构建
await page.getByTestId('pkg-remove-' + kmodName).click()
ok &= (await page.getByTestId('pkg-chip-' + kmodName).count()) === 0 && (await page.getByTestId('package-kmod-warn').count()) === 0
  ? log(`移除 ${kmodName} 后警告一起消失`)
  : fail(`${kmodName} 移除不干净`)
await page.getByTestId('pkg-remove-curl').click()
ok &= (await page.getByTestId('pkg-chip-curl').count()) === 0 ? log('移除 curl 成功') : fail('curl 移除不掉')
await addPackage('curl')

await shot(page, '04-packages.png')

// ---------- 5. 切版本清空已选包 ----------
await page.getByTestId('version-chip').filter({ hasText: V_B }).first().click()
await page.waitForTimeout(500)
ok &= (await page.getByTestId('pkg-chip-curl').count()) === 0
  ? log('切版本后已选包清空（包名绑定 arch，跨版本没有意义）')
  : fail('切版本后已选包还在')
ok &= (await page.getByTestId('factory-count').innerText().catch(() => '')) !== String(shownTotal)
  ? log('切版本后上个机型的出厂包清单也被清掉（不会残留）')
  : fail('切版本后还留着上个机型的出厂包')

// ---------- 6. 首次建索引提示：造状态验 UI 状态机（见文件头说明） ----------
await page.route('**/api/meta-status*', async (route) => {
  const res = await route.fetch()
  const body = await res.json()
  body.entries = (body.entries ?? []).filter((e) => !String(e.kind).startsWith('pkgindex:'))
  await route.fulfill({ status: res.status(), headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) })
})
await page.route('**/api/packages/index*', async (route) => {
  await new Promise((r) => setTimeout(r, 6000)) // 拖住，留出观察"进行中"的窗口
  await route.continue()
})

await pickDevice(V_B, false)

await page.getByTestId('package-index-note').waitFor({ timeout: 15000 })
const noteText = await page.getByTestId('package-index-note').innerText()
ok &= /首次建立/.test(noteText) ? log(`卡片上显示首次建索引：${noteText}`) : fail(`首次建索引时卡片没有对应提示：${noteText}`)

await openCombo()
await typeQuery('curl')
const hint = page.getByTestId('package-index-hint')
await hint.waitFor({ timeout: 10000 })
const hintText = (await hint.innerText()).replace(/\s+/g, ' ')
ok &= /首次建立.*可能不全/.test(hintText) ? log(`弹层常驻提示：${hintText}`) : fail(`弹层提示不对：${hintText}`)

let cleared = false
const deadline = Date.now() + 30000
while (Date.now() < deadline && !cleared) {
  await page.waitForTimeout(1000)
  cleared = (await page.getByTestId('package-index-hint').count()) === 0
}
ok &= cleared ? log('预热回来后"首次建索引"提示自动撤走') : fail('预热完了提示还挂在页面上')

const curlB = page.getByTestId('package-option-curl')
await curlB.waitFor({ timeout: 30000 })
const vB = (await curlB.innerText()).replace(/\s+/g, ' ')
ok &= /\d/.test(vB) ? log(`${V_B} 的候选也带版本串：${vB}`) : fail(`${V_B} 的 curl 候选异常：${vB}`)
await curlB.click()
await page.keyboard.press('Escape')
ok &= (await page.getByTestId('pkg-chip-curl').count()) === 1 ? log(`${V_B} 下也能加包`) : fail(`${V_B} 下加包失败`)
await page.unroute('**/api/meta-status*')
await page.unroute('**/api/packages/index*')

const file = await shot(page, '04-packages-index.png')
ok &= report('04 软件包', problems)

console.log(`截图：${file}`)
await browser.close()
process.exit(ok ? 0 : 1)

// ---------------------------------------------------------------- helpers

async function pickDevice(ver, switchVersion = true) {
  if (switchVersion) await page.getByTestId('version-chip').filter({ hasText: ver }).first().click()
  version = ver

  await waitEnabled('select-target')
  await page.getByTestId('select-target').click()
  await page.getByRole('option', { name: /ath79/ }).first().click()

  await waitEnabled('select-subtarget')
  await page.getByTestId('select-subtarget').click()
  await page.getByRole('option', { name: /generic/ }).first().click()

  await waitEnabled('device-combo-target')
  await page.getByTestId('device-combo-target').click()
  const input = page.getByPlaceholder(/输入关键字/)
  await input.waitFor({ timeout: 10000 })
  await input.type('carambola', { delay: 30 })
  const opt = page.getByTestId('device-option').filter({ hasText: DEVICE }).first()
  await opt.waitFor({ timeout: 30000 })
  await opt.click()
  await page.getByTestId('factory-count').waitFor({ timeout: 20000 })
  log(`选中 ${ver}/ath79/generic/${DEVICE}`)
}

/**
 * 等控件从 disabled 变可用。
 * 教训：这里原先写的是无上限 `while (await isDisabled())`，后端一慢或坐标没选上就整脚本僵死，
 * 15 分钟不返回也看不出卡在哪。轮询必须有截止，到点就报错。
 */
async function waitEnabled(testid, timeout = 30000) {
  const el = page.getByTestId(testid)
  await el.waitFor({ timeout })
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    if (!(await el.isDisabled())) return
    await page.waitForTimeout(300)
  }
  throw new Error(`${testid} 在 ${timeout}ms 内一直是 disabled`)
}

async function groupCounts() {
  const img = await page.getByTestId('factory-group-image').innerText()
  const dev = await page.getByTestId('factory-group-device').innerText()
  return { image: Number(img.match(/(\d+)/)[1]), device: Number(dev.match(/(\d+)/)[1]) }
}

async function openCombo() {
  await page.getByTestId('package-combo').click()
  await page.getByPlaceholder(/输入包名关键字/).waitFor({ timeout: 10000 })
}

async function typeQuery(q) {
  const input = page.getByPlaceholder(/输入包名关键字/)
  await input.fill('')
  await input.type(q, { delay: 30 })
  await page.waitForTimeout(1200)
}

/** 候选包名从 data-testid 反解；hasText 比的是 textContent，"curl8.23.0-r1packages" 中间没分隔符，别用正则猜 */
async function optionNames() {
  return page
    .locator('[data-testid^="package-option-"]')
    .evaluateAll((els) => els.map((e) => e.getAttribute('data-testid').replace(/^package-option-/, '')))
}

async function addPackage(name) {
  await openCombo()
  await typeQuery(name)
  const opt = page.getByTestId('package-option-' + name)
  try {
    await opt.waitFor({ timeout: 20000 })
  } catch (err) {
    const inline = await page.getByTestId('package-search-error').innerText().catch(() => '')
    console.log(`  现场：候选=${(await optionNames()).slice(0, 6).join(', ')} 错误块="${inline}"`)
    throw err
  }
  await opt.click()
  await page.keyboard.press('Escape')
  await page.getByTestId('pkg-chip-' + name).waitFor({ timeout: 10000 })
  log(`加入 ${name}`)
}

/** 直接调接口，用来核对 UI 显示对不对（不是抄答案） */
async function apiSearch(q) {
  const url = `${BASE}/api/packages/search?source=${SRC}&version=${version}&target=ath79&subtarget=generic&q=${q}&limit=30`
  const res = await page.request.get(url)
  if (!res.ok()) throw new Error(`${url} → HTTP ${res.status()}: ${await res.text()}`)
  return res.json()
}

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  return false
}
