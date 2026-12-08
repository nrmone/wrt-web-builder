/**
 * 包名中文显示的浏览器端到端（plans/feat-pkg-i18n-cn-display.md §Verification）。**不跑真构建、不碰外网**。
 *
 * 跑法（自带后端 + 数据副本 + 本地 mock 中文名服务器，端口默认 8081）：
 *   IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/16-pkg-i18n.mjs
 *   # 只跑 API 段（没装 playwright 时）：E2E_NO_BROWSER=1 node frontend/e2e/16-pkg-i18n.mjs
 *
 * 中文名数据源用一个**本地 node mock** 顶替 jsDelivr（基址指过去，`IWRT_PKG_I18N_BASE`）：
 * 走查全程离线，抓得到 / 抓不到都是确定的，不取决于当时能不能出网。两个下载源照旧指 discard 端口。
 *
 * 要验的几件事（前端显示层，后端抓取/校验逻辑已由 crates/server/tests/pkg_i18n_http.rs 钉住）：
 * 1. status / lookup 两个接口的形状（版本号、行数、只回命中的）；
 * 2. 四个显示点都内联出中文名：搜索候选行、已选 chip（走 lookup）、常用包 chip、出厂包 chip；
 * 3. 没命中的包**不显示**中文名（zh 是 null 就不渲染，不是显示空串或 "null"）；
 * 4. 设置页状态卡报出"存了几行、哪一版"；
 * 5. 数据源正常时**没有**告警条；桩一个 last_error 出来 → 告警条出现并带原因，撤桩后消失。
 *
 * mock 数据里的 curl / zsh / luci 都在副本库 25.12.2/mips_24kc 的 feed 索引里（luci 还是
 * 8dev_carambola2 的出厂包），所以搜索、常用包、出厂包三处都能命中中文名。
 */
import { createServer } from 'node:http'
import { execSync, spawn } from 'node:child_process'
import { openSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as sleep } from 'node:timers/promises'

import { openPage, report, selectCombo, shot } from './helpers.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const REPO = process.env.IWRT_REPO ?? resolve(here, '../..')
const PORT = process.env.E2E16_PORT ?? '8081'
const BASE = process.env.E2E_BASE ?? `http://127.0.0.1:${PORT}`
const API = BASE
const DATA = '/tmp/iwrt-e2e16'
const LOG = '/tmp/iwrt-server-e2e16.log'

// ── mock 中文名数据（自包含，不依赖上游仓库）──────────────────────────────
const I18N_VERSION = '2026.12.6'
const I18N_SCHEMA = '1'
const I18N_PACKAGES_TSV =
  'pkg\tzh\tnote\tcat\n' +
  'curl\t网络下载工具\t命令行 HTTP 工具\tnetwork\n' +
  'zsh\t命令行终端\t交互式 Shell\tzsh\n' +
  'luci\t网页管理界面\tLuCI 配置界面\tluci\n'
const I18N_ALIAS_TSV = 'alias\tpkg\n管理界面\tluci\n'
// 常用包清单：三个都进清单，chip 才能各自的中文名被看到
const COMMON_LIST = 'curl zsh luci'

let ok = true
let problems = { console: [], requests: [] }
const log = (m) => { console.log(`  ✓ ${m}`); return true }
const fail = (m) => { console.log(`  ✗ ${m}`); return false }

function killStale() {
  execSync(`pkill -f '[w]rt-web-builder$' || true`, { shell: '/bin/bash' })
}

/**
 * 起一个本地 mock jsDelivr。路由按路径后缀（和 Rust 集成测试同一套判据）：
 * HEAD …@latest/data/packages.tsv → 回 x-jsd-version 头（版本解析走这条兜底）；
 * GET …@<ver>/SCHEMA_VERSION → schema；GET …@<ver>/data/{packages,alias}.tsv → 两份 TSV。
 */
function startI18nMock() {
  const hits = new Map()
  const server = createServer((req, res) => {
    const path = (req.url ?? '').split('?')[0]
    hits.set(`${req.method} ${path}`, (hits.get(`${req.method} ${path}`) ?? 0) + 1)
    const send = (status, headers, body) => {
      const buf = Buffer.from(body ?? '')
      res.writeHead(status, { ...headers, 'content-length': buf.length })
      res.end(req.method === 'HEAD' ? undefined : buf)
    }
    if (path.endsWith('data/packages.tsv')) {
      if (req.method === 'HEAD') send(200, { 'x-jsd-version': I18N_VERSION, 'x-jsd-version-type': 'version' }, '')
      else send(200, { 'content-type': 'text/plain; charset=utf-8' }, I18N_PACKAGES_TSV)
    } else if (path.endsWith('data/alias.tsv')) {
      send(200, { 'content-type': 'text/plain; charset=utf-8' }, I18N_ALIAS_TSV)
    } else if (path.endsWith('SCHEMA_VERSION')) {
      send(200, { 'content-type': 'text/plain; charset=utf-8' }, I18N_SCHEMA)
    } else {
      send(404, {}, '')
    }
  })
  return new Promise((res) => {
    server.listen(0, '127.0.0.1', () => res({ server, port: server.address().port, hits }))
  })
}

async function apiFetch(path, init) {
  const r = await fetch(`${API}${path}`, init)
  return { status: r.status, body: await r.json().catch(() => null) }
}

async function waitHealth(timeoutMs) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    const h = await fetch(`${API}/api/health`).then((r) => r.json()).catch(() => null)
    if (h?.ok) return true
    await sleep(500)
  }
  throw new Error(`后端 ${timeoutMs / 1000}s 内没起来，看 ${LOG}`)
}

/** 等后台那次启动抓取落库（version 非空）。抓不到就抛，别让后面断言对着空数据跑。 */
async function waitI18n(timeoutMs) {
  const deadline = Date.now() + timeoutMs
  let last = null
  while (Date.now() < deadline) {
    last = await fetch(`${API}/api/packages/i18n/status`).then((r) => r.json()).catch(() => null)
    if (last?.version) return last
    await sleep(300)
  }
  throw new Error(`中文名数据源 ${timeoutMs / 1000}s 内没抓到：${JSON.stringify(last)}`)
}

/** 轮询某 testid 的文本，直到包含目标（中文名是异步查/异步渲染的，不能立刻断言）。 */
async function waitContains(page, testid, text, timeout = 10_000) {
  const el = page.getByTestId(testid)
  await el.waitFor({ timeout })
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    const t = await el.innerText().catch(() => '')
    if (t.includes(text)) return t
    await sleep(200)
  }
  throw new Error(`${testid} 在 ${timeout}ms 内没出现「${text}」，当前文本：${await el.innerText().catch(() => '?')}`)
}

let mock = null
let server = null
let browser = null
let page = null
try {
  // ── 起 mock 中文名服务器 + 后端（数据副本；三处基址全离线）──
  mock = await startI18nMock()
  const i18nBase = `http://127.0.0.1:${mock.port}/gh/nrmone/wrt-packages-i18n`
  killStale()
  execSync(`rm -rf ${DATA} && cp -a ${REPO}/data ${DATA}`, { shell: '/bin/bash' })
  execSync(`rm -f ${LOG}`)
  const out = openSync(LOG, 'a')
  const env = {
    ...process.env,
    IWRT_LISTEN: `127.0.0.1:${PORT}`,
    IWRT_DATA_DIR: DATA,
    IWRT_DOWNLOAD_BASE: 'http://127.0.0.1:9',
    OWRT_DOWNLOAD_BASE: 'http://127.0.0.1:9',
    IWRT_PKG_I18N_BASE: i18nBase,
    IWRT_COMMON_PACKAGES: COMMON_LIST,
    RUST_LOG: 'info',
  }
  delete env.TMPDIR
  server = spawn(process.env.IWRT_SERVER_CMD ?? './target/debug/wrt-web-builder', {
    cwd: REPO,
    detached: true,
    stdio: ['ignore', out, out],
    env,
  })
  server.unref()
  await waitHealth(60_000)
  await sleep(800)
  if (server.exitCode !== null) {
    throw new Error(`后端启动后立即退出（exit ${server.exitCode}），日志尾部：${execSync(`tail -5 ${LOG}`, { encoding: 'utf8' })}`)
  }
  const status0 = await waitI18n(30_000)

  // ══ 1. API：status 形状 ═══════════════════════════════════════════════
  ok &= status0.version === I18N_VERSION && status0.row_count === 3 && status0.alias_count === 1
    ? log(`status：版本 ${status0.version}、${status0.row_count} 行、${status0.alias_count} 条 alias`)
    : fail(`status 不对：${JSON.stringify(status0)}`)
  ok &= status0.last_error === null && status0.using_default === false && status0.env_key === 'IWRT_PKG_I18N_BASE'
    ? log('status：无错误、基址来自 IWRT_PKG_I18N_BASE（不是内置默认）')
    : fail(`status 来源/错误不对：${JSON.stringify(status0)}`)
  ok &= status0.base_url === i18nBase
    ? log(`status：base_url 就是 mock 地址`)
    : fail(`base_url 不对：${status0.base_url}`)

  // ══ 2. API：lookup 只回命中的 ══════════════════════════════════════════
  const lk = await apiFetch('/api/packages/i18n/lookup', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ names: ['curl', 'zsh', 'nonexistent-e2e16-pkg'] }),
  })
  const items = lk.body?.items ?? {}
  ok &= lk.status === 200 && items.curl?.zh === '网络下载工具' && items.zsh?.zh === '命令行终端' && !('nonexistent-e2e16-pkg' in items)
    ? log('lookup：命中的回 zh/note/cat，miss 的不出现')
    : fail(`lookup 不对：${lk.status} ${JSON.stringify(lk.body)}`)

  if (process.env.E2E_NO_BROWSER) {
    console.log('（E2E_NO_BROWSER=1：只跑 API 段，浏览器部分跳过）')
    process.exit(ok ? 0 : 1)
  }

  const routed = await openPage({})
  ;({ browser, page, problems } = routed)

  // ══ 3. 选机型 → 常用包 / 出厂包 chip 的中文名 ═══════════════════════════
  await page.goto(BASE, { waitUntil: 'networkidle' })
  await selectCombo(page, { version: '25.12.2', target: 'ath79', subtarget: 'generic', device: '8dev_carambola2' })
  await page.getByTestId('common-packages').waitFor({ timeout: 20_000 })
  await page.getByTestId('common-chip-curl').waitFor({ timeout: 30_000 })

  await waitContains(page, 'common-chip-curl', '网络下载工具')
  await waitContains(page, 'common-chip-zsh', '命令行终端')
  ok && log('常用包 chip：curl/zsh 内联出中文名（common-state 带的 zh）')

  // 出厂包：luci 是这台机型的出厂包；镜像默认组默认只列 12 个，先确保展开
  const factoryToggle = page.getByTestId('factory-toggle')
  if ((await factoryToggle.count()) > 0) await factoryToggle.click()
  await waitContains(page, 'factory-pkg-luci', '网页管理界面')
  ok && log('出厂包 chip：luci 内联出中文名（device 的 factory_packages 带的 zh）')
  await shot(page, '16-factory-zh.png')

  // ══ 4. 搜索候选行 + 已选 chip 的中文名 ══════════════════════════════════
  await page.getByTestId('package-combo').click()
  const searchInput = page.getByPlaceholder('输入包名关键字')
  await searchInput.waitFor({ timeout: 10_000 })
  await searchInput.type('curl', { delay: 30 })
  await page.getByTestId('package-option-curl').waitFor({ timeout: 20_000 })
  await waitContains(page, 'package-option-curl', '网络下载工具')
  ok && log('搜索候选行：curl 内联出中文名（search 响应带的 zh）')
  await shot(page, '16-search-zh.png')

  // 选中它 → 已选 chip 走 lookup 拿中文名
  await page.getByTestId('package-option-curl').click()
  await page.getByTestId('pkg-chip-curl').waitFor({ timeout: 5_000 })
  await waitContains(page, 'pkg-chip-curl', '网络下载工具')
  ok && log('已选 chip：curl 经 lookup 拿到中文名并内联显示')

  // 没命中的包不显示中文名：再加一个索引里有、但 mock TSV 没有的包
  await searchInput.fill('zsh')
  await page.getByTestId('package-option-wpad-openssl').waitFor({ timeout: 20_000 }).catch(() => {})
  await searchInput.fill('tcpdump')
  const tcpOption = page.getByTestId('package-option-tcpdump')
  if ((await tcpOption.count()) > 0) {
    await tcpOption.click()
    await page.getByTestId('pkg-chip-tcpdump').waitFor({ timeout: 5_000 })
    // tcpdump 不在 mock TSV 里 → chip 只有英文名，没有中文 span
    await sleep(800) // 等 lookup 回来（应回空，不加中文）
    const chipText = await page.getByTestId('pkg-chip-tcpdump').innerText()
    ok &= !/工具|终端|界面/.test(chipText) && chipText.includes('tcpdump')
      ? log('没命中的包（tcpdump）：chip 只有英文原名，不渲染空中文名')
      : fail(`miss 的包显示了中文名：${chipText}`)
  } else {
    ok && log('（tcpdump 不在索引里，跳过 miss 分支）')
  }

  // ══ 5. 设置页状态卡 ════════════════════════════════════════════════════
  await page.getByTestId('settings-open').click()
  await page.getByTestId('settings-pkg-i18n-card').waitFor({ timeout: 10_000 })
  const summary = await page.getByTestId('settings-pkg-i18n-summary').innerText()
  ok &= summary.includes('3 个包') && summary.includes(I18N_VERSION)
    ? log(`设置页状态卡：${summary.split('。')[0]}`)
    : fail(`状态卡摘要不对：${summary}`)
  const baseShown = await page.getByTestId('settings-pkg-i18n-base').innerText()
  ok &= baseShown === i18nBase
    ? log('设置页状态卡：base_url 回显')
    : fail(`base_url 回显不对：${baseShown}`)
  ok &= (await page.getByTestId('settings-pkg-i18n-error').count()) === 0
    ? log('数据源正常：状态卡没有错误行')
    : fail('数据源正常却显示了错误行')
  await shot(page, '16-settings-card.png')
  await page.getByTestId('settings-back').click()
  await page.getByTestId('package-combo').waitFor({ timeout: 10_000 })

  // ══ 6. 告警条：正常时没有；桩一个 last_error → 出现；撤桩 → 消失 ═════════
  ok &= (await page.getByTestId('pkg-i18n-warn').count()) === 0
    ? log('数据源正常：构建页没有告警条')
    : fail('数据源正常却出现了告警条')

  const stubStatus = {
    base_url: i18nBase, env_key: 'IWRT_PKG_I18N_BASE', using_default: false,
    version: null, schema_version: null, row_count: null, alias_count: null,
    fetched_at: null, last_error: '走查桩：模拟数据源连不上', supported_schema_version: 1, updating: false,
  }
  await page.route('**/api/packages/i18n/status*', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(stubStatus) }),
  )
  await page.reload({ waitUntil: 'networkidle' })
  const warn = page.getByTestId('pkg-i18n-warn')
  await warn.waitFor({ timeout: 10_000 })
  const warnText = await warn.innerText()
  // 桩的 version=null（从没抓到）→ 文案应说"只显示英文包名"，并带上原因
  ok &= warnText.includes('还没抓到手') && warnText.includes('走查桩')
    ? log('桩出 last_error → 告警条出现并带上原因')
    : fail(`告警条文案不对：${warnText}`)
  ok &= (await page.getByTestId('pkg-i18n-retry').count()) === 1
    ? log('告警条带「重试」按钮')
    : fail('告警条没有重试按钮')
  await shot(page, '16-warn-bar.png')

  await page.unroute('**/api/packages/i18n/status*')
  await page.reload({ waitUntil: 'networkidle' })
  await sleep(1500) // 等真实 status 抓回来（无错误）
  ok &= (await page.getByTestId('pkg-i18n-warn').count()) === 0
    ? log('撤桩后真实 status 无错误 → 告警条消失')
    : fail('撤桩后告警条还在')

  ok &= report('16 包名中文显示', problems)
} catch (err) {
  ok &&= fail(`走查中断：${err?.message ?? err}`)
  if (page) await shot(page, '16-abort.png').catch(() => {})
} finally {
  if (browser) await browser.close().catch(() => {})
  if (mock) mock.server.close()
  killStale()
}
process.exit(ok ? 0 : 1)
