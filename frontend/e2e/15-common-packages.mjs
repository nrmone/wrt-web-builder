/**
 * 「常用包」的浏览器端到端（plans/feat-common-packages.md 测试与文档一节）。**不跑真构建**。
 *
 * 跑法（自带后端与数据副本，端口默认 8079）：
 *   WRT_PLAYWRIGHT_DIR=… node frontend/e2e/15-common-packages.mjs
 *   # 只跑 API 段（没装 playwright 时）：E2E_NO_BROWSER=1 node frontend/e2e/15-common-packages.mjs
 *
 * 要验的七件事：
 * 1. 机型没定位 → 常用包区**不渲染**（不是渲染了再置灰：没有 target/subtarget 就判不了，
 *    这时候显示出来的"不存在"全是假红）；
 * 2. feed 索引没就绪 → 整块置灰（点 chip 只出提示、不加包）；
 *    kmods / 机型专属索引抓取失败 → **不置灰**，那一类 chip 带「未校验」并且仍可点（决策 5/16）；
 * 3. 点一个 chip → 已选 +1、chip 变已选态；再点同一个 → 已选不变（幂等，也不反选）；
 *    点「已在出厂」的 chip → 只出提示，不加包；
 * 4. 已选列表里删掉这个包 → chip 恢复未选中；
 * 5. 设置页改清单保存 → 构建页用的就是新清单，而且显示的是**排好序**的值
 *    （luci → 其它 → lib → kmod，去重 + 小写）；
 * 6. 清空保存 → 构建页显示「清单为空」；点「恢复默认」→ 填回 `.env` 那份并落库
 *    （清空与恢复默认在库里是两个不同状态：`''` 与 NULL）；
 * 7. 两份清单互不串：OpenWrt 那份里的名字不会出现在 ImmortalWrt 的常用包区。
 *
 * 数据用仓库 data/ 的副本（/tmp/iwrt-e2e15）：里面有 ImmortalWrt 25.12.2 / ath79 / generic 的
 * profiles 和 mips_24kc 的 feed 索引（10045 个包），**没有**机型专属与内核模块索引 ——
 * 正好是"kmods 判不了"的那条路。库副本是 v7，服务起来会升到 v10，顺带验一次真升级
 * （断言 user_version=SCHEMA_VERSION 且 feed 行数没丢）。
 *
 * 两个下载源都指到 discard 端口（127.0.0.1:9）：这条走查**不碰外网**，
 * 于是"target/kmods 抓取失败"是确定的，而不是取决于当时能不能出网。
 * feed 索引在副本库里，不需要下载。
 */
import { execSync, spawn } from 'node:child_process'
import { openSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as sleep } from 'node:timers/promises'

import { openPage, report, selectCombo, shot } from './helpers.mjs'

// 仓库根按脚本位置推（写死绝对路径的后果：换机器/换目录后走查照跑，
// 但 cp 的是别的仓库的 data/，断言全对却测的是另一份数据）
const here = dirname(fileURLToPath(import.meta.url))
const REPO = process.env.WRT_REPO ?? resolve(here, '../..')
const PORT = process.env.E2E15_PORT ?? '8079'
const BASE = process.env.E2E_BASE ?? `http://127.0.0.1:${PORT}`
const API = BASE
const DATA = '/tmp/iwrt-e2e15'
const LOG = '/tmp/iwrt-server-e2e15.log'

// .env 默认清单故意给成"乱序 + 重复 + 大写 + 换行分隔"：
// 保存/读取后必须变成规范顺序 `luci curl nonexistent-e2e15-pkg zsh kmod-nft-fullcone`，
// 这条同时钉住"排序只在后端一处"（决策 4）与"换行也算分隔符"。
const IWRT_ENV_LIST = 'zsh curl CURL\nkmod-nft-fullcone luci nonexistent-e2e15-pkg'
const IWRT_SORTED = 'luci curl nonexistent-e2e15-pkg zsh kmod-nft-fullcone'
const OWRT_LIST = 'luci tcpdump luci-app-vlmcsd'
// 保存/读取后会变成规范顺序（luci* 在前，其余按字典序）：断言用这个值
const OWRT_SORTED = 'luci luci-app-vlmcsd tcpdump'

let ok = true
let problems = { console: [], requests: [] }
const log = (m) => { console.log(`  ✓ ${m}`); return true }
const fail = (m) => { console.log(`  ✗ ${m}`); return false }

/**
 * 杀掉残留的后端进程。
 *
 * **必须用 `-f` + 括号技巧**：`pkill -x wrt-web-builder` 匹配的是进程名（comm 被截到 15 字符，
 * 实际是 `wrt-web-builde`），永远匹配不上 → 老服务没死透，新服务 bind 失败退出，
 * 走查接着跑在老服务的端口上（数据副本还指向已被删掉的上一轮目录）。
 * 括号是为了让 pkill 自己的命令行不被自己的正则匹配上（否则会把自己杀掉）。
 */
function killStale() {
  // `$` 锚在行尾：只杀"命令行就是那个二进制"的进程。
  // 不锚的后果很实在：从仓库目录里跑 `node /workspace/wrt-web-builder/frontend/e2e/15-….mjs`
  // 时，走查自己也在匹配范围里 —— 表现为脚本无声退出，什么都测不出来。
  execSync(`pkill -f '[w]rt-web-builder$' || true`, { shell: '/bin/bash' })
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

async function putSettings(obj) {
  return apiFetch('/api/settings', {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(obj),
  })
}

/** `[(9,)]` / `[('abc',)]` 这种元组串里取第一个整数（断言只看数值，不解析元组）。 */
function firstNum(text) {
  const m = String(text).match(/-?\d+/)
  return m ? Number(m[0]) : Number.NaN
}

/**
 * 直查副本库。SQL 走**环境变量**传给 python，不拼进命令行字符串。
 *
 * 拼字符串的两层坑都实测过：
 * ① SQL 里的单引号撞上 python 的三引号 → python 语法错误，报错只说 unterminated string；
 * ② 改成双引号后，`scope="feed"` 里的 `"feed"` 被 SQLite 解析成**列名**（这张表真有个叫 feed 的列），
 *    条件悄悄变成"列比列"，计数永远是 0 —— 于是断言"行数没丢"永远失败，却看不出查询写错了。
 * 走 env 就没有引号层级这回事。
 */
function sqliteQuery(sql) {
  return execSync(
    `uv run python -c 'import os,sqlite3;print(sqlite3.connect(os.environ["E2E15_DB"]).execute(os.environ["E2E15_SQL"]).fetchall())'`,
    { encoding: 'utf8', env: { ...process.env, E2E15_DB: `${DATA}/app.db`, E2E15_SQL: sql } },
  ).trim()
}

/**
 * 把"kmods / 机型专属索引没抓到"这个前提在副本里造出来（第 2b 段要的就是它）。
 *
 * 为什么必须自己造：这两类索引行是**真跑过构建或刷新元数据**之后才进库的。
 * 上一轮 `11-e2e.mjs`（真构建）刚把 ath79/generic 的 kmods 与 target 索引抓全，
 * 于是这条走查再跑就会看到"索引都齐"：partial 提示不出现、kmod 包变成可添加、
 * 统计行里没有「未校验」—— 三条断言一起红，而改动其实跟它们毫无关系。
 * 走查的前提不能靠"仓库 data/ 里恰好还留着老状态"。
 */
function dropKmodAndTargetIndex() {
  execSync(
    `uv run python -c "
import sqlite3
c = sqlite3.connect('${DATA}/app.db')
c.execute(\\"delete from meta_packages where source='immortalwrt' and version='25.12.2' and target='ath79' and subtarget='generic' and scope in ('kmods','target')\\")
c.commit()
"`,
    { shell: '/bin/bash' },
  )
}

/** 副本库里若有 settings 行（开发库被新版打开过），清掉 → 三态从"从没设过"起步。 */
function clearSettingsRows() {
  execSync(
    `uv run python -c "
import sqlite3
c = sqlite3.connect('${DATA}/app.db')
tabs = [r[0] for r in c.execute(\\"select name from sqlite_master where type='table' and name='settings'\\")]
if tabs:
    c.execute('delete from settings')
    c.commit()
"`,
    { shell: '/bin/bash' },
  )
}

async function chipState(page, name) {
  const el = page.getByTestId(`common-chip-${name}`)
  if ((await el.count()) === 0) return null
  return {
    state: await el.getAttribute('data-state'),
    badge: await el.getAttribute('data-badge'),
    selected: await el.getAttribute('data-selected'),
  }
}

async function selectedCount(page) {
  const el = page.getByTestId('selected-packages').locator('p').first()
  if ((await el.count()) === 0) return 0
  const m = (await el.innerText()).match(/已选\s*(\d+)/)
  return m ? Number(m[1]) : -1
}

let server = null
let browser = null
let page = null
try {
  // ── 起后端（数据副本 + 内嵌前端；两源都指向 discard 端口，绝不碰外网）──
  killStale() // 先杀上一轮残留：见 killStale 的注释
  execSync(`rm -rf ${DATA} && cp -a ${REPO}/data ${DATA}`, { shell: '/bin/bash' })
  clearSettingsRows()
  dropKmodAndTargetIndex()
  execSync(`rm -f ${LOG}`)
  const out = openSync(LOG, 'a')
  const env = {
    ...process.env,
    WRT_LISTEN: `127.0.0.1:${PORT}`,
    WRT_DATA_DIR: DATA,
    IWRT_DOWNLOAD_BASE: 'http://127.0.0.1:9',
    OWRT_DOWNLOAD_BASE: 'http://127.0.0.1:9',
    IWRT_COMMON_PACKAGES: IWRT_ENV_LIST,
    OWRT_COMMON_PACKAGES: OWRT_LIST,
    RUST_LOG: 'info',
  }
  delete env.TMPDIR
  server = spawn(process.env.WRT_SERVER_CMD ?? './target/debug/wrt-web-builder', {
    cwd: REPO,
    detached: true,
    stdio: ['ignore', out, out],
    env,
  })
  server.unref()
  await waitHealth(60_000)
  // 起不来就别往下跑：salvo 的 bind 失败只写在日志里（进程直接 panic 退出），
  // 不检查的话走查会对着**上一轮残留**的端口一路断言，全绿但测的是上一次的数据副本。
  await sleep(800)
  if (server.exitCode !== null) {
    throw new Error(`后端启动后立即退出（exit ${server.exitCode}），日志尾部：${execSync(`tail -5 ${LOG}`, { encoding: 'utf8' })}`)
  }

  // ══ 0. 旧库升级 + 三态起点（从没设过 → 用 .env）═══════════════════════
  const ver = firstNum(await sqliteQuery('pragma user_version'))
  const feedRows = firstNum(
    sqliteQuery("select count(*) from meta_packages where source='immortalwrt' and version='25.12.2' and scope='feed'"),
  )
  ok &= ver === 11
    ? log(`老副本库 → 服务起来后 user_version=${ver}（迁移 008/009/010/011 都跑过）`)
    : fail(`user_version=${ver}，应为后端的 SCHEMA_VERSION=11（改了 schema 记得同步这条钉子）`)
  ok &= feedRows === 10045
    ? log(`旧库升级后 feed 包索引行数没丢：${feedRows}`)
    : fail(`feed 行数变成 ${feedRows}（应为 10045）`)

  const seeded = await putSettings({ auto_refresh: false })
  if (seeded.status !== 200) throw new Error(`播种失败 ${seeded.status}: ${JSON.stringify(seeded.body)}`)
  const g0 = await apiFetch('/api/settings')
  const cp0 = g0.body?.common_packages
  ok &= cp0?.immortalwrt?.value === IWRT_SORTED && cp0?.immortalwrt?.from === 'env' && cp0.immortalwrt.count === 5
    ? log(`没设过清单 → 取 .env 且已归一化：${cp0?.immortalwrt?.value}`)
    : fail(`common_packages 不对：${JSON.stringify(cp0)}`)
  ok &= cp0?.openwrt?.value === OWRT_SORTED && cp0?.openwrt?.env_key === 'OWRT_COMMON_PACKAGES'
    ? log('OpenWrt 那份取 OWRT_COMMON_PACKAGES，两个 env 键各自独立')
    : fail(`openwrt 清单不对：${JSON.stringify(cp0?.openwrt)}`)

  // 非法名字：按字段点名，且不落库（决策 13）
  const badPut = await putSettings({ iwrt_common_packages: 'curl -dnsmasq a/b' })
  // 错误体形状：{error:{code:'invalid_request', detail:{errors:[{field,code,message}]}}}
  const fieldErrs = badPut.body?.error?.detail?.errors ?? []
  ok &= badPut.status === 400 && fieldErrs.some((e) => e.field === 'iwrt_common_packages' && e.message.includes('-dnsmasq'))
    ? log(`以 - 开头的名字被按字段拒绝（400 + 点名 -dnsmasq），清单没被写坏`)
    : fail(`非法名字没拦住：${badPut.status} ${JSON.stringify(badPut.body)}`)
  const g0b = await apiFetch('/api/settings')
  ok &= g0b.body?.common_packages?.immortalwrt?.value === IWRT_SORTED
    ? log('被拒的那次 PUT 没有改动清单（还是 .env 那份）')
    : fail(`PUT 失败却改了清单：${g0b.body?.common_packages?.immortalwrt?.value}`)

  if (process.env.E2E_NO_BROWSER) {
    console.log('（E2E_NO_BROWSER=1：只跑 API 段，浏览器部分跳过）')
    process.exit(ok ? 0 : 1)
  }

  const routed = await openPage({})
  ;({ browser, page, problems } = routed)

  // ══ 1. 机型没定位 → 常用包区不渲染 ═══════════════════════════════════
  await page.goto(BASE, { waitUntil: 'networkidle' })
  ok &= (await page.getByTestId('common-packages').count()) === 0
    ? log('机型没定位：常用包区不渲染（判不了就不显示，避免一片假红）')
    : fail('机型未定位却渲染了常用包区')

  // ══ 2b. kmods / 机型专属索引抓取失败 → 不置灰，那一类标「未校验」 ══════
  // （2a 的 feed 未就绪用 page.route 桩出来，见下面第 2 段）
  await selectCombo(page, { version: '25.12.2', target: 'ath79', subtarget: 'generic', device: '8dev_carambola2' })
  await page.getByTestId('common-packages').waitFor({ timeout: 20_000 })
  await page.getByTestId('common-chip-curl').waitFor({ timeout: 30_000 })
  ok &= (await page.getByTestId('common-packages-blocked').count()) === 0
    ? log('feed 索引就绪、只缺 kmods/targets：整块**没有**置灰')
    : fail('只缺两类索引却把整块置灰了')
  ok &= (await page.getByTestId('common-packages-partial').count()) === 1
    ? log('缺哪类索引写在提示里（未就绪的：target、kmods）')
    : fail('缺索引的提示没出现')
  const kmod = await chipState(page, 'kmod-nft-fullcone')
  ok &= kmod?.state === 'unverified' && kmod?.badge === '未校验'
    ? log('kmod 包标「未校验」（内核模块索引抓不到 ≠ 这个包不存在）')
    : fail(`kmod chip 状态不对：${JSON.stringify(kmod)}`)
  const fac = await chipState(page, 'luci')
  ok &= fac?.state === 'factory' && fac?.badge === '已在出厂'
    ? log('ath79 出厂清单里有 luci → 标「已在出厂」')
    : fail(`luci 状态不对：${JSON.stringify(fac)}`)
  const gone = await chipState(page, 'nonexistent-e2e15-pkg')
  ok &= gone?.state === 'not_in_index' && gone?.badge === '索引没有'
    ? log('三类索引都查不到的名字标「索引没有」（feed 是 ok 的，所以这个判定站得住）')
    : fail(`不存在的包状态不对：${JSON.stringify(gone)}`)
  const stats = await page.getByTestId('common-packages-note').innerText()
  ok &= stats.includes('清单 5') && stats.includes('已在出厂 1') && stats.includes('未校验 1') && stats.includes('索引没有 1')
    ? log(`统计行分得开：${stats.split('\n').find((l) => l.startsWith('清单')) ?? ''}`)
    : fail(`统计不对：${stats}`)
  await shot(page, '15-common-packages.png')

  // ══ 3. 点一个加一个 / 幂等 / 出厂只提示 ══════════════════════════════
  const before = await selectedCount(page)
  await page.getByTestId('common-chip-curl').click()
  await page.getByTestId('pkg-chip-curl').waitFor({ timeout: 5_000 })
  const afterOne = await selectedCount(page)
  const curlChip = await chipState(page, 'curl')
  ok &= afterOne === before + 1 && curlChip?.selected === 'true'
    ? log(`点一个 chip → 已选 ${before}→${afterOne}，chip 变已选态`)
    : fail(`加包没生效：已选 ${before}→${afterOne}，chip=${JSON.stringify(curlChip)}`)
  await page.getByTestId('common-chip-curl').click()
  ok &= (await selectedCount(page)) === afterOne
    ? log('再点同一个 chip：已选数不变（不重复加、也不反选）')
    : fail(`再点同一个 chip 改变了已选数：${await selectedCount(page)}`)
  await page.getByTestId('common-chip-luci').click()
  const note = await page.getByTestId('common-packages-last-action').innerText()
  ok &= (await selectedCount(page)) === afterOne && note.includes('固件里本来就有')
    ? log('点「已在出厂」的 chip：只出提示不加包')
    : fail(`出厂 chip 的行为不对：已选=${await selectedCount(page)} note=${note}`)
  await page.getByTestId('common-chip-kmod-nft-fullcone').click()
  const afterKmod = await selectedCount(page)
  ok &= (await page.getByTestId('pkg-chip-kmod-nft-fullcone').count()) === 1 && afterKmod === afterOne + 1
    ? log(`「未校验」的 kmod 仍然可以加（判不了不等于不能加），已选到 ${afterKmod}`)
    : fail(`未校验的 kmod 加不进去：已选=${afterKmod}`)

  // ══ 4. 已选列表删掉 → chip 恢复未选中 ════════════════════════════════
  await page.getByTestId('pkg-remove-curl').click()
  ok &= (await chipState(page, 'curl'))?.selected === 'false' && (await selectedCount(page)) === afterKmod - 1
    ? log('已选列表里删掉 curl：chip 回到未选中')
    : fail(`删除后 chip 状态：${JSON.stringify(await chipState(page, 'curl'))}`)

  // ══ 4b. 折叠 / 展开：默认展开；收起后 chip 与说明段不渲染，只留一行统计摘要 + 刷新状态；
  //         折叠状态按源记在 localStorage，reload 后仍是折叠（取数不受折叠影响，所以展开后 chip 立刻在）══
  await page.getByTestId('common-packages-toggle').click() // 收起
  ok &= (await page.getByTestId('common-chip-curl').count()) === 0
    ? log('点标题收起：整份 chip 云与说明段不再渲染')
    : fail('收起后 chip 仍在 DOM 里')
  const collapsedSummary = await page.getByTestId('common-packages-summary').innerText()
  ok &= collapsedSummary.includes('清单 5') && (await page.getByTestId('common-packages-refresh').isEnabled())
    ? log(`折叠态仍留一行统计摘要 + 可点的「刷新状态」：${collapsedSummary}`)
    : fail(`折叠态摘要/刷新不对：摘要=${collapsedSummary}`)
  await page.reload({ waitUntil: 'networkidle' })
  await page.getByTestId('common-packages-toggle').waitFor({ timeout: 20_000 })
  ok &= (await page.getByTestId('common-chip-curl').count()) === 0 && (await page.getByTestId('common-packages-summary').count()) === 1
    ? log('刷新页面：仍是折叠（折叠状态按下载源记在 localStorage），且没先展开再收起的闪烁')
    : fail('刷新后没保持折叠状态')
  await page.getByTestId('common-packages-toggle').click() // 展开
  await page.getByTestId('common-chip-curl').waitFor({ timeout: 10_000 })
  ok &&= log('再点标题展开：chip 云回来（折叠没影响取数，展开即见）')

  // ══ 2a. feed 索引没就绪 → 整块置灰（桩 common-state）════════════════
  await page.route('**/api/packages/common-state*', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        source: 'immortalwrt',
        version: '25.12.2',
        target: 'ath79',
        subtarget: 'generic',
        profile: '8dev_carambola2',
        list: { value: IWRT_SORTED, count: 5, empty: false },
        index: { feed: { status: 'missing', count: 0 }, target: { status: 'missing', count: 0 }, kmods: { status: 'missing', count: 0, dir: null } },
        arch_error: null,
        factory_basis: 'default_packages',
        factory_count: 59,
        items: [{ name: 'curl', state: 'unverified' }, { name: 'kmod-nft-fullcone', state: 'unverified' }],
      }),
    }),
  )
  await page.getByTestId('common-packages-refresh').click()
  await page.getByTestId('common-packages-blocked').waitFor({ timeout: 5_000 })
  const cnt = await selectedCount(page)
  await page.getByTestId('common-chip-curl').click()
  const blockedNote = await page.getByTestId('common-packages-last-action').innerText()
  ok &= (await selectedCount(page)) === cnt && blockedNote.includes('包索引还没建好')
    ? log('feed 索引没就绪：整块不能点，点它只说明"索引还没建好"')
    : fail(`置灰没生效：已选 ${cnt}→${await selectedCount(page)} note=${blockedNote}`)
  await page.unroute('**/api/packages/common-state*')
  await page.getByTestId('common-packages-refresh').click()
  await page.getByTestId('common-chip-curl').waitFor({ timeout: 10_000 })

  // ══ 5. 设置页改清单 → 构建页用新清单，且显示排好序的值 ═══════════════
  await page.getByTestId('settings-open').click()
  await page.getByTestId('settings-common-iwrt').waitFor({ timeout: 10_000 })
  const shown = await page.getByTestId('settings-common-iwrt').inputValue()
  ok &= shown === IWRT_SORTED
    ? log(`设置页里就是规范顺序：${shown}`)
    : fail(`设置页显示的不是排好序的值：${shown}`)
  const fromBadge = await page.getByTestId('settings-common-iwrt-from').innerText()
  ok &= fromBadge.includes('IWRT_COMMON_PACKAGES')
    ? log(`来源徽章说清了三态，还点明了 env 键：${fromBadge}`)
    : fail(`来源徽章不对：${fromBadge}`)
  // 输入乱序 + 重复 + 大写：保存后必须变成 sorted 值（去重、小写、按层排序）
  await page.getByTestId('settings-common-iwrt').fill('wpad-openssl ZSH zsh curl')
  await page.getByTestId('settings-save').click()
  await page.getByTestId('settings-save-ok').waitFor({ timeout: 5_000 })
  const g5 = await apiFetch('/api/settings')
  ok &= g5.body?.common_packages?.immortalwrt?.value === 'curl wpad-openssl zsh'
    ? log(`保存后落库的是排好序的值：${g5.body?.common_packages?.immortalwrt?.value}`)
    : fail(`落库值不对：${g5.body?.common_packages?.immortalwrt?.value}`)
  ok &= g5.body?.common_packages?.immortalwrt?.from === 'db' && g5.body?.common_packages?.openwrt?.value === OWRT_SORTED
    ? log('ImmortalWrt 变"已自定义"，OpenWrt 那份没被动（两页清单互不串）')
    : fail(JSON.stringify(g5.body?.common_packages))

  await page.getByTestId('settings-back').click()
  await page.getByTestId('common-chip-zsh').waitFor({ timeout: 20_000 })
  const order = await page.$$eval('[data-testid^="common-chip-"]', (els) => els.map((e) => e.getAttribute('data-testid')))
  ok &= order.join(',') === 'common-chip-curl,common-chip-wpad-openssl,common-chip-zsh'
    ? log(`构建页按这个顺序排：${order.map((t) => t.replace('common-chip-', '')).join(' → ')}`)
    : fail(`构建页 chip 顺序不对：${order.join(',')}`)
  ok &= (await page.getByTestId('common-chip-luci-app-vlmcsd').count()) === 0
    ? log('OpenWrt 清单里的 luci-app-vlmcsd 没串到 ImmortalWrt 的常用包区')
    : fail('两页清单串了')

  // ══ 6. 清空 → 「清单为空」；恢复默认 → 填回 .env 那份 ════════════════
  await page.getByTestId('settings-open').click()
  await page.getByTestId('settings-common-iwrt').fill('')
  await page.getByTestId('settings-save').click()
  await page.getByTestId('settings-save-ok').waitFor({ timeout: 5_000 })
  const g6 = await apiFetch('/api/settings')
  const clearedRow = await sqliteQuery('select iwrt_common_packages is null, iwrt_common_packages from settings where id=1')
  ok &= g6.body?.common_packages?.immortalwrt?.value === '' && g6.body?.common_packages?.immortalwrt?.cleared === true
    ? log('清空保存 → 后端说 cleared=true（不是"用的是 .env 默认"）')
    : fail(`清空后的三态不对：${JSON.stringify(g6.body?.common_packages?.immortalwrt)}`)
  ok &= clearedRow.includes('(0,') && clearedRow.includes("''")
    ? log(`库里存的是空串而不是 NULL：${clearedRow}`)
    : fail(`库里存错了：${clearedRow}`)
  await page.getByTestId('settings-common-iwrt-from').waitFor()
  ok &= (await page.getByTestId('settings-common-iwrt-from').innerText()).includes('已清空')
    ? log('来源徽章变成「已清空」（这才叫分清了三态）')
    : fail(`清空后徽章不对：${await page.getByTestId('settings-common-iwrt-from').innerText()}`)

  await page.getByTestId('settings-common-iwrt-restore').click()
  await page.getByTestId('settings-common-iwrt-restore-pending').waitFor({ timeout: 3_000 })
  const restoredVal = await page.getByTestId('settings-common-iwrt').inputValue()
  ok &= restoredVal === IWRT_SORTED
    ? log(`「恢复默认」把 .env 那份填回表单（没自动保存，还得点保存）`)
    : fail(`恢复默认填的值不对：${restoredVal}`)
  const g6b = await apiFetch('/api/settings')
  ok &= g6b.body?.common_packages?.immortalwrt?.value === ''
    ? log('此时库里还是空的（点恢复默认不等于保存）')
    : fail(`恢复默认居然直接落库了：${g6b.body?.common_packages?.immortalwrt?.value}`)
  await page.getByTestId('settings-save').click()
  await page.getByTestId('settings-save-ok').waitFor({ timeout: 5_000 })
  const g6c = await apiFetch('/api/settings')
  const restoredRow = await sqliteQuery('select iwrt_common_packages is null from settings where id=1')
  ok &= g6c.body?.common_packages?.immortalwrt?.value === IWRT_SORTED && g6c.body?.common_packages?.immortalwrt?.from === 'env' && restoredRow.includes('(1,')
    ? log(`保存「恢复默认」→ 库里回到 NULL、生效值回到 .env 那份：${g6c.body?.common_packages?.immortalwrt?.value}`)
    : fail(`恢复默认落库不对：${JSON.stringify(g6c.body?.common_packages?.immortalwrt)} 库=${restoredRow}`)
  await shot(page, '15-settings-restored.png')

  // 构建页：清空时显示"清单为空"，恢复后又能点
  await page.getByTestId('settings-back').click()
  await page.getByTestId('common-packages').waitFor({ timeout: 10_000 })
  await page.getByTestId('common-chip-curl').waitFor({ timeout: 10_000 })
  ok &= (await page.getByTestId('common-chip-curl').count()) === 1
    ? log('恢复默认后构建页又能看到常用包 chip')
    : fail('恢复默认后构建页没有 chip')

  ok &= report('15 常用包', problems)
} catch (err) {
  ok &&= fail(`走查中断：${err?.message ?? err}`)
  if (page) await shot(page, '15-abort.png').catch(() => {})
} finally {
  if (browser) await browser.close().catch(() => {})
  killStale()
}
process.exit(ok ? 0 : 1)
