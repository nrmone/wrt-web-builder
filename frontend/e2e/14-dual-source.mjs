/**
 * 「双源」这一层的浏览器端到端：**不跑真构建**（对端换成哑 TCP，只造一个 running 窗口）。
 *
 * 跑法（自带后端与数据副本，端口默认 8078）：
 *   IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/14-dual-source.mjs
 *
 * 要验的七件事（都在 UI 上做，落库/接口结果用 API 复核）：
 * 1. 默认视图是 ImmortalWrt 构建页，页头有两个源的按钮 + 一个设置按钮；health 徽章的 title 把两个源
 *    当前生效的基址与来源（.env / 内置默认）都写出来；
 * 2. 老草稿（iwrt.draft.v1）只搬一次，且只搬给 ImmortalWrt 页：搬完老键消失；
 * 3. 草稿按源分开：切到 OpenWrt 页看不到那份表单，两页各填各的、互不覆盖；
 * 4. 视图能深链：#tab=openwrt 直接进 OpenWrt 页；#tab=写错了不会白屏，落回默认页；
 * 5. ?build= 深链按源收口：落到另一页时那一页当这个参数不存在（空态、不报错、URL 原样保留），
 *    切回原页自动接回；404 深链的三句"读不到"文案保持现状（不被收口顺手静默）；
 * 6. 构建历史按源分开 + 跨页提示：本页那条不会显示在另一页的历史里，而另一页的 running
 *    会以徽章形式出现在这一页头上 —— 反过来，本页在跑的那条不能被显示成"另一页在跑"。
 * 7. 「清除历史」只清本页：确认框里的数字与磁盘重算一致、工具链缓存默认不勾、
 *    取消一个字节不动、清完另一页的历史与缓存一条不动，且本页在跑时按钮是禁用的。
 *
 * 为什么单独一条脚本：02～13 都是"某一页/某一块功能"的走查，而这几件事全是**跨页**的
 * （同一个浏览器会话里两页之间会不会串）。不这样做的后果：改动 App.tsx / BuildPage / draft.ts
 * 时没人拦住"切页把另一页的表单、历史、运行状态带过来"这类错误 —— 这类错误在单页走查里看不出来。
 */
import { execSync, spawn } from 'node:child_process'
import { lstatSync, openSync, readdirSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as sleep } from 'node:timers/promises'
import net from 'node:net'

import { openPage, report, shot } from './helpers.mjs'

// 仓库根从脚本自身位置往上推（同 13-settings.mjs），IWRT_REPO 仍可覆盖：
// 写死的旧目录名改名后就没了，`cp -a ${REPO}/data` 直接抛异常。
const here = dirname(fileURLToPath(import.meta.url))
const REPO = process.env.IWRT_REPO ?? resolve(here, '../..')
const PORT = process.env.E2E14_PORT ?? '8078'
const BASE = process.env.E2E_BASE ?? `http://127.0.0.1:${PORT}`
const API = BASE
const DATA = '/tmp/iwrt-e2e14'
const LOG = '/tmp/iwrt-server-e2e14.log'
const DUMB_PORT = 2298
const LEGACY_KEY = 'iwrt.draft.v1'
const KEY_IWRT = 'wrt.draft.immortalwrt.v1'
const KEY_OWRT = 'wrt.draft.openwrt.v1'
/** 第 5b 段种进数据副本的那条 OpenWrt 历史（清完 ImmortalWrt 后它必须还在） */
const SEED_OW_BUILD = 'b20260101-000000-e2e140'
/**
 * 第 5 段 404 断言故意请求的不存在 id。它 shape 像构建 id（能过前端的形状过滤），
 * 但库里没有 —— 收口那次校验、产物区、回放区会各拉一次详情（3 次 404），
 * 回放区还会连一次日志流（1 次 404）。这 4 条都是"404 保持现状"这条断言
 * 要钉的界面，属于预期失败：只登记这一个 id，别的非预期 4xx 照旧报出来。
 */
const DEAD_BUILD = 'b0000000-000000-deadbe'

let ok = true

/**
 * 与后端 `dir_usage` 同口径：只数**文件**，不含目录自身占的那点空间。
 * 为什么要在脚本里重算一遍：确认框里的数字是用户点「确认清除」前唯一的依据，
 * 而它由后端遍历磁盘算出。前端照着显示、脚本照着前端断言，等于自己验自己 ——
 * 后端数错了（漏了子目录、把符号链接算重）这里看不出来。
 */
function fileUsage(p) {
  let files = 0
  let bytes = 0
  let ents
  try {
    ents = readdirSync(p, { withFileTypes: true })
  } catch {
    return null
  }
  for (const e of ents) {
    const fp = join(p, e.name)
    if (e.isDirectory()) {
      const u = fileUsage(fp)
      files += u.files
      bytes += u.bytes
    } else {
      files += 1
      // `lstat` 不是笔误：ImageBuilder 解压出来的树里有**断掉的符号链接**
      // （实测 `…/root.orig-ath79/etc/TZ` 指向一个不存在的目标）。用 `stat` 会跟着链接走
      // 然后 ENOENT 抛出来，整条走查挂在这里。后端 `dir_usage` 用的是 `entry.metadata()`
      // （不跟随链接），把链接本身当一个小文件数进去 —— 这里必须同口径。
      bytes += lstatSync(fp).size
    }
  }
  return { files, bytes }
}

/** 与后端 `ib_usage` 同口径：`du -sb` = 所有条目（**含目录自身**）的表观大小之和 */
function duSb(p) {
  let total = lstatSync(p).size
  let ents
  try {
    ents = readdirSync(p, { withFileTypes: true })
  } catch {
    return 0
  }
  for (const e of ents) {
    const fp = join(p, e.name)
    // 同理用 `lstat`：`du` 默认不跟随符号链接，只数链接本身那几个字节
    total += e.isDirectory() ? duSb(fp) : lstatSync(fp).size
  }
  return total
}

const log = (m) => { console.log(`  ✓ ${m}`); return true }
const fail = (m) => { console.log(`  ✗ ${m}`); return false }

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

// 一份"像用户填过一半"的老草稿：sane() 要求有 pppoe 对象，口令字段故意填了值
// —— 迁移后也不该被存回新键（草稿不存口令是后端 + 前端共同的约定）
const legacyDraft = JSON.stringify({
  spec: {
    version: '', target: '', subtarget: '', profile_key: '',
    packages: [], thirdparty: [],
    pppoe: { enabled: false, username: '', password: 'legacy-pppoe-pw' },
    lan_ip: '192.168.7.7', hostname: 'legacy-host', root_password: 'legacy-root-pw', ipv6: true,
  },
  saved_at: Math.floor(Date.now() / 1000),
})

let server = null
let dumb = null
let browser = null
let page = null
let problems = { console: [], requests: [] }

try {
  // ── 起后端：仓库 data/ 的副本（绝不碰真数据），auto_refresh 播种成关 ──
  execSync(`rm -rf ${DATA} && cp -a ${REPO}/data ${DATA}`, { shell: '/bin/bash' })
  execSync(`uv run python -c "
import sqlite3,os
p='${DATA}/app.db'
if os.path.exists(p):
    c=sqlite3.connect(p)
    if [r[0] for r in c.execute(\\"select name from sqlite_master where type='table' and name='settings'\\")]:
        c.execute('delete from settings'); c.commit()
"`, { shell: '/bin/bash' })
  // 种一条 **OpenWrt** 的历史：真实数据里只有 ImmortalWrt 的构建（108 条），
  // 而第 5b 段要验的恰恰是"清了 ImmortalWrt，OpenWrt 那条还在"。
  // 不种的话那个断言会因为"另一页本来就是空的"而假通过 —— 最危险的一种通过。
  execSync(`uv run python -c "
import sqlite3,time
c=sqlite3.connect('${DATA}/app.db')
c.execute('delete from builds where id=?', ('${SEED_OW_BUILD}',))
c.execute(\\"insert into builds (id, source, created_at, status, version, target, subtarget, profile_key, spec_json, artifacts_kept) values (?, 'openwrt', ?, 'succeeded', '24.10.7', 'ath79', 'generic', '8dev_carambola2', '{}', 0)\\", ('${SEED_OW_BUILD}', int(time.time())))
c.commit()
"`, { shell: '/bin/bash' })
  execSync(`rm -f ${LOG}`)
  const out = openSync(LOG, 'a')
  server = spawn(process.env.IWRT_SERVER_CMD ?? './target/debug/wrt-web-builder', {
    cwd: REPO, detached: true, stdio: ['ignore', out, out],
    env: { ...process.env, IWRT_LISTEN: `127.0.0.1:${PORT}`, IWRT_DATA_DIR: DATA, RUST_LOG: 'info' },
  })
  server.unref()
  await waitHealth(60_000)

  // 哑 TCP：接受连接却一个字都不发 → ssh 模式构建卡在握手 → 造一个可观察的 running 窗口
  dumb = net.createServer(() => {})
  await new Promise((res) => dumb.listen(DUMB_PORT, '127.0.0.1', res))
  const seed = await apiFetch('/api/settings', {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      auto_refresh: false, builder_mode: 'ssh',
      ssh_host: '127.0.0.1', ssh_port: DUMB_PORT, ssh_user: 'e2e14', ssh_password: 'e2e14-pw',
      ssh_connect_timeout_secs: 60,
    }),
  })
  if (seed.status !== 200) throw new Error(`播种设置失败 ${seed.status}: ${JSON.stringify(seed.body)}`)

  ;({ browser, page, problems } = await openPage({ expectedFailures: [new RegExp(`/api/builds/${DEAD_BUILD}`)] }))

  // ══ 1. 默认视图 = ImmortalWrt 构建页；页头把两个源都交代清楚 ══════════
  await page.goto(BASE, { waitUntil: 'networkidle' })
  await page.getByTestId('version-chip').first().waitFor({ timeout: 10_000 })
  const subtitle = await page.locator('header span').first().innerText()
  ok &= (await page.getByTestId('tab-immortalwrt').count()) === 1
    && (await page.getByTestId('tab-openwrt').count()) === 1
    && (await page.getByTestId('settings-open').count()) === 1
    ? log('页头三个入口：ImmortalWrt 构建 / OpenWrt 构建 / 设置')
    : fail('页头入口不全')
  ok &= subtitle.includes('中文社区发行版')
    ? log(`副标题点明这一页是哪个源：${subtitle.slice(0, 40)}…`)
    : fail(`副标题没说明当前源：${subtitle}`)
  const title = (await page.locator('header [title]').last().getAttribute('title')) ?? ''
  ok &= title.includes('downloads.immortalwrt.org') && title.includes('downloads.openwrt.org')
    && title.includes('内置默认')
    ? log(`health 徽章 title 列出两个源生效地址与来源：${title.replace(/\n/g, ' ｜ ')}`)
    : fail(`health 徽章 title 不对：${title}`)

  // ══ 2. 老草稿只搬一次，且只搬给 ImmortalWrt 页 ══════════════════════
  await page.evaluate(([k, v]) => localStorage.setItem(k, v), [LEGACY_KEY, legacyDraft])
  await page.reload({ waitUntil: 'networkidle' })
  await page.getByTestId('net-lan-ip').waitFor({ timeout: 10_000 })
  const migrated = await page.evaluate((keys) => ({
    lan: document.querySelector('[data-testid="net-lan-ip"]')?.value ?? null,
    host: document.querySelector('[data-testid="net-hostname"]')?.value ?? null,
    pw: document.querySelector('[data-testid="net-pppoe-password"]')?.value ?? null,
    legacy: localStorage.getItem(keys[0]),
    fresh: localStorage.getItem(keys[1]),
    other: localStorage.getItem(keys[2]),
  }), [LEGACY_KEY, KEY_IWRT, KEY_OWRT])
  ok &= migrated.lan === '192.168.7.7' && migrated.host === 'legacy-host'
    ? log('老草稿被读到 ImmortalWrt 页（LAN 192.168.7.7 / 主机名 legacy-host）')
    : fail(`老草稿没搬过来：${JSON.stringify(migrated).slice(0, 200)}`)
  ok &= migrated.legacy === null && migrated.fresh?.includes('legacy-host')
    ? log('搬完后老键 iwrt.draft.v1 已删除，新键 wrt.draft.immortalwrt.v1 有了内容（只搬一次）')
    : fail(`老键/新键状态不对：legacy=${String(migrated.legacy).slice(0, 40)} fresh=${String(migrated.fresh).slice(0, 60)}`)
  ok &= migrated.other === null
    ? log('OpenWrt 页没有拿到这份草稿（老版本只能构建 ImmortalWrt，搬给两边会出现"我从没填过的机型"）')
    : fail(`老草稿被同时搬给 OpenWrt 页了：${String(migrated.other).slice(0, 80)}`)
  // 口令只看"写进 localStorage 的原文里有没有"：PPPoE 关着时那个输入框不渲染，
  // 按输入框的值断言会因为元素不存在而假失败。
  const freshRaw = migrated.fresh ?? ''
  ok &= !freshRaw.includes('legacy-pppoe-pw') && !freshRaw.includes('legacy-root-pw')
    ? log('迁移没有把老草稿里的口令写进新键（草稿不存口令，迁移这条路也一样）')
    : fail(`迁移把口令带进新草稿了：${freshRaw.slice(0, 160)}`)

  // ══ 3. 两页各填各的：切页不带走，也不互相覆盖 ══════════════════════
  await page.getByTestId('tab-openwrt').click()
  await page.waitForTimeout(900)
  const onOwrt = await page.evaluate((k) => ({
    host: document.querySelector('[data-testid="net-hostname"]')?.value ?? null,
    lan: document.querySelector('[data-testid="net-lan-ip"]')?.value ?? null,
    key: localStorage.getItem(k),
    sub: document.querySelector('header span')?.innerText ?? '',
  }), KEY_OWRT)
  ok &= onOwrt.host === '' && onOwrt.lan === '192.168.1.1' && onOwrt.key === null
    ? log('切到 OpenWrt 页：表单是默认空值，没有那份草稿')
    : fail(`切页把另一页的表单带过来了：${JSON.stringify(onOwrt).slice(0, 200)}`)
  ok &= onOwrt.sub.includes('官方上游')
    ? log('OpenWrt 页副标题跟着换（两页长得一样，只能靠这行说明是谁）')
    : fail(`OpenWrt 页副标题不对：${onOwrt.sub}`)
  await page.getByTestId('net-hostname').fill('openwrt-only')
  await page.waitForTimeout(900) // 草稿是防抖写的
  await page.getByTestId('tab-immortalwrt').click()
  await page.waitForTimeout(900)
  const both = await page.evaluate((keys) => ({
    host: document.querySelector('[data-testid="net-hostname"]')?.value ?? null,
    a: JSON.parse(localStorage.getItem(keys[0]) ?? '{}')?.spec?.hostname ?? null,
    b: JSON.parse(localStorage.getItem(keys[1]) ?? '{}')?.spec?.hostname ?? null,
  }), [KEY_IWRT, KEY_OWRT])
  ok &= both.host === 'legacy-host' && both.a === 'legacy-host' && both.b === 'openwrt-only'
    ? log('两页草稿各自独立：ImmortalWrt=legacy-host、OpenWrt=openwrt-only')
    : fail(`两页草稿串了：${JSON.stringify(both)}`)

  // ══ 4. 视图深链与写错的 tab ═══════════════════════════════════════
  await page.goto(`${BASE}/#tab=openwrt`, { waitUntil: 'networkidle' })
  await page.getByTestId('tab-openwrt').waitFor({ timeout: 10_000 })
  const deep = await page.locator('header span').first().innerText()
  ok &= deep.includes('官方上游')
    ? log('#tab=openwrt 直接进 OpenWrt 页（收藏/刷新都保得住）')
    : fail(`#tab=openwrt 没落到 OpenWrt 页：${deep}`)
  // 这份数据副本只刷新过 ImmortalWrt：OpenWrt 页必须是空的，
  // 不能把 ImmortalWrt 的三条版本显示过来（两边版本号一模一样，看不出来是谁的）。
  await page.getByTestId('versions-empty').waitFor({ timeout: 10_000 })
  ok &= (await page.getByTestId('version-chip').count()) === 0
    ? log('OpenWrt 页没有该源的版本时是空态（没有借用另一页的版本）')
    : fail(`OpenWrt 页显示了另一页的版本：${await page.getByTestId('version-chip').count()} 条`)

  // 脏值兜底看的是**冷启动**：同一文档里只改 hash 不重载，App 会保持当前页
  // （这条行为下面单独验，别把它当成"落回默认页"）。
  await page.goto(`${BASE}/#tab=nope`, { waitUntil: 'networkidle' })
  await page.getByTestId('versions-empty').waitFor({ timeout: 10_000 })
  const same = await page.locator('header span').first().innerText()
  ok &= same.includes('官方上游')
    ? log('hash 里 tab 写错：保持当前页、不白屏也不报错（脏值不当参数用）')
    : fail(`脏 tab 值把页面弄乱了：${same}`)
  await page.goto('about:blank')
  await page.goto(`${BASE}/#tab=nope`, { waitUntil: 'networkidle' })
  await page.getByTestId('version-chip').first().waitFor({ timeout: 10_000 })
  const fallback = await page.locator('header span').first().innerText()
  ok &= fallback.includes('中文社区发行版')
    ? log('冷启动带脏 tab → 落回默认页 ImmortalWrt')
    : fail(`冷启动脏 tab 没落回默认页：${fallback}`)

  // ══ 5. ?build= 深链按源收口：另一页当这个参数不存在，URL 原样保留 ══════
  const hist = await apiFetch('/api/builds?source=immortalwrt&limit=1')
  const iwrtBuild = hist.body?.builds?.[0]?.id
  if (!iwrtBuild) throw new Error('数据副本里没有 ImmortalWrt 的历史构建，深链这条没法验')

  // —— 冷启动：ImmortalWrt 的构建 id 落到 OpenWrt 页 ——
  // 收口规则：这一页只认自己源的构建。挂载后先拿详情接口的 source 字段问一次归属，
  // 回来前产物区/历史区都是空态 —— 不允许别人的内容先闪出来（日志流不等详情）。
  await page.goto(`${BASE}/?build=${iwrtBuild}#tab=openwrt`, { waitUntil: 'networkidle' })
  await page.getByTestId('artifact-empty').waitFor({ timeout: 15_000 })
  await page.waitForTimeout(1200) // 给归属校验与任何"一闪而过"留时间
  const leak = {
    buildId: await page.getByTestId('artifact-build-id').count(),
    watch: await page.getByTestId('history-watch').count(),
    rows: await page.getByTestId('artifact-row').count(),
    cross: await page.getByTestId('artifact-cross-source').count(),
    err: await page.getByTestId('artifact-error').count(),
    notFound: await page.getByTestId('build-not-found').count(),
    notInList: await page.getByTestId('history-not-in-list').count(),
  }
  ok &= leak.buildId === 0 && leak.watch === 0 && leak.rows === 0
    ? log('跨源深链落到 OpenWrt 页：没有构建号、没有日志回放、没有产物行（等同没有 ?build=）')
    : fail(`跨源深链把另一页的构建漏了过来：${JSON.stringify(leak)}`)
  ok &= leak.cross === 0
    ? log('「这条构建属于…」的跨源说明已下线（收口在上游，这条界面不可能再出现）')
    : fail('artifact-cross-source 说明还在渲染 —— 收口没生效')
  ok &= leak.err === 0 && leak.notFound === 0 && leak.notInList === 0
    ? log('跨源的那条也不报"读不到"—— 它存在，只是不属于这一页，界面保持干净空态')
    : fail(`跨源深链在 OpenWrt 页弹了错误：${JSON.stringify(leak)}`)
  ok &= new URL(page.url()).searchParams.get('build') === iwrtBuild
    ? log('?build= 原样保留（收藏的链接不废，切回原页能接回）')
    : fail(`?build= 被动了：${page.url()}`)

  // —— 切回 ImmortalWrt 页：自动接回那条（产物区 + 完整回放） ——
  await page.getByTestId('tab-immortalwrt').click()
  await page.waitForTimeout(1200)
  await page.getByTestId('artifact-build-id').filter({ hasText: iwrtBuild }).waitFor({ timeout: 15_000 })
  ok &= (await page.getByTestId('history-watch').count()) === 1
    ? log('切回 ImmortalWrt 页自动接回：产物区指向它，历史区挂着完整回放')
    : fail('切回原页没接回那条构建')

  // —— 同源冷启动：?build= 落在自己那一页，照常生效（只是多一次归属校验） ——
  await page.goto(`${BASE}/?build=${iwrtBuild}#tab=immortalwrt`, { waitUntil: 'networkidle' })
  await page.getByTestId('artifact-build-id').filter({ hasText: iwrtBuild }).waitFor({ timeout: 15_000 })
  ok &= log('同源冷启动深链照常生效（校验确认 source 一致后才交给产物区/回放）')

  // —— 404 保持现状：三句"读不到"都在（钉住"不存在"不被顺手静默） ——
  // DEAD_BUILD 形状像构建 id 但库里没有：这不是"串页"，两页都该报。
  // 产物区 build_not_found（artifact-error）、历史区"不在最近 N 条里"、回放区"读不到这条构建…"。
  await page.goto(`${BASE}/?build=${DEAD_BUILD}#tab=immortalwrt`, { waitUntil: 'networkidle' })
  await page.getByTestId('artifact-error').waitFor({ timeout: 15_000 })
  await page.getByTestId('history-not-in-list').waitFor({ timeout: 15_000 })
  await page.getByTestId('build-not-found').waitFor({ timeout: 15_000 })
  ok &= log('404 深链的三句"读不到"文案都在（保持现状，没被收口顺手静默）')

  // ══ 5b. 「清除历史」：只清本页 —— 另一页的历史与工具链缓存一条不动 ══
  // 放在提交那条 running 构建**之前**：本源有 queued/running 时按钮是禁用的
  // （那条规则在第 6 段单独验），放到后面就得先把那条构建熬完。
  //
  // 这一段会把 builder_mode 临时切成 local，因为清除要真的去删磁盘上的固件与工具链缓存；
  // 而第 6 段要的恰恰是"卡在 SSH 握手"的构建。两个需求互斥，只能先后切。
  // 不切的后果：ssh 模式对着哑 TCP，后端扫不到构建机残留与工具链缓存，
  // 于是"缓存被清掉了"这条断言永远验不到（而它正是这次改动最容易出事的地方）。
  {
    const toLocal = await apiFetch('/api/settings', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ builder_mode: 'local' }),
    })
    if (toLocal.status !== 200) throw new Error(`切 local 模式失败 ${toLocal.status}: ${JSON.stringify(toLocal.body)}`)

    // —— 先在脚本这边按磁盘算一遍"应该删多少"，再跟后端预览对 ——
    const iwList = await apiFetch('/api/builds?source=immortalwrt&limit=200')
    const iwIds = (iwList.body?.builds ?? []).map((b) => b.id)
    let expFiles = 0
    let expBytes = 0
    let expDirs = 0
    for (const id of iwIds) {
      const u = fileUsage(`${DATA}/builds/${id}`)
      if (u) { expDirs += 1; expFiles += u.files; expBytes += u.bytes }
    }
    const ibRoot = `${DATA}/ib_cache`
    const ibMine = readdirSync(ibRoot).filter((n) => n.startsWith('immortalwrt-'))
    const expIbBytes = ibMine.reduce((s, n) => s + duSb(join(ibRoot, n)), 0)

    const pv = (await apiFetch('/api/builds/clear-preview?source=immortalwrt')).body
    if (!pv) throw new Error('clear-preview 没返回内容')
    ok &= pv.builds === iwIds.length && pv.artifact_files === expFiles && pv.artifact_bytes === expBytes
      ? log(`预览数字与磁盘重算一致：${pv.builds} 条记录 / ${pv.artifact_files} 个产物文件 / ${(pv.artifact_bytes / 1048576).toFixed(1)} MB`)
      : fail(`预览与磁盘对不上：后端 ${pv.builds}/${pv.artifact_files}/${pv.artifact_bytes}，脚本算的 ${iwIds.length}/${expFiles}/${expBytes}`)
    ok &= pv.ib_dirs === ibMine.length && pv.ib_bytes === expIbBytes && !pv.blocked
      ? log(`工具链缓存也按源挑对了：${pv.ib_dirs} 个组合 / ${(pv.ib_bytes / 1073741824).toFixed(2)} GB（另一源的不在里面）`)
      : fail(`工具链缓存数字不对：后端 ${pv.ib_dirs}/${pv.ib_bytes}，磁盘上是 ${ibMine.length}/${expIbBytes}`)

    // —— 打开确认框：数字要摆出来，工具链那个勾默认不勾 ——
    await page.getByTestId('history-clear').click()
    const dlg = page.getByTestId('history-clear-dialog')
    await dlg.waitFor({ timeout: 10_000 })
    await page.getByTestId('history-clear-preview').waitFor({ timeout: 15_000 })
    const dlgText = await page.getByTestId('history-clear-preview').innerText()
    ok &= dlgText.includes(`${pv.builds} 条`) && dlgText.includes(`${expFiles} 个`)
      ? log(`确认框把会删掉的东西摆出来了：${dlgText.replace(/\s+/g, ' ').slice(0, 80)}…`)
      : fail(`确认框里的数字不对：${dlgText.replace(/\s+/g, ' ').slice(0, 160)}`)
    ok &= (await page.getByTestId('history-clear-ib').isChecked()) === false
      ? log('工具链缓存那个勾默认不勾（删了下次要重下约 120 MB，得用户显式点头）')
      : fail('工具链缓存默认被勾上了 —— 用户没同意就替他做了重下工具链的决定')
    ok &= (await dlg.innerText()).includes('OpenWrt')
      ? log('确认框写清了"只清这一页，另一页不动"')
      : fail('确认框没说清边界')

    // —— 取消：一个字节都不许动 ——
    await page.getByTestId('history-clear-cancel').click()
    await page.waitForTimeout(600)
    ok &= (await page.getByTestId('history-clear-dialog').count()) === 0
      ? log('点「算了」对话框关掉')
      : fail('点「算了」对话框没关')
    const afterCancel = await apiFetch('/api/builds?source=immortalwrt&limit=200')
    ok &= (afterCancel.body?.count ?? -1) === iwIds.length && readdirSync(ibRoot).filter((n) => n.startsWith('immortalwrt-')).length === ibMine.length
      ? log('取消之后记录与缓存都还在（取消不是"半清"）')
      : fail(`取消居然删了东西：记录 ${afterCancel.body?.count} / 缓存 ${readdirSync(ibRoot).filter((n) => n.startsWith('immortalwrt-')).length}`)

    // —— 真清：勾上工具链缓存，确认 ——
    await page.getByTestId('history-clear').click()
    await page.getByTestId('history-clear-preview').waitFor({ timeout: 15_000 })
    await page.getByTestId('history-clear-ib').check()
    await page.getByTestId('history-clear-confirm').click()
    await page.getByTestId('history-clear-done').waitFor({ timeout: 30_000 })
    const doneText = await page.getByTestId('history-clear-done').innerText()
    ok &= doneText.includes(`${pv.builds} 条构建记录`)
      ? log(`清完给出结论：${doneText.replace(/\s+/g, ' ').slice(0, 90)}…`)
      : fail(`清完的结论不对：${doneText.replace(/\s+/g, ' ').slice(0, 160)}`)

    // —— 这一页空了 ——
    await page.getByText('还没有构建记录。').waitFor({ timeout: 15_000 })
    const iwAfter = await apiFetch('/api/builds?source=immortalwrt&limit=200')
    ok &= (iwAfter.body?.count ?? -1) === 0
      ? log('ImmortalWrt 这一页的历史空了')
      : fail(`清完还剩 ${iwAfter.body?.count} 条 ImmortalWrt 记录`)
    ok &= new URL(page.url()).searchParams.get('build') === null
      ? log('指向已删构建的 ?build= 被复位了（不复位的话产物区会对着一个查不到的 id 转圈）')
      : fail(`?build= 没复位：${page.url()}`)

    // —— 另一页一条不动 ——
    const owAfter = await apiFetch('/api/builds?source=openwrt&limit=200')
    ok &= (owAfter.body?.count ?? -1) === 1 && owAfter.body?.builds?.[0]?.id === SEED_OW_BUILD
      ? log('OpenWrt 页那条历史还在 —— 清除只动了本页')
      : fail(`OpenWrt 页的历史被动了：${JSON.stringify(owAfter.body?.builds?.map((b) => b.id))}`)
    const ibLeft = readdirSync(ibRoot).filter((n) => n.startsWith('immortalwrt-'))
    ok &= ibLeft.length === 0
      ? log('本源的 ImageBuilder 工具链缓存目录确实从磁盘上消失了')
      : fail(`工具链缓存没清掉，还剩：${ibLeft.join('、')}`)
    await page.getByTestId('tab-openwrt').click()
    await page.waitForTimeout(1200)
    ok &= (await page.locator(`[data-testid="history-row"][data-id="${SEED_OW_BUILD}"]`).count()) === 1
      ? log('切到 OpenWrt 页，那条历史看得见（接口与界面一致）')
      : fail('OpenWrt 页看不到那条历史')

    // 切回 ssh：第 6 段要一条卡在握手上的构建
    const back = await apiFetch('/api/settings', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ builder_mode: 'ssh' }),
    })
    if (back.status !== 200) throw new Error(`切回 ssh 模式失败 ${back.status}: ${JSON.stringify(back.body)}`)
  }

  // ══ 6. 历史按源分开 + 跨页"另一页在跑"徽章 ════════════════════════
  const post = await apiFetch('/api/builds', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      source: 'immortalwrt', version: '24.10.7', target: 'ath79', subtarget: 'generic',
      profile_key: '8dev_carambola2', packages: ['curl'],
    }),
  })
  const buildId = post.body?.id
  if (post.status !== 201 || !buildId) throw new Error(`提交构建失败 ${post.status}: ${JSON.stringify(post.body)}`)
  let st = ''
  for (let i = 0; i < 40 && st !== 'running'; i++) {
    st = (await apiFetch(`/api/builds/${buildId}`)).body?.status ?? ''
    if (st !== 'running') await sleep(1000)
  }
  ok &= st === 'running' ? log(`一条会卡在 SSH 握手的 ImmortalWrt 构建进入 running（${buildId.slice(-6)}）`) : fail(`没等到 running（${st}）`)

  await page.goto(BASE, { waitUntil: 'networkidle' })
  await page.getByTestId('history-row').first().waitFor({ timeout: 15_000 })
  // 本页有 queued/running 时按钮必须禁掉：放行会让那次构建中途发现产物目录被抽走，
  // 报出来的错与真因毫不相干（"找不到文件"），排查的人根本联想不到是有人清了历史。
  ok &= (await page.getByTestId('history-clear').isDisabled())
    ? log('本页有构建在跑时「清除历史」是禁用的')
    : fail('本页正在构建，「清除历史」却还能点')
  const ownRows = await page.locator(`[data-testid="history-row"][data-id="${buildId}"]`).count()
  ok &= ownRows === 1
    ? log('本页（ImmortalWrt）历史里有这条')
    : fail(`本页历史里找不到刚提交的那条：${ownRows}`)
  ok &= (await page.getByTestId('other-source-running').count()) === 0
    ? log('本页在跑的这条没被显示成「另一页正在构建」（队列是全局的，必须按 source 挑）')
    : fail('本页自己的 running 被当成另一页的构建了')

  await page.getByTestId('tab-openwrt').click()
  await page.waitForTimeout(1200)
  const otherRows = await page.locator(`[data-testid="history-row"][data-id="${buildId}"]`).count()
  ok &= otherRows === 0
    ? log('另一页（OpenWrt）的历史里没有这条 —— 历史按源分开')
    : fail(`另一页的历史里出现了这条 ${buildId}`)
  const badge = page.getByTestId('other-source-running')
  await badge.waitFor({ timeout: 30_000 })
  const badgeText = await badge.innerText()
  ok &= badgeText.includes('ImmortalWrt') && badgeText.includes('ath79')
    ? log(`跨页提示把另一页在跑的那条写清楚：${badgeText.replace(/\s+/g, ' ')}`)
    : fail(`跨页徽章不对：${badgeText}`)
  await shot(page, '14-dual-source.png')
} catch (err) {
  // 抛异常必须把 ok 压成 false：不这样做会怎样 —— 脚本半路崩了，
  // 后面那行"全部通过"照样打印，跑的人以为这条走查过了（13 的老写法就吃过这个亏）。
  ok = false
  fail(`脚本异常：${err?.stack ?? err}`)
} finally {
  dumb?.close()
  await browser?.close().catch(() => {})
  execSync('pkill -x wrt-web-builder || true', { shell: '/bin/bash' })
}

const clean = report('14 双源：两个构建页 + 设置页', problems)
console.log(ok && clean ? '\n全部通过' : '\n有问题，见上面的 ✗')
process.exit(ok && clean ? 0 : 1)
