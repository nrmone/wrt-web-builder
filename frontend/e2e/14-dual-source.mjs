/**
 * 「双源」这一层的浏览器端到端：**不跑真构建**（对端换成哑 TCP，只造一个 running 窗口）。
 *
 * 跑法（自带后端与数据副本，端口默认 8078）：
 *   IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/14-dual-source.mjs
 *
 * 要验的六件事（都在 UI 上做，落库/接口结果用 API 复核）：
 * 1. 默认视图是 ImmortalWrt 构建页，页头有两个源的按钮 + 一个设置按钮；health 徽章的 title 把两个源
 *    当前生效的基址与来源（.env / 内置默认）都写出来；
 * 2. 老草稿（iwrt.draft.v1）只搬一次，且只搬给 ImmortalWrt 页：搬完老键消失；
 * 3. 草稿按源分开：切到 OpenWrt 页看不到那份表单，两页各填各的、互不覆盖；
 * 4. 视图能深链：#tab=openwrt 直接进 OpenWrt 页；#tab=写错了不会白屏，落回默认页；
 * 5. 攒在收藏里的 ?build= 链接落到"另一页"时，产物区要说明这条构建属于哪个源（文件照常能下）；
 * 6. 构建历史按源分开 + 跨页提示：本页那条不会显示在另一页的历史里，而另一页的 running
 *    会以徽章形式出现在这一页头上 —— 反过来，本页在跑的那条不能被显示成"另一页在跑"。
 *
 * 为什么单独一条脚本：02～13 都是"某一页/某一块功能"的走查，而这几件事全是**跨页**的
 * （同一个浏览器会话里两页之间会不会串）。不这样做的后果：改动 App.tsx / BuildPage / draft.ts
 * 时没人拦住"切页把另一页的表单、历史、运行状态带过来"这类错误 —— 这类错误在单页走查里看不出来。
 */
import { execSync, spawn } from 'node:child_process'
import { openSync } from 'node:fs'
import { setTimeout as sleep } from 'node:timers/promises'
import net from 'node:net'

import { openPage, report, shot } from './helpers.mjs'

const REPO = process.env.IWRT_REPO ?? '/workspace/ImmortalWrt-web-builder'
const PORT = process.env.E2E14_PORT ?? '8078'
const BASE = process.env.E2E_BASE ?? `http://127.0.0.1:${PORT}`
const API = BASE
const DATA = '/tmp/iwrt-e2e14'
const LOG = '/tmp/iwrt-server-e2e14.log'
const DUMB_PORT = 2298
const LEGACY_KEY = 'iwrt.draft.v1'
const KEY_IWRT = 'wrt.draft.immortalwrt.v1'
const KEY_OWRT = 'wrt.draft.openwrt.v1'

let ok = true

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

  ;({ browser, page, problems } = await openPage({}))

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

  // ══ 5. ?build= 落到另一页：产物区要说明这条构建属于哪个源 ══════════
  const hist = await apiFetch('/api/builds?source=immortalwrt&limit=1')
  const iwrtBuild = hist.body?.builds?.[0]?.id
  if (!iwrtBuild) throw new Error('数据副本里没有 ImmortalWrt 的历史构建，深链这条没法验')
  await page.goto(`${BASE}/?build=${iwrtBuild}#tab=openwrt`, { waitUntil: 'networkidle' })
  await page.getByTestId('artifact-cross-source').waitFor({ timeout: 15_000 })
  const warn = await page.getByTestId('artifact-cross-source').innerText()
  ok &= warn.includes('ImmortalWrt') && warn.includes('不是本页的 OpenWrt')
    ? log(`跨源深链有说明：${warn.replace(/\s+/g, ' ').slice(0, 90)}…`)
    : fail(`跨源说明不对：${warn.slice(0, 160)}`)
  await page.goto(`${BASE}/?build=${iwrtBuild}#tab=immortalwrt`, { waitUntil: 'networkidle' })
  await page.getByTestId('artifact-build-id').filter({ hasText: iwrtBuild }).waitFor({ timeout: 15_000 })
  ok &= (await page.getByTestId('artifact-cross-source').count()) === 0
    ? log('同源深链不打这条说明（不然每打开一条都告警一次，就成了噪音）')
    : fail('同源的 ?build= 链接也被标成跨源')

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
