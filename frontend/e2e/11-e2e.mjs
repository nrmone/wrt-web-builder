/**
 * 3.11 端到端走查：真后端 + 真构建机，浏览器里从头到尾一遍。
 *
 * 跑法（本机模式默认不用任何凭据）：
 *   node frontend/e2e/11-e2e.mjs
 *
 * 为什么这条要冷跑（脚本在起后端前删掉 <数据目录>/ib_cache）：
 * "工具链下载百分比"只有在真的下载时才有。缓存热着时这一屏是"复用缓存"，
 * 而契约要的是百分比进度条 —— 所以开局清一次缓存。
 * （0.2.0 起可调项在 app.db 的设置页里，不再从 env 读：脚本起服务后先 PUT /api/settings
 *   把 auto_refresh 关掉再走查，免得刷新循环和走查抢官方站。）
 *
 * 第三方包这条用的是 25.12 的 apk 而不是 ipk：24.10 的 ipk 喂给 25.12 的 apk 会 rc=99
 * `v2 package format error`（内部设计记录 04 §4.3 ⑤ 实测），构建直接失败。ipk 那条路 P2 在 24.10 上实测过。
 * 这一条能证明的是"第三方通道整条走通"（下载 → 放进 IB packages/ → 包名进 PACKAGES → manifest 里有它），
 * 不能证明"这个包只可能来自第三方源"（iperf3 同时也在官方 feed 里）—— 后者由 P2 真机实测覆盖。
 */
import { execSync, spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdirSync, openSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as sleep } from 'node:timers/promises'

import { BASE, focusShot, openPage, report, shot } from './helpers.mjs'

// 仓库根从脚本自身位置往上推（同 13-settings.mjs），不写死绝对路径。
// 注意：这条走查按设计要**冷缓存**（restartServerCold 会 rm -rf <REPO>/data/ib_cache），
// 默认值跟上改名之后，不带 IWRT_REPO 直接跑就是清本仓的工具链缓存 —— 这是它本来的意图。
const here = dirname(fileURLToPath(import.meta.url))
const REPO = process.env.IWRT_REPO ?? resolve(here, '../..')
const SERVER_CMD = process.env.IWRT_SERVER_CMD ?? './target/debug/wrt-web-builder'
const API = process.env.E2E_API ?? 'http://127.0.0.1:8080'
const SERVER_LOG = '/tmp/iwrt-server-e2e11.log'
const WORK_DIR = '/tmp/iwrt-e2e11'
const TS = Date.now()
const RECIPE = `e2e-walk-${String(TS).slice(-6)}`
const PW = `E2E11-$9'x` // 含 $ 和单引号：既验 shell 转义，也验页面/日志里不出现明文
const TP_NAME = 'iperf3（第三方源）'
const TP_URL = 'https://downloads.immortalwrt.org/releases/25.12.2/packages/mips_24kc/packages/iperf3-3.22-r1.apk'
const VERSION = '25.12.2'
const ok = { v: true }
const jobs = []

const log = (m) => {
  console.log(`   ${m}`)
  return true
}
const fail = (m) => {
  console.log(`   ✗ ${m}`)
  return false
}

async function apiGet(path) {
  const r = await fetch(`${API}${path}`)
  return { status: r.status, body: await r.json().catch(() => null), headers: Object.fromEntries(r.headers.entries()) }
}

async function waitHealth(timeout) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    const h = await fetch(`${API}/api/health`).then((r) => r.json()).catch(() => null)
    if (h?.ok) return true
    await sleep(1000)
  }
  throw new Error(`后端 ${timeout / 1000}s 内没起来，看 ${SERVER_LOG}`)
}

function serverPid() {
  const out = execSync('pgrep -x wrt-web-builder || true', { encoding: 'utf8' }).trim().split('\n').filter(Boolean)
  const alive = out.filter((p) => {
    try {
      return !/\) Z /.test(readFileSync(`/proc/${p}/stat`, 'utf8'))
    } catch {
      return false
    }
  })
  return alive.length ? Number(alive[alive.length - 1]) : 0
}

/** 冷启动后端：先删 <数据目录>/ib_cache（工具链必须真下载才有百分比），起服务后播种 auto_refresh=off */
async function restartServerCold() {
  const old = serverPid()
  if (old) {
    process.kill(old, 'SIGKILL')
    log(`kill 旧后端 pid=${old}`)
    await sleep(1500)
  }
  // 数据目录 = 服务 cwd 下的 ./data（不设 IWRT_DATA_DIR 时的默认）；工具链缓存在 <数据>/ib_cache
  execSync(`rm -rf ${REPO}/data/ib_cache`, { shell: '/bin/bash' })
  const env = { ...process.env }
  delete env.TMPDIR // 继承沙箱 TMPDIR 的话，沙箱目录一消失配置注入就报"本地文件读写失败"
  const out = openSync(SERVER_LOG, 'a')
  const err = openSync(SERVER_LOG, 'a')
  const p = spawn(SERVER_CMD, { cwd: REPO, detached: true, stdio: ['ignore', out, err], env })
  p.unref()
  await waitHealth(120_000)
  // 播种：关掉自动刷新（否则常驻循环会打官方站，和走查里的手动刷新抢）
  const r = await fetch(`${API}/api/settings`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ auto_refresh: false }),
  })
  if (!r.ok) throw new Error(`播种设置失败：PUT /api/settings ${r.status}`)
  await sleep(1000)
  log(`后端起来了 pid=${p.pid}（ib_cache 已删 → 工具链必须真下载；auto_refresh 已播种为关）`)
  return p.pid
}

async function waitStatus(id, want, timeout) {
  const deadline = Date.now() + timeout
  let lastStage = ''
  while (Date.now() < deadline) {
    const { body } = await apiGet(`/api/builds/${id}`)
    if (body?.stage) lastStage = body.stage
    if (body && body.status === want) return body
    if (body && (body.status === 'failed' || body.status === 'interrupted')) {
      throw new Error(`${id} 变成 ${body.status}（最后阶段 ${lastStage}）：[${body.err_code}] ${String(body.err_text).replace(/\s+/g, ' ').slice(0, 300)}`)
    }
    await sleep(4000)
  }
  throw new Error(`${id} 在 ${timeout / 1000}s 内没到 ${want}（最后阶段 ${lastStage}）`)
}

try {
  const DRY = process.env.E2E11_DRY === '1'
  // 本机模式（默认）不需要凭据；要冷跑 ssh 模式的话，连接信息在设置页/app.db 里，
  // 脚本冷启动会把 app.db 里的设置原样带过去（重启不清设置）。
  mkdirSync(WORK_DIR, { recursive: true })
  if (!DRY) await restartServerCold()

  const { browser, page, problems } = await openPage({ allowSseNoise: true })

  // ---------- 1. 版本 ----------
  await page.goto(BASE, { waitUntil: 'networkidle' })
  await page.getByTestId('version-chip').filter({ hasText: VERSION }).first().click()
  await page.getByTestId('select-target').waitFor({ timeout: 30_000 })
  const chipText = await page.getByTestId('version-chip').filter({ hasText: VERSION }).first().innerText()
  ok.v &= /抓于/.test(chipText) && !/数据可能过期/.test(chipText)
    ? log(`1) 版本选中 ${VERSION}（新鲜度标记：${chipText.replace(/\n/g, ' ')}）`)
    : fail(`版本新鲜度标记不对：${chipText.replace(/\n/g, ' ')}`)

  // ---------- 2. 机型三个入口都定位到同一台 ----------
  // 入口 A：target → subtarget → 机型下拉
  await page.getByTestId('select-target').click()
  await page.getByRole('option', { name: /^ath79/i }).first().click()
  await page.getByTestId('select-subtarget').waitFor({ timeout: 30_000 })
  await page.getByTestId('select-subtarget').click()
  await page.getByRole('option', { name: /^generic/i }).first().click()
  await page.getByTestId('device-combo-target').waitFor({ timeout: 30_000 })
  await page.getByTestId('device-combo-target').click()
  const devInput = page.getByPlaceholder(/输入关键字/)
  await devInput.waitFor({ timeout: 10_000 })
  await devInput.type('carambola', { delay: 25 })
  await page.getByTestId('device-option').filter({ hasText: '8dev_carambola2' }).first().waitFor({ timeout: 40_000 })
  await page.getByTestId('device-option').filter({ hasText: '8dev_carambola2' }).first().click()
  await page.getByTestId('device-summary').waitFor({ timeout: 20_000 })
  const sum1 = await page.getByTestId('device-summary').innerText()
  ok.v &= /8dev_carambola2/.test(sum1) && /ath79/.test(sum1) && /generic/.test(sum1)
    ? log(`2a) 级联入口定位到：${sum1.replace(/\n/g, ' ').slice(0, 120)}`)
    : fail(`级联入口的机型摘要不对：${sum1.slice(0, 160)}`)

  // 入口 B：厂商
  await page.getByTestId('tab-vendor').click()
  await page.getByTestId('select-vendor').waitFor({ timeout: 30_000 })
  await page.getByTestId('select-vendor').click()
  await page.getByTestId('vendor-option').filter({ hasText: /8dev/i }).first().click()
  await page.getByTestId('device-combo-vendor').waitFor({ timeout: 30_000 })
  await page.getByTestId('device-combo-vendor').click()
  await page.getByPlaceholder(/输入关键字/).first().fill('carambola')
  await page.getByTestId('device-option').filter({ hasText: '8dev_carambola2' }).first().click()
  const sum2 = await page.getByTestId('device-summary').innerText()
  ok.v &= /8dev_carambola2/.test(sum2) ? log('2b) 厂商入口（8dev → 机型）也落到同一台') : fail(`厂商入口没落到同一台：${sum2.slice(0, 160)}`)

  // 入口 C：关键字
  await page.getByTestId('tab-search').click()
  await page.getByTestId('device-combo-search').waitFor({ timeout: 30_000 })
  await page.getByTestId('device-combo-search').click()
  await page.getByPlaceholder(/输入关键字/).first().fill('carambola2')
  await page.getByTestId('device-option').filter({ hasText: '8dev_carambola2' }).first().waitFor({ timeout: 40_000 })
  await page.getByTestId('device-option').filter({ hasText: '8dev_carambola2' }).first().click()
  const sum3 = await page.getByTestId('device-summary').innerText()
  ok.v &= /8dev_carambola2/.test(sum3) ? log('2c) 关键字入口也落到同一台（三个入口写的是同一份 selected）') : fail(`关键字入口没落到同一台：${sum3.slice(0, 160)}`)
  await focusShot(page, 'device-card', '11-02-device.png')

  // ---------- 3. 出厂包灰显（不能取消的东西）+ 加 curl / htop ----------
  const factoryCount = Number((await page.getByTestId('factory-count').innerText()).replace(/\D/g, ''))
  const someFactory = await page.evaluate(() => document.querySelector('[data-testid^="factory-pkg-"]')?.getAttribute('data-testid') ?? '')
  ok.v &= factoryCount > 10 && someFactory
    ? log(`3a) 出厂包 ${factoryCount} 个灰显列出（例：${someFactory.replace('factory-pkg-', '')}），它们没有"移除"入口`)
    : fail(`出厂包灰显不对：count=${factoryCount} 样本=${someFactory}`)
  const chipBg = someFactory ? await page.getByTestId(someFactory).evaluate((el) => getComputedStyle(el).backgroundColor) : ''
  const bodyBg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor)
  ok.v &= chipBg && chipBg !== bodyBg ? log(`    灰显底色 ${chipBg} 区别于页面底色 ${bodyBg}`) : fail(`出厂包没有灰显底色：${chipBg}`)

  for (const name of ['curl', 'htop']) {
    await page.getByTestId('package-combo').click()
    const input = page.getByPlaceholder(/输入包名关键字/)
    await input.waitFor({ timeout: 10_000 })
    await input.fill('')
    await input.type(name, { delay: 25 })
    await page.getByTestId('package-option-' + name).waitFor({ timeout: 40_000 })
    await page.getByTestId('package-option-' + name).click()
    await page.keyboard.press('Escape')
    await page.getByTestId('pkg-chip-' + name).waitFor({ timeout: 20_000 })
  }
  log('3b) 可选包加了 curl、htop（Combobox 里带版本串，出厂包不在候选里）')
  // 拆卡后这张是「4. 定制软件包」；出厂清单在另一张 factory-package-card 里（由 04 逐项核对）
  await focusShot(page, 'custom-package-card', '11-03-packages.png')

  // ---------- 4. 第三方包（25.12 用 apk：ipk 喂给 apk 会 rc=99，见 内部设计记录 04 §4.3 ⑤） ----------
  await page.getByTestId('tp-add').click()
  await page.getByTestId('tp-name-0').fill(TP_NAME)
  await page.getByTestId('tp-url-0').fill(TP_URL)
  // 备注输入框在 2f8854e（归档挑包改版）里取消了，"没有备注框"由 05-thirdparty.mjs 断言；
  // 这里别再填 tp-note-0 —— 那个 testid 已不存在，等它只会超时。
  await page.getByTestId('thirdparty-gate').waitFor({ timeout: 10_000 })
  const gate = await page.getByTestId('thirdparty-gate').getAttribute('data-blocked')
  ok.v &= gate === 'false' ? log(`4) 第三方包填好（apk，${TP_URL.split('/').pop()}），前端校验不拦`) : fail(`第三方包被前端拦了：gate=${gate}`)
  await focusShot(page, 'thirdparty-card', '11-04-thirdparty.png')

  // ---------- 5. 存配方 → 套用配方 ----------
  await page.getByTestId('recipe-name').fill(RECIPE)
  await page.getByTestId('recipe-note').fill('e2e 11')
  await page.getByTestId('recipe-save').click()
  await page.getByTestId('recipe-msg').waitFor({ timeout: 20_000 })
  const saved = await page.getByTestId('recipe-msg').innerText()
  const recipeItem = await page.getByTestId(/^recipe-item-/).count()
  ok.v &= recipeItem > 0 && new RegExp(RECIPE).test(saved + (await page.innerText('body')))
    ? log(`5a) 配方存好（${RECIPE}），列表里 ${recipeItem} 条`)
    : fail(`配方没存上：${saved.slice(0, 120)}`)
  const savedId = await page
    .getByTestId(/^recipe-item-/)
    .filter({ hasText: RECIPE })
    .first()
    .evaluate((el) => String(el.getAttribute('data-testid')).replace('recipe-item-', ''))
    .catch(() => '')
  if (!savedId) throw new Error(`列表里找不到刚存的配方 ${RECIPE}`)
  const secretHint = await page.getByTestId(`recipe-secret-hint-${savedId}`).count()
  ok.v &= secretHint === 0
    ? log('    这条配方当时还没填过口令，所以列表条上没有“需重填”提示（提示只在“原本填过”时才出）')
    : fail(`没填过口令的配方却带上了口令提示：${await page.getByTestId(`recipe-secret-hint-${savedId}`).innerText()}`)

  await page.getByTestId(`recipe-apply-${savedId}`).click()
  await page.getByTestId('recipe-apply-result').waitFor({ timeout: 30_000 })
  const applyText = await page.getByTestId('recipe-apply-result').innerText()
  const missingCount = await page.getByTestId('recipe-missing').count()
  ok.v &= missingCount === 0
    ? log(`5b) 套用配方：没有"已经没了"的东西（坐标/机型/包都在），复核框正常关闭`)
    : log(`5b) 套用配方：复核列出没了的东西 → ${(await page.getByTestId('recipe-missing').innerText()).slice(0, 140)}`)
  await page.getByTestId('recipe-apply-close').click().catch(() => null)
  const chipsAfter = await page.evaluate(() => Array.from(document.querySelectorAll('[data-testid^="pkg-chip-"]')).map((e) => e.getAttribute('data-testid').replace('pkg-chip-', '')))
  const tpAfter = await page.getByTestId(/^thirdparty-row-/).count()
  ok.v &= chipsAfter.includes('curl') && chipsAfter.includes('htop') && tpAfter === 1
    ? log(`    套用之后表单内容回来了：包 ${chipsAfter.join('/')}、第三方 ${tpAfter} 条（口令是空的 —— 配方里没有明文）`)
    : fail(`套用配方之后表单不对：包=${chipsAfter.join('/')} 第三方=${tpAfter} 复核文本=${applyText.slice(0, 120)}`)
  await focusShot(page, 'recipe-panel', '11-05-recipe.png')

  // ---------- 6. 网络配置 ----------
  await page.getByTestId('net-lan-ip').fill('192.168.7.7')
  await page.getByTestId('net-hostname').fill('e2e-router')
  const sw = page.getByTestId('net-pppoe-enabled')
  if ((await sw.getAttribute('aria-checked')) !== 'true') await sw.click()
  await page.getByTestId('net-pppoe-username').fill('e2e-user@isp')
  await page.getByTestId('net-pppoe-password').fill(PW)
  await page.getByTestId('net-root-password').fill(PW)
  const ipv6 = page.getByTestId('net-ipv6')
  // 「保留 IPv6」默认开（= 不碰官方默认）；这里关掉 = 彻底禁用。
  // 点击条件只看当前开关态（true 就点），方向跟改名前完全一致，没有任何取反
  if ((await ipv6.getAttribute('aria-checked')) === 'true') await ipv6.click()
  // 网络卡底部不再有「配置摘要」：口令打码这件事挂在第 9 步提交卡片的 build-summary 上
  await page.getByTestId('build-summary').waitFor({ timeout: 10_000 })
  ok.v &= (await page.getByTestId('net-summary').count()) === 0
    ? log('6a) 网络卡底部没有配置摘要块了')
    : fail('网络卡底部还留着 net-summary')
  const netSummary = await page.getByTestId('build-summary').innerText()
  const pwLeakInSummary = netSummary.includes(PW)
  ok.v &= /PPPoE/.test(netSummary) && /192\.168\.7\.7/.test(netSummary) && /e2e-router/.test(netSummary) && !pwLeakInSummary && netSummary.includes('***') && netSummary.includes('保留 IPv6') && netSummary.includes('彻底禁用')
    ? log(`6) 网络配置填好（PPPoE / LAN 192.168.7.7 / 主机名 e2e-router / 不保留 IPv6＝彻底禁用），提交摘要里口令是 ***`)
    : fail(`网络摘要不对或泄漏明文：${netSummary.replace(/\n/g, ' | ').slice(0, 240)}`)
  await focusShot(page, 'network-panel', '11-06-network.png')

  // ---------- 6.5 带口令存一份 → 套用 → 后端必须报"配方不存密码，请重填" ----------
  // 为什么要单独存一份带口令的：上面那份是在填网络之前存的，本来就没口令，
  // 只能验“没口令就没提示”；补填提示（docs/api.md §8.4）需要一个真的存过口令的配方才能验。
  const RECIPE2 = `${RECIPE}-pw`
  await page.getByTestId('recipe-name').fill(RECIPE2)
  await page.getByTestId('recipe-save').click()
  await page.getByTestId('recipe-msg').waitFor({ timeout: 20_000 })
  const id2 = await page
    .getByTestId(/^recipe-item-/)
    .filter({ hasText: RECIPE2 })
    .first()
    .evaluate((el) => String(el.getAttribute('data-testid')).replace('recipe-item-', ''))
    .catch(() => '')
  if (!id2) throw new Error(`列表里找不到带口令的配方 ${RECIPE2}`)
  const hint2 = await page.getByTestId(`recipe-secret-hint-${id2}`).innerText().catch(() => '')
  ok.v &= /不存密码|需重填/.test(hint2) ? log(`6.5a) 存过口令的配方条上有提示：${hint2}`) : fail(`带口令的配方没写补填提示：${hint2}`)
  await page.getByTestId(`recipe-apply-${id2}`).click()
  await page.getByTestId('recipe-apply-result').waitFor({ timeout: 30_000 })
  const apply2 = (await page.getByTestId('recipe-apply-result').innerText()).replace(/\n/g, ' | ')
  ok.v &= /secrets_not_stored/.test(apply2)
    ? log(`6.5b) 套用之后后端明写不存密码：${apply2.slice(0, 110)}…`)
    : fail(`套用带口令的配方没有 secrets_not_stored：${apply2.slice(0, 200)}`)
  await page.getByTestId('recipe-apply-close').click().catch(() => null)
  const pwBoxes = await page.evaluate(() => ['net-pppoe-password', 'net-root-password'].map((t) => document.querySelector(`[data-testid="${t}"]`)?.value ?? null))
  ok.v &= pwBoxes.every((x) => x === '') ? log('    套用之后两个口令框是空的（配方里本来就没有明文）') : fail(`套用之后口令框不是空的：${JSON.stringify(pwBoxes)}`)
  // 重填（重新构建要重填就是这句的实际意思）
  await page.getByTestId('net-pppoe-password').fill(PW)
  await page.getByTestId('net-root-password').fill(PW)
  const netSummary2 = await page.getByTestId('build-summary').innerText()
  ok.v &= netSummary2.includes('***') && !netSummary2.includes(PW)
    ? log('    重填之后摘要里口令仍是 ***')
    : fail('重填之后摘要没把口令打码')
  await focusShot(page, 'recipe-panel', '11-06b-recipe-secrets.png')

  // E2E11_DRY=1：只跑 UI 那几步骤（不提交构建）。冷构建要十几分钟，先花一分钟把选择器跑对
  if (process.env.E2E11_DRY === '1') {
    ok.v &= report('11 端到端走查（DRY：到提交之前）', problems)
    await browser.close()
    process.exit(ok.v ? 0 : 1)
  }

  // ---------- 7. 提交构建：阶段进度 + 工具链百分比 + 日志流 ----------
  await page.getByTestId('build-submit').click()
  await page.getByTestId('build-id').first().waitFor({ timeout: 20_000 })
  const buildId = (await page.getByTestId('build-id').first().innerText()).trim()
  jobs.push(buildId)
  log(`7) 提交成功：${buildId}（冷缓存 → 工具链要真下载）`)

  let toolPct = -1
  let toolText = ''
  let maxLogLines = 0
  const deadline = Date.now() + 1_800_000 // 冷构建留 30 分钟
  while (Date.now() < deadline) {
    const { body } = await apiGet(`/api/builds/${buildId}`)
    const pctAttr = await page.getByTestId('build-progress-bar').getAttribute('data-pct').catch(() => null)
    const progText = await page.getByTestId('build-progress-text').innerText().catch(() => '')
    if (body?.stage === '工具链' && pctAttr && pctAttr !== '') {
      const n = Number(pctAttr)
      if (n > toolPct) {
        toolPct = n
        toolText = progText
      }
    }
    maxLogLines = Math.max(maxLogLines, await page.getByTestId('log-line').count())
    if (body && (body.status === 'succeeded' || body.status === 'failed' || body.status === 'interrupted')) break
    if (toolPct > 0 && maxLogLines > 20 && body?.stage && body.stage !== '工具链') break // 进度与日志都看到了，剩下的等结题就行
    await sleep(1500)
  }
  ok.v &= toolPct > 0 && /MB|B /.test(toolText)
    ? log(`    工具链下载有百分比也有字节：${toolText} （进度 ${toolPct}%）`)
    : fail(`工具链阶段没看到百分比进度：pct=${toolPct} 文本="${toolText}"`)
  ok.v &= maxLogLines > 20 ? log(`    SSE 日志流实时增长到 ${maxLogLines} 行`) : fail(`日志流只有 ${maxLogLines} 行`)
  const stagesSeen = await page.locator('[data-testid^="stage-step-"]').evaluateAll((els) => els.filter((e) => e.getAttribute('data-state') !== 'todo').map((e) => e.textContent?.trim()))
  ok.v &= stagesSeen.length >= 2 ? log(`    进度条上已点亮的阶段：${stagesSeen.join(' → ')}`) : fail(`进度条没动：${stagesSeen.join('/')}`)
  await focusShot(page, 'build-watch', '11-07-progress.png')

  const detail = await waitStatus(buildId, 'succeeded', 1_800_000)
  log(`8) 构建成功：用时 ${detail.summary?.duration_secs} s，ImageBuilder ${detail.summary?.ib?.reused ? '复用缓存' : '本次新下载'}，manifest ${detail.summary?.manifest_packages} 个包`)
  const logLines = await page.getByTestId('log-line').allInnerTexts()
  const allLog = logLines.join('\n')
  ok.v &= !allLog.includes(PW) ? log(`    页面日志 ${logLines.length} 行里没有口令明文（口令含 $ 和单引号）`) : fail('页面日志里出现了口令明文')
  const pkgLine = allLog.split('\n').find((l) => /manifest 共/.test(l)) ?? ''
  // 后端的确认句只报数量（实测：“manifest 共 178 个包，指定的 2 个可选包 + 1 个第三方包都在”），
  // 具体包名靠下面下载 .manifest 文件核。
  ok.v &= /指定的 2 个可选包 \+ 1 个第三方包都在/.test(pkgLine)
    ? log(`    后端自己数了一遍：${pkgLine.slice(0, 120)}`)
    : fail(`manifest 确认行没对上我们加的包：${pkgLine.slice(0, 160)}`)
  await focusShot(page, 'build-watch', '11-08-success.png')

  // ---------- 8. 下载 sysupgrade 并用 sha256sum -c 验 ----------
  await page.getByTestId('artifact-build-id').waitFor({ timeout: 30_000 })
  const sysRow = page.locator('[data-testid="artifact-row"][data-kind="sysupgrade"]')
  const sysName = await sysRow.getAttribute('data-name')
  const rowSha = await sysRow.locator('[data-testid="artifact-sha"]').getAttribute('data-sha256')
  const dl = page.waitForEvent('download', { timeout: 120_000 })
  await page.locator(`[data-testid="artifact-download"][data-name="${sysName}"]`).click()
  const download = await dl
  const tmpPath = await download.path()
  if (!tmpPath) throw new Error('下载没落盘')
  const file = `${WORK_DIR}/${sysName}`
  writeFileSync(file, readFileSync(tmpPath))
  const got = createHash('sha256').update(readFileSync(file)).digest('hex')
  const head = await apiGet(`/api/builds/${buildId}/artifacts/${sysName}`)
  ok.v &= got === rowSha ? log(`9) 下载 ${sysName}（${readFileSync(file).byteLength} 字节）：sha256 与页面一致 ${got.slice(0, 16)}…`) : fail(`落盘 sha256 ${got} != 页面 ${rowSha}`)
  ok.v &= head.headers['x-sha256'] === got ? log(`    与后端 X-Sha256 也一致（Content-Disposition 给的文件名：${download.suggestedFilename()}）`) : fail(`X-Sha256 ${head.headers['x-sha256']} 与落盘不一致`)
  writeFileSync(`${WORK_DIR}/${sysName}.sha256`, `${got}  ${sysName}\n`)
  const check = execSync(`cd ${WORK_DIR} && sha256sum -c ${sysName}.sha256`, { encoding: 'utf8', shell: '/bin/bash' })
  ok.v &= /: OK$/.test(check.trim()) ? log(`    sha256sum -c 通过：${check.trim()}`) : fail(`sha256sum -c 没过：${check.trim()}`)
  const manifestRow = page.locator('[data-testid="artifact-row"][data-kind="manifest"]')
  const manifestName = await manifestRow.getAttribute('data-name')
  const dlMan = page.waitForEvent('download', { timeout: 60_000 })
  await page.locator(`[data-testid="artifact-download"][data-name="${manifestName}"]`).click()
  const man = await dlMan
  const manPath = await man.path()
  const manText = readFileSync(manPath ?? '', 'utf8')
  ok.v &= /\biperf3\b/.test(manText) && /\bcurl\b/.test(manText) && /\bhtop\b/.test(manText)
    ? log(`    manifest 真下载（${man.suggestedFilename()}）：里面确有 iperf3 / curl / htop —— 页面选的包真进了固件`)
    : fail(`manifest 里缺包：${manText.slice(0, 120)}`)
  const officialBadge = await page.locator('[data-testid="artifact-row"][data-origin="official"] [data-testid="artifact-official"]').count()
  ok.v &= officialBadge > 0 ? log('    initramfs-kernel.bin 标成"官方原件"（里面没有这些包）') : fail('官方原件徽章没出现')
  await focusShot(page, 'artifact-panel', '11-09-download.png')

  // ---------- 9. 历史里看得见这条 ----------
  await page.getByTestId('history-refresh').click()
  await sleep(2000)
  const histRow = page.getByTestId('history-row').filter({ has: page.locator(`[data-testid="history-open"][data-id="${buildId}"]`) })
  const histText = (await histRow.innerText()).replace(/\s+/g, ' ')
  const artCell = await histRow.locator('[data-testid="history-artifacts"]').getAttribute('data-kept')
  ok.v &= /成功/.test(histText) && /\d+ s|\d+ min/.test(histText) && artCell === '1'
    ? log(`10) 历史里这条是"成功 + 耗时 + 产物可下载"：${histText.slice(0, 120)}…`)
    : fail(`历史里这条不对劲：${histText.slice(0, 200)}`)
  await focusShot(page, 'history-panel', '11-10-history.png')

  const file2 = await shot(page, '11-e2e-full.png')
  ok.v &= report('11 端到端走查', problems)
  console.log(`构建：${buildId} · 固件：${file} · 配方：${RECIPE}`)
  console.log(`截图：${file2}`)
  await browser.close()
} catch (e) {
  console.log(`✗ 脚本异常：${e?.stack ?? e}`)
  ok.v = false
}

process.exit(ok.v ? 0 : 1)
