/**
 * 3.6 配方：存 → 列表 → 改名 → 套用（复核结果）→ 删除 → 404。
 * 跑法：node e2e/06-recipes.mjs
 *
 * 三件必须验的事：
 * 1. 重名 409 → 覆盖确认对话框 → 带 overwrite=true 重发（id 不变）；
 * 2. apply 的复核结果要在页面上看得见：版本自动升级、失效的可选包（后端**不会**替你删，
 *    只把 missing 交回来，由包卡片标红）、以及"配方不存密码，请重填"；
 * 3. 口令字符串在页面上任何地方都不出现 —— 连"通过 API 存进带密码的配方"这条路，
 *    后端也是先脱敏再入库，前端拿到的 spec 里就是空串。
 * 4. 配方按下载源隔离：「复制到 OpenWrt」在那边新建一条、本页这条不动；
 *    那边已有同名时弹确认，不静默覆盖（两页的坐标与包索引不是同一套，覆盖必须看得见）。
 *
 * 最后一步用路由拦截把后端真实 400（同一份请求体现场抓的）打回去，
 * 验"后端报 thirdparty[0].url → 页面挂到对应那一行"。之所以要注入：前端规则照抄了后端，
 * 正常点不到"前端放行但后端拒绝"的组合；而这条路径恰恰是最需要证明渲染没退化成"未知错误"的。
 */
import { BASE, SRC, focusShot, openPage, report, selectCombo, shot, withSrc } from './helpers.mjs'

const TS = Date.now()
const NAME = `e2e-配方-${TS}`
const RENAMED = `${NAME}-改名`
const DRIFT = `e2e-漂移配方-${TS}`
const PW = { root: 'RootPass-测试-123', pppoe: 'PppPass-测试-789' }
const GONE_PKG = 'no-such-pkg-zz'

/** 允许出现的失败请求：故意的 409 / 404 / 注入用的 400 */
const { browser, page, problems } = await openPage({ expectedFailures: [/api\/recipes/] })
let ok = true

await page.goto(BASE, { waitUntil: 'networkidle' })
await page.getByTestId('recipe-panel').waitFor()
ok &= (await page.getByTestId('recipe-empty').isVisible()) || (await page.getByTestId(/^recipe-item-/).count()) > 0
  ? log('配方区已渲染')
  : fail('配方区没渲染')

const created = []
// 复制到另一页（另一源）产生的那条：不属于本页的列表，最后单独删
const createdOther = []
try {
  // ---------- 1. 存配方（UI 走一遍完整流程） ----------
  await selectCombo(page)
  await addPackage(page, 'curl')

  await page.getByTestId('recipe-name').fill(NAME)
  await page.getByTestId('recipe-note').fill('e2e 自动创建')
  await page.getByTestId('recipe-save').click()
  await expectMsg(/已保存配方/)
  const listIds = await recipeIds()
  ok &= listIds.length > 0 ? log(`保存后列表里能看到（共 ${listIds.length} 条）`) : fail('保存后列表没出现新配方')
  created.push(...listIds)

  // 列表里那行的坐标摘要
  const row = await page.getByTestId('recipe-item-' + created[created.length - 1]).innerText()
  ok &= /25\.12\.2\/ath79\/generic\/8dev_carambola2/.test(row.replace(/\s+/g, ' ')) ? log('列表行显示完整坐标') : fail(`列表行坐标不对：${row.slice(0, 120)}`)

  // ---------- 2. 重名 → 409 → 覆盖确认 ----------
  await page.getByTestId('recipe-save').click()
  await page.getByTestId('recipe-conflict-dialog').waitFor({ timeout: 10000 })
  const dialogText = await page.getByTestId('recipe-conflict-dialog').innerText()
  ok &= /同名配方/.test(dialogText) && dialogText.includes(NAME)
    ? log(`重名弹出覆盖确认：${dialogText.replace(/\s+/g, ' ').slice(0, 60)}…`)
    : fail(`覆盖确认文案不对：${dialogText.slice(0, 120)}`)
  // 先取消，确认没有偷偷写进去
  await page.getByTestId('recipe-cancel-overwrite').click()
  await page.waitForTimeout(400)
  ok &= (await recipeIds()).length === created.length ? log('取消覆盖没有新增/改动配方') : fail('取消覆盖却改动了列表')

  await page.getByTestId('recipe-save').click()
  await page.getByTestId('recipe-confirm-overwrite').click()
  await expectMsg(/已覆盖配方/)
  const afterOverwrite = await recipeIds()
  ok &= afterOverwrite.length === created.length ? log('覆盖后条数不变（id 不变，不是新增一条）') : fail(`覆盖却多出配方：${created.length} → ${afterOverwrite.length}`)

  // ---------- 2b. 复制到另一页（另一源）：两边各自独立 ----------
  // 这条测的是「同名跨源可以并存 + 复制不会把本页的配方改掉」。
  // 不测的后果：如果复制做成"改同一条记录"，两页就会共用一条配方，
  // 在一页改包名会把另一页的配方一起改掉 —— 而两页的包索引根本不是同一套。
  const srcId = created[created.length - 1]
  await page.getByTestId(`recipe-copy-${srcId}`).click()
  await page.getByTestId('recipe-msg').waitFor({ timeout: 15_000 })
  const copyMsg = await page.getByTestId('recipe-msg').innerText()
  ok &= /复制到 OpenWrt 页/.test(copyMsg)
    ? log(`复制成功：${copyMsg.replace(/\s+/g, ' ').slice(0, 80)}`)
    : fail(`复制提示不对：${copyMsg}`)

  const otherIds = await recipeIdsFrom('openwrt')
  createdOther.push(...otherIds)
  ok &= otherIds.length > 0
    ? log(`OpenWrt 页现在能看到 ${otherIds.length} 条配方（是刚复制过去的，不是本页那一条）`)
    : fail('复制后另一页的列表还是空的')

  // 本页那条没被复制动作改掉
  const stillOurs = await page.getByTestId(`recipe-name-${srcId}`).innerText()
  ok &= stillOurs === NAME ? log('本页配方没被复制动作改动') : fail(`本页配方变了：${stillOurs}`)

  // 再复制一次 → 那边同名了，必须弹确认而不是静默覆盖
  await page.getByTestId(`recipe-copy-${srcId}`).click()
  await page.getByTestId('recipe-copy-conflict-dialog').waitFor({ timeout: 15_000 })
  const copyConflict = await page.getByTestId('recipe-copy-conflict-dialog').innerText()
  ok &= copyConflict.includes(NAME) && /已经存在/.test(copyConflict)
    ? log(`再复制撞上那边同名配方，弹确认：${copyConflict.replace(/\s+/g, ' ').slice(0, 70)}…`)
    : fail(`跨源重名确认不对：${copyConflict.slice(0, 140)}`)
  await page.getByTestId('recipe-copy-cancel').click()
  const afterCancel = await recipeIdsFrom('openwrt')
  ok &= afterCancel.length === otherIds.length
    ? log('取消覆盖：那边没有多出一条，也没有被改')
    : fail(`取消后那边列表变了：${otherIds.length} → ${afterCancel.length}`)

  await page.getByTestId('tab-immortalwrt').click()
  await page.getByTestId('recipe-panel').waitFor({ timeout: 10_000 })

  // ---------- 3. 漂移配方：24.10.6（已不在下拉里）+ 一个不存在的包 + 三个口令 ----------
  const driftId = await createRecipe({
    name: DRIFT,
    note: '版本被补丁版顶掉 + 包下架 + 存过密码',
    spec: {
      version: '24.10.6',
      target: 'ath79',
      subtarget: 'generic',
      profile_key: '8dev_carambola2',
      packages: ['curl', GONE_PKG],
      thirdparty: [],
      pppoe: { enabled: true, username: 'user@isp.example', password: PW.pppoe },
      lan_ip: '192.168.100.1',
      hostname: 'drift-router',
      root_password: PW.root,
      ipv6: true,
    },
  })
  created.push(driftId)
  await page.getByTestId('recipe-refresh').click()
  await page.getByTestId(`recipe-item-${driftId}`).waitFor({ timeout: 10000 })

  // 列表行就该说"原来填过口令、配方不存"
  const driftRow = await page.getByTestId(`recipe-item-${driftId}`).innerText()
  ok &= /配方不存密码，套用后需重填/.test(driftRow) ? log('列表行标明"配方不存密码，套用后需重填"') : fail(`列表行缺口令提示：${driftRow.slice(0, 160)}`)
  ok &= noSecrets(driftRow, '列表行')

  // ---------- 4. 套用：版本升级 + 失效包 + 需重填口令，三件事都要看得见 ----------
  await page.getByTestId(`recipe-apply-${driftId}`).click()
  await page.getByTestId('recipe-apply-result').waitFor({ timeout: 30000 })

  const versionChip = await page.getByTestId('selected-version').innerText()
  ok &= versionChip.includes('24.10.7') ? log(`版本自动改用同系列最新：页面当前版本 = ${versionChip}`) : fail(`版本没跟着走：${versionChip}`)

  for (const code of ['version_upgraded', 'packages_missing', 'secrets_not_stored']) {
    const el = page.getByTestId(`recipe-warning-${code}`)
    ok &= (await el.isVisible()) ? log(`复核提示可见 [${code}]：${(await el.innerText()).replace(/\s+/g, ' ').slice(0, 90)}`) : fail(`缺复核提示 ${code}`)
  }

  const missingLine = await page.getByTestId('recipe-missing').innerText()
  ok &= missingLine.includes(GONE_PKG) ? log(`缺失项汇总点到包：${missingLine.replace(/\s+/g, ' ').slice(0, 90)}`) : fail(`缺失汇总没有 ${GONE_PKG}：${missingLine}`)

  // 失效包在包卡片上标红，正常包不标（后端不替你删，页面得让你看得见再决定）
  await page.getByTestId(`pkg-chip-${GONE_PKG}`).waitFor({ timeout: 15000 })
  const goneChip = page.getByTestId(`pkg-chip-${GONE_PKG}`)
  ok &= (await goneChip.getAttribute('data-missing')) === 'true' && (await goneChip.innerText()).includes('官方已无此包')
    ? log('失效包在已选列表里标红"官方已无此包"')
    : fail(`失效包没标红：${await goneChip.innerText()}`)
  const curlChip = page.getByTestId('pkg-chip-curl')
  ok &= (await curlChip.getAttribute('data-missing')) === 'false' ? log('curl 未被误标') : fail('curl 被误标成失效')

  // 截图要趁复核结果还在：最后一步的 404 会把结果块清掉
  await focusShot(page, 'recipe-apply-result', '06-recipes-apply.png')
  await page.getByTestId(`pkg-chip-${GONE_PKG}`).scrollIntoViewIfNeeded()
  await page.waitForTimeout(200)
  await shot(page, '06-recipes-missing-pkg.png', false)

  // 用户手动删掉失效包后，标红随包消失
  await page.getByTestId(`pkg-remove-${GONE_PKG}`).click()
  ok &= (await page.getByTestId(`pkg-chip-${GONE_PKG}`).count()) === 0 ? log('手动移除失效包成功（页面不替用户决定，但一键就能删）') : fail('失效包删不掉')

  ok &= noSecrets(await page.locator('body').innerText(), '套用后整页')

  // ---------- 5. 后端打回 → 错误挂到第三方那一行（注入真实 400 响应体） ----------
  const badUrl = 'ftp://repo.example.com/tool_1.0_mips_24kc.apk'
  // 先拿一次真响应，确保下面注入的不是我编的形状
  const real = await page.request.post(`${BASE}/api/builds`, {
    data: { source: SRC, version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2', thirdparty: [{ name: 'x', url: badUrl }] },
    headers: { 'content-type': 'application/json' },
  })
  const realBody = await real.json()
  ok &= real.status() === 400 && realBody?.error?.detail?.errors?.[0]?.code === 'invalid_url'
    ? log(`现场抓到后端真 400：${JSON.stringify(realBody.error.detail.errors[0]).slice(0, 120)}`)
    : fail(`后端 400 形状不符合预期：HTTP ${real.status()} ${JSON.stringify(realBody).slice(0, 200)}`)

  // 拦的是 POST /recipes（source 在 body 里，URL 上没有查询串，所以 pattern 不带 ?）
  await page.route('**/api/recipes', async (route) => {
    if (route.request().method() !== 'POST') return route.continue()
    await route.fulfill({ status: 400, headers: { 'content-type': 'application/json' }, body: JSON.stringify(realBody) })
  })
  await page.getByTestId('tp-add').click()
  await page.getByTestId('tp-name-0').fill('注入用的包')
  await page.getByTestId('tp-url-0').fill('https://repo.example.com/tool_1.0_mips_24kc.apk') // 前端看是合法的
  await page.getByTestId('recipe-name').fill(`${NAME}-注入`)
  await page.getByTestId('recipe-save').click()

  await expectMsg(/后端拒绝保存/)
  const specErr = await page.getByTestId('recipe-spec-errors').innerText()
  ok &= specErr.includes('thirdparty[0].url') ? log('后端 400 的 field 原样显示在页面上') : fail(`field 没显示：${specErr}`)
  const rowErr = page.getByTestId('tp-error-0')
  await rowErr.waitFor({ timeout: 5000 })
  const rowErrText = await rowErr.innerText()
  ok &= (await rowErr.getAttribute('data-code')) === 'invalid_url' && rowErrText.includes('http')
    ? log(`错误挂到了第三方那一行：${rowErrText.replace(/\s+/g, ' ').slice(0, 90)}`)
    : fail(`没挂到行上：${rowErrText}`)
  await page.unroute('**/api/recipes')

  // ---------- 6. 改名 → 删除 → 拿着旧列表套用（404） ----------
  await page.getByTestId(`recipe-rename-${driftId}`).click()
  await page.getByTestId(`recipe-rename-input-${driftId}`).fill(RENAMED)
  await page.getByTestId(`recipe-rename-save-${driftId}`).click()
  await page.waitForTimeout(800)
  const renamedText = await page.getByTestId(`recipe-name-${driftId}`).innerText()
  ok &= renamedText === RENAMED ? log(`改名成功：${renamedText}`) : fail(`改名后标题还是：${renamedText}`)

  await page.getByTestId(`recipe-delete-${driftId}`).click()
  await page.waitForTimeout(800)
  ok &= (await page.getByTestId(`recipe-item-${driftId}`).count()) === 0 ? log('删除后列表里没有了') : fail('删除后列表还有')

  // 再造一条"列表还停在旧状态"的情况：直接在服务端删，然后点页面上那条
  const staleId = await createRecipe({ name: `${NAME}-stale`, spec: { version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2' } })
  await page.getByTestId('recipe-refresh').click()
  await page.getByTestId(`recipe-item-${staleId}`).waitFor({ timeout: 10000 })
  const del = await page.request.delete(`${BASE}/api/recipes/${staleId}`)
  ok &= del.status() === 200 ? log('服务端已删除（页面还不知道）') : fail(`服务端删除失败 ${del.status()}`)
  await page.getByTestId(`recipe-apply-${staleId}`).click()
  await expectMsg(/已经不存在/)
  ok &= (await page.getByTestId(`recipe-item-${staleId}`).count()) === 0 ? log('404 后自动刷新列表，那条自己消失了') : fail('404 后列表没刷新')

  const file = await shot(page, '06-recipes.png')
  ok &= report('06 配方', problems)
  console.log(`截图：${file}`)
} finally {
  // 收掉本次建的配方，别把 DB 弄脏
  for (const id of (await recipeIds()).filter((x) => x)) {
    const txt = await page.getByTestId(`recipe-item-${id}`).innerText().catch(() => '')
    if (txt.includes('e2e-')) await page.request.delete(`${BASE}/api/recipes/${id}`)
  }
  // 复制到另一页产生的那些：本页看不到，按 id 直接删（配方按源各自独立）
  for (const id of createdOther.filter((x) => x)) {
    await page.request.delete(`${BASE}/api/recipes/${id}`)
  }
  await browser.close()
}

process.exit(ok ? 0 : 1)

// ---------------------------------------------------------------- helpers

async function createRecipe(body) {
  const res = await page.request.post(`${BASE}/api/recipes`, { data: withSrc(body), headers: { 'content-type': 'application/json' } })
  if (res.status() !== 201) throw new Error(`建配方失败 HTTP ${res.status()}: ${await res.text()}`)
  return (await res.json()).id
}

async function recipeIds() {
  const res = await page.request.get(`${BASE}/api/recipes?${new URLSearchParams({ source: SRC })}`)
  const body = await res.json()
  return (body.recipes ?? []).map((r) => r.id)
}

/** 按**指定**源列配方（跨源复制那条断言要用，不能只盯走查默认那个源） */
async function recipeIdsFrom(source) {
  const res = await page.request.get(`${BASE}/api/recipes?${new URLSearchParams({ source })}`)
  if (res.status() !== 200) throw new Error(`列 ${source} 的配方失败 HTTP ${res.status()}`)
  return ((await res.json()).recipes ?? []).map((r) => r.id)
}

async function addPackage(pg, name) {
  await pg.getByTestId('package-combo').click()
  const input = pg.getByPlaceholder(/输入包名关键字/)
  await input.waitFor({ timeout: 10000 })
  await input.fill('')
  await input.type(name, { delay: 25 })
  await pg.waitForTimeout(1200)
  const opt = pg.getByTestId('package-option-' + name)
  await opt.waitFor({ timeout: 20000 })
  await opt.click()
  await pg.keyboard.press('Escape')
  await pg.getByTestId('pkg-chip-' + name).waitFor({ timeout: 10000 })
  log(`加入 ${name}`)
}

async function expectMsg(re) {
  const el = page.getByTestId('recipe-msg')
  await el.waitFor({ timeout: 15000 })
  const text = (await el.innerText()).replace(/\s+/g, ' ')
  ok &= re.test(text) ? log(`反馈：${text}`) : fail(`反馈文案不对：${text}（期望 ${re}）`)
}

function noSecrets(text, where) {
  const leaked = [PW.root, PW.pppoe].filter((s) => text.includes(s))
  ok &= leaked.length === 0 ? log(`${where} 里搜不到任何口令明文`) : fail(`${where} 出现口令明文：${leaked.join(', ')}`)
  // 顺手把"配方不存密码"这条硬约束做实：脱敏后的字段名也不能带着值出现
  const withValue = /"(root_password|key|password)"\s*:\s*"[^"]+"/.test(text)
  ok &= withValue ? fail(`${where} 出现看起来像口令赋值的片段`) : log(`${where} 没有口令赋值形态的内容`)
  return leaked.length === 0
}

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  return false
}
