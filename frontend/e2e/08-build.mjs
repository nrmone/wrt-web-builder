/**
 * 3.8 提交构建：进度视图 + SSE 日志 + 排队位次 + 断线重连（含两次真机构建）。
 *
 * 跑法（脚本会 kill 并重启后端，所以必须带上后端那套环境变量）：
 *   cd <repo> && IWRT_AUTO_REFRESH=0 IWRT_SSH_HOST=... IWRT_SSH_PORT=... IWRT_SSH_USER=builder \
 *     IWRT_SSH_PASSWORD=... node frontend/e2e/08-build.mjs
 * 脚本只在 spawn 时把这份环境原样交给后端进程，自己不打印、不写盘。
 *
 * 为什么要真跑：进度条、阶段顺序、日志分组、断线重连这几件事，mock 出来的都是"我以为的形状"。
 *
 * 工具链下载从哪来：跑之前把构建机的 /opt/wrtbuilder/ib/ 清空（一次性 rm，不在脚本里），
 * A 用的是空缓存里的 24.10.7，所以必然有真下载。**如果 ib/ 不空，脚本会在"工具链下载有 MB
 * 和百分比"这一步失败** —— 那不是前端坏了，是前提没满足，先清缓存再重跑。
 *
 * 为什么不用 IWRT_IB_MAX_GB=0 逼下载（一开始就是这么干的，翻车两次）：上限 0 意味着每次构建
 * 收尾都把 ib/ 整个删掉，而排队的下一条已经在这份工具链上跑 make 了 —— 于是 make 的抓包报
 * `wget: exited with error 4` / `unexpected end of file`，收尾的 rm 又报 `Directory not empty`。
 * 结论：这个开关只适合"启动时清一次"，不适合带着它连跑几条构建（两个现象都记进 PLAN）。
 *
 * 同理，A 和 B/C 用不同组合：SIGKILL 掉的 make image 会在 ImageBuilder 的 build_dir 里留下
 * 删一半的树，同组合下一条构建会挂在 `rm: cannot remove .../root-ath79/lib/apk/db: Directory not empty`。
 * 三次构建各有一次用途：
 *   A（25.12.2，开局清空 ib 缓存）→ 工具链真的下载，才有 MB/% 可看；跑到 make image 时 kill 后端，验 interrupted + server_restarted + 重连补发。
 *   B（25.12.2，缓存命中，约 1 分钟）→ 成功路径：阶段顺序、口令打码、下载全文。
 *   C（跟 B 同组合，用来产生真实排队）→ "排队第 N 位"不是编的。
 */
import { execSync, spawn } from 'node:child_process'
import { openSync, readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as sleep } from 'node:timers/promises'

import { BASE, focusShot, openPage, pageImport, report, shot, srcQ } from './helpers.mjs'

// 仓库根从脚本自身位置往上推（同 13-settings.mjs），不写死绝对路径：
// 默认值一旦写死，改名后不带 IWRT_REPO 就跑不起来（后端 spawn 的 cwd、data 副本都靠它）。
const here = dirname(fileURLToPath(import.meta.url))
const REPO = process.env.IWRT_REPO ?? resolve(here, '../..')
const SERVER_CMD = process.env.IWRT_SERVER_CMD ?? './target/debug/wrt-web-builder'
const API = process.env.E2E_API ?? 'http://127.0.0.1:8080'
const PW = `E2Esecretpw-$9'x` // 含 $ 和单引号：既验 shell 转义，也验日志打码
const TS = Date.now()
const SERVER_LOG = '/tmp/iwrt-server-e2e08.log'

const ok = { v: true }
const jobs = [] // 需要收尾的构建 id

const { browser, page, problems } = await openPage({ allowSseNoise: true, expectedFailures: [/api\/builds/] })

// 每提交一次就该有一个 POST。多出来的就是真金白银的构建机时间，所以这里数着。
let posts = 0
page.on('request', (r) => {
  if (r.method() === 'POST' && /\/api\/builds(\?|$)/.test(r.url())) posts++
})

try {
  // ---------- 0. 前置：后端活着 + 有重启它所需的凭据 ----------
  if (!process.env.IWRT_SSH_PASSWORD) throw new Error('缺 IWRT_SSH_PASSWORD：脚本要 kill/重启后端，起不来就没法验断线重连')
  await restartServer('开局')
  log('前提：构建机 /opt/wrtbuilder/ib/ 已清空（否则 A 不会有下载进度）')

  // ---------- A. 24.10.7（缓存空的组合）：让工具链真的下载 ----------
  await page.goto(BASE, { waitUntil: 'networkidle' })
  await pick(page, { version: '24.10.7' })
  await fillNetwork(page)

  // 包名规则：`-htop` 不能当成"加 htop"。当前 UI 只能从 Combobox 选包，选不出这种名字，
  // 所以这里直接拿浏览器实际加载的那份 src/lib/packages.ts 跑（而不是在测试里抄一套规则），
  // 确认 code 与文案都对得上后端 spec.rs；卡片/提交按钮上的完整渲染在 10-历史草稿里用草稿注进去验。
  // 注意：/src/** 只有 vite dev 有，对着二进制内嵌的产物拿不到源模块 —— 这一步就跳过并说明，
  // 别让它把整条走查（含后面三条真构建的证据）崩掉。
  if (await pageImport(page, '/src/lib/packages.ts')) {
    const rules = await page.evaluate(async () => {
      const m = await import('/src/lib/packages.ts')
      return { dash: m.packageRuleErrors(['-htop']), space: m.packageRuleErrors(['curl htop']), ok: m.packageRuleErrors(['htop']) }
    })
    ok.v &= rules.dash.some((e) => e.code === 'package_starts_with_dash' && /删掉/.test(e.message))
      ? log(`-htop 命中 package_starts_with_dash，文案讲清了“这是删包不是加包”：${rules.dash[0].message}`)
      : fail(`-htop 的规则不对：${JSON.stringify(rules.dash)}`)
    ok.v &= rules.space.some((e) => e.code === 'package_name_has_space') && rules.ok.length === 0
      ? log('带空格的包名报错、正常包名不报错')
      : fail(`包名规则其他分支不对：${JSON.stringify(rules)}`)
  } else {
    log('（内嵌产物里没有 /src 源模块：前端包名规则只在 vite dev 下比对；后端同一套规则的 400 已在 P2 验过）')
  }

  const summary = await page.getByTestId('build-summary').innerText()
  ok.v &= summary.includes('***') && !summary.includes(PW) ? log('提交前摘要里口令是 ***') : fail(`摘要不对劲：${summary.replace(/\s+/g, ' ').slice(0, 200)}`)

  const buildA = await submitUntilDownloading()

  await expectVisible(page.getByTestId('build-status').filter({ hasText: /排队中|构建中/ }), 'A 进入进度视图')
  ok.v &= (await page.getByTestId('build-summary').isVisible()) ? log('摘要仍在页面上（提交后能对着看提交了什么）') : fail('提交后摘要消失')

  // 工具链下载：MB/百分比。上面已经等到进度条出现才往下走
  const p1 = await progressSnapshot()
  ok.v &= Number.isFinite(p1.pctAttr) && Number.isFinite(p1.total) && p1.total > 0
    ? log(`工具链下载有 MB 和百分比：${p1.text}`)
    : fail(`进度显示不像样：${JSON.stringify(p1)}`)
  await sleep(6000)
  const p2 = await progressSnapshot()
  ok.v &= p2.done > p1.done && p2.pctShown >= p1.pctShown
    ? log(`进度在走：${(p1.done / 1048576).toFixed(1)} → ${(p2.done / 1048576).toFixed(1)} MB，百分比 ${p1.pctShown}% → ${p2.pctShown}%（条宽 data-pct ${p1.pctAttr} → ${p2.pctAttr}）`)
    : fail(`进度没动：${JSON.stringify({ p1, p2 })}`)

  // ---------- kill 后端：验 interrupted + server_restarted + 重连补发 ----------
  // 挑工具链下载中途下手：这一步要跑一两分钟，下手窗口够大；而且 make image 还没起来，
  // 不会把 ImageBuilder 的 build_dir 弄脏（脏过一次就知道：同组合下一条构建会挂在 rm 上）。
  log('在工具链下载中途 kill 后端')
  const pid = serverPid()
  process.kill(pid, 'SIGKILL')
  log(`已 kill 后端 pid=${pid}（这次是故意 kill，用来验断线）`)

  await page.waitForFunction(() => document.querySelector('[data-testid="build-stream"]')?.dataset.state === 'reconnecting', null, { timeout: 60_000 })
  log('页面显示日志断线重连中')

  await restartServer('重连')

  await page.getByTestId('build-status').filter({ hasText: '被中断' }).waitFor({ timeout: 120_000 })
  log('A 状态变成"被中断"')
  const errCode = await page.getByTestId('build-err-code').innerText()
  ok.v &= errCode.includes('server_restarted') ? log(`失败块给出 server_restarted：${errCode}`) : fail(`失败块 code 不是 server_restarted：${errCode}`)
  const errText = await page.getByTestId('build-err-text').innerText()
  ok.v &= errText.length > 10 ? log(`失败详情原样显示（${errText.replace(/\s+/g, ' ').slice(0, 90)}…）`) : fail('失败详情是空的')

  const restartLine = page.locator('[data-testid="log-line"][data-code="server_restarted"]')
  ok.v &= (await restartLine.count()) > 0 ? log(`日志里有 server_restarted 那一行：${(await restartLine.first().innerText()).replace(/\s+/g, ' ').slice(0, 100)}`) : fail('日志里没有 server_restarted 行')

  // 重连补发：页面不能有重复 seq，且必须覆盖库里全部行（这才是"不重复不丢行"）
  await waitForStreamClosed(120_000)
  const rendered = await page.locator('[data-testid="log-line"]').evaluateAll((els) => els.map((e) => Number(e.dataset.seq)))
  const stored = await storedEvents(buildA)
  const missing = stored.map((e) => e.seq).filter((s) => !rendered.includes(s))
  ok.v &= new Set(rendered).size === rendered.length ? log(`重连后没有重复行（页面 ${rendered.length} 行，seq 全唯一）`) : fail(`页面有重复 seq：${dupes(rendered).join(',')}`)
  ok.v &= missing.length === 0 ? log(`库里 ${stored.length} 行页面全都有（补发没丢行）`) : fail(`页面少了 ${missing.length} 行：${missing.slice(0, 10).join(',')}`)
  const gapNote = await page.getByTestId('build-log-gap').innerText().catch(() => '')
  log(gapNote ? `跳号提示（按进度帧占号解释）：${gapNote.slice(0, 90)}` : '本次重连没有出现跳号')

  await focusShot(page, 'build-watch', '08-build-interrupted.png')

  // ---------- B + C. 换回 25.12.2：成功路径 + 真实排队 ----------
  // 换组合不是随手选的：A 被 kill 时 make image 已经跑起来了，那份 ImageBuilder 的 build_dir
  // 是脏的，同一个组合紧接着再构建会挂在 rm 上。换个组合就把这个坑绕开（坑本身记进 PLAN）。
  await pick(page, { version: '25.12.2' })
  await ensureBuilderOk()
  await addPackage(page, 'curl')
  await addPackage(page, 'htop')
  await page.getByTestId('build-submit').click()
  let pair = await submitPair('B')
  await assertQueueBadge(pair.c)

  // 分段跑开关：上半段（冷缓存下载 + kill 重连 + 排队）验完就可以收，
  // 把成功的结论留给下一轮（提交的这两条会在后台自己跑完）。
  if (process.env.E2E08_STOP_AFTER === 'queue') {
    await focusShot(page, 'build-panel', '08-build-queued.png')
    ok.v &= report('08 构建进度（上半：冷缓存 + kill 重连 + 排队）', problems)
    console.log(`B=${pair.b}（成功路径下一轮验）、C=${pair.c}`)
    await browser.close()
    process.exit(ok.v ? 0 : 1)
  }

  // C 在页面上是"当前"的构建，B 的结论直接问后端（页面同时只看一条，这是设计）
  await expectVisible(page.getByTestId('build-status').filter({ hasText: /排队中|构建中/ }), 'C 也在进度视图里')
  await focusShot(page, 'build-panel', '08-build-queued.png')

  // 成功路径重试：构建机在 make image 里还要自己拉一百多个包，这一轮里就遇到过
  // `ERROR: wget: exited with error 4` + `unexpected end of file` → package_install 挂。
  // 那是官方站/中转抖动，跟前端无关，重投一对比把整个验证卡死强（每次都打清楚）。
  let detailB
  let detailC
  for (let attempt = 1; ; attempt++) {
    try {
      detailB = await waitStatus(pair.b, 'succeeded', 900_000)
      detailC = await waitStatus(pair.c, 'succeeded', 900_000)
      break
    } catch (e) {
      if (attempt === 3) throw e
      log(`第 ${attempt} 次成功路径没走通（${String(e.message).replace(/\s+/g, ' ').slice(0, 120)}），等 30s 重投一对`)
      await sleep(30_000)
      await ensureBuilderOk()
      pair = await submitPair(`B${attempt + 1}`)
      await assertQueueBadge(pair.c)
    }
  }
  log(`B 成功 ${pair.b}：用时 ${detailB.summary?.duration_secs} s，ImageBuilder ${detailB.summary?.ib?.reused ? '复用缓存' : '新下载'}`)
  // 先等 C 也跑完再往下验：页面上“当前”的那条是 C，导出全文 / 滚动这些必须对着有日志的构建验
  // （C 还在排队时日志是 0 行，“下载全文”会正确地告诉用户“还没有日志可导出”，根本不会触发下载）
  log(`C 也成功（排队位次是真排队）：用时 ${detailC.summary?.duration_secs} s`)

  // 阶段顺序：库里的 stage 首次出现顺序必须是后端 pipeline 的顺序
  const evsB = await storedEvents(pair.b)
  const order = []
  for (const e of evsB) if (!order.includes(e.stage)) order.push(e.stage)
  const PIPE = ['体检', '工具链', '配置注入', '第三方包', 'make image', '产物', '回传', '清理']
  const idxs = order.map((s) => PIPE.indexOf(s))
  ok.v &= idxs.every((i, k) => i >= 0 && (k === 0 || i >= idxs[k - 1]))
    ? log(`B 的阶段顺序单调且都在进度条里：${order.join(' → ')}`)
    : fail(`阶段顺序超出预期：${order.join(' → ')}`)
  for (const s of order) ok.v &= (await page.getByTestId(`stage-step-${s}`).count()) > 0 ? true : fail(`进度条上没有阶段 ${s}`)
  log(`进度条覆盖了 ${order.length} 个阶段`)

  // 日志行按 stage 分组（页面用 ── 阶段 ── 开新段）
  const headers = await page.locator('[data-testid^="log-stage-"]').allInnerTexts().catch(() => [])
  ok.v &= headers.some((h) => h.includes('make image')) && headers.some((h) => h.includes('产物'))
    ? log(`页面按阶段分组：${headers.map((h) => h.replace(/\s+/g, '')).join(' ')}…共 ${headers.length} 段`)
    : fail(`页面上看不到阶段分组：${JSON.stringify(headers).slice(0, 200)}`)

  // 口令：服务端两份（B/C）+ 页面上看到的所有行，都搜不到明文
  const evsC = await storedEvents(pair.c)
  const allText = [evsB, evsC].map((evs) => evs.map((e) => e.line).join('\n')).join('\n') + (await page.locator('[data-testid="log-line"]').allInnerTexts()).join('\n')
  ok.v &= !allText.includes(PW) ? log(`B/C 的服务端日志与页面日志里都没有口令明文（口令含 $ 和单引号）`) : fail('日志里出现口令明文')
  ok.v &= (await page.getByTestId('build-summary').innerText()).includes('***') ? log('摘要里三处口令仍是 ***') : fail('摘要里看不到打码')

  // 下载全文（导出的是页面当前这条 C）
  const dl = page.waitForEvent('download', { timeout: 60_000 })
  await page.getByTestId('log-download').click()
  const download = await dl
  const path = await download.path()
  if (!path) throw new Error('下载没落盘，拿不到文件内容')
  const logText = readFileSync(path, 'utf8')
  const dlLines = logText.trim().split('\n')
  ok.v &= dlLines.length === evsC.length && dlLines.every((l) => /\[(体检|工具链|配置注入|第三方包|make image|产物|回传|清理)\]/.test(l)) && !logText.includes(PW)
    ? log(`"下载全文"拿到 ${dlLines.length} 行（库里 ${evsC.length}），每行都带阶段，无口令明文：${download.suggestedFilename()}`)
    : fail(`导出的日志不对劲：${dlLines.length} 行 / 库里 ${evsC.length} 行，首行：${dlLines[0]?.slice(0, 120)}`)

  // 自动滚 / 暂停
  await page.getByTestId('log-follow').click()
  const box = page.getByTestId('log-scroll')
  const beforeScroll = await box.evaluate((el) => el.scrollTop)
  await page.getByTestId('log-jump-bottom').click()
  await sleep(500)
  const afterScroll = await box.evaluate((el) => el.scrollTop)
  ok.v &= afterScroll >= beforeScroll ? log('暂停自动滚 + 回到底部可用') : fail(`滚动控制异常：${beforeScroll} → ${afterScroll}`)

  await focusShot(page, 'build-watch', '08-build-done.png')
  const file = await shot(page, '08-build-full.png')
  ok.v &= report('08 构建进度', problems)
  console.log(`截图：${file}`)
} catch (e) {
  console.log(`✗ 脚本异常：${e?.stack ?? e}`)
  ok.v = false
} finally {
  if (jobs.length > 0) console.log(`本次产生的构建：${jobs.join(', ')}`)
  await browser.close()
}

process.exit(ok.v ? 0 : 1)

// ------------------------------------------------------------------ helpers

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  ok.v = false
  return false
}

async function expectVisible(loc, what) {
  try {
    await loc.waitFor({ timeout: 60_000 })
    return log(what)
  } catch {
    return fail(`${what} —— 没等到`)
  }
}

/** 连着提交两条（同页面同配置）：B 用来验成功路径，C 用来把“排队第 N 位”变成真排队 */
/** 点一次提交，顺手确认浏览器只发了一个 POST（连点保护没生效就会在这里露出来） */
/** 点之前先等 DOM 静下来：上一轮 Watch 消失会让按钮位移，Playwright 会把"未稳定"的点击补点一次，
 *  那就是两次真构建。产品侧有 ref 连点锁，但两次相隔 60ms 的点击（第一次已经回了 201）本来就等价于用户连点。 */
async function oneClickSubmit() {
  await sleep(400)
  const before = posts
  await page.getByTestId('build-submit').click()
  await sleep(600) // 等按钮重渲染，别让 Playwright 的"元素未稳定"重放变成两次 POST
  const sent = posts - before
  ok.v &= sent === 1 ? log(`一次点击 = 一个 POST（累计 ${posts} 个）`) : fail(`一次点击发出 ${sent} 个 POST，连点保护没生效`)
}

async function submitPair(tag) {
  await oneClickSubmit()
  const b = await waitBuildId()
  jobs.push(b)
  log(`${tag} 已提交：${b}`)
  await oneClickSubmit()
  const c = await waitBuildId()
  jobs.push(c)
  log(`${tag} 排队用：${c}`)
  return { b, c }
}

/** 排队位次：页面徽章 + 后端队列快照两边对得上才算不是前端编的 */
async function assertQueueBadge(id) {
  await page.getByTestId('build-queue').filter({ hasText: /排队第 \d+ 位/ }).waitFor({ timeout: 60_000 })
  const q = await page.getByTestId('build-queue').innerText()
  ok.v &= /排队第 \d+ 位/.test(q) ? log(`排队位次徽章：${q}`) : fail(`位次徽章不对：${q}`)
  const snap = await (await fetch(`${API}/api/builds?${srcQ('limit=10')}`)).json()
  ok.v &= snap.queue?.running && snap.queue?.queued?.some((x) => x.id === id)
    ? log(`后端队列快照一致：running=${snap.queue.running.id}、排队 ${snap.queue.queued.length} 条（含 ${id.slice(-6)}）`)
    : fail(`队列快照里没有排队那条：${JSON.stringify(snap.queue)}`)
}

/** 提交 B 前先确认构建机体检过得了：下面要等一次真成功构建，外部网络挂一下就白等十几分钟 */
async function ensureBuilderOk() {
  const deadline = Date.now() + 240_000
  while (Date.now() < deadline) {
    const r = await fetch(`${API}/api/env-check?${srcQ()}`).then((x) => x.json()).catch(() => null)
    if (r?.ok) return log('构建机体检通过，可以提交成功路径的构建')
    const bad = (r?.items ?? []).filter((i) => i.status === 'bad' || i.status === 'warn').map((i) => `${i.key}:${(i.detail ?? '').slice(0, 60)}`)
    log(`体检还没过（${bad.join(' | ') || '未知'}），20s 后重检`)
    await sleep(20_000)
  }
  throw new Error('构建机体检 4 分钟内没过，不往队列里塞成功路径的构建')
}

/** 提交 A 并等到工具链真的在下载（才有 MB/% 可验）。
 * 重试不是走过场：构建机要自己出网去 downloads.immortalwrt.org 拉 120 MB，
 * 这一轮里就碰到过一次体检 [outbound] 直接挂（curl 35，TLS 握手被中间设备断开）——
 * 那是外部网络抖动，不是前端 bug，重试比把整个验证卡死强。每次重试都打出来，不期期艾艾。
 */
async function submitUntilDownloading() {
  for (let attempt = 1; attempt <= 3; attempt++) {
    await oneClickSubmit()
    const id = await waitBuildId()
    jobs.push(id)
    log(`A 第 ${attempt} 次提交：${id}`)
    try {
      await page.getByTestId('build-progress').waitFor({ timeout: 240_000 })
      return id
    } catch {
      const code = await page.getByTestId('build-err-code').innerText().catch(() => '')
      if (attempt === 3) throw new Error(`三次都没等到工具链下载进度，最后一次 ${code || '（无 err_code）'}`)
      log(`第 ${attempt} 次没等到下载进度（${code.slice(0, 60) || '无 err_code'}），20s 后重投`)
      await sleep(20_000)
    }
  }
  throw new Error('未到此')
}

/** 等 build-id 出现并返回它 */
async function waitBuildId() {
  const el = page.getByTestId('build-id')
  await el.waitFor({ timeout: 60_000 })
  const id = (await el.innerText()).trim()
  if (!/^b\d{8}-\d{6}-[0-9a-f]{6}$/.test(id)) throw new Error(`构建 id 形状不对：${id}`)
  return id
}

async function progressSnapshot() {
  const raw = await page.getByTestId('build-progress-text').innerText()
  const text = raw.replace(/\s+/g, ' ').trim()
  const pctAttr = Number(await page.getByTestId('build-progress').getAttribute('data-pct'))
  // 读 innerText 可能正好赶上 React 写文本的后半段，尾巴 ） 会缺，所以只认"（数字%"
  const pctShown = Number(/（\s*(\d+(?:\.\d+)?)\s*%/.exec(text)?.[1] ?? NaN)
  // 文本形如 "1.2 MB / 100.8 MB （2%，189.3 KB/s）"，斜杠左边是已下载
  const F = { B: 1, KB: 1024, MB: 1048576, GB: 1073741824 }
  const m = /([\d.]+)\s*(B|KB|MB|GB)\s*\/\s*([\d.]+)\s*(B|KB|MB|GB)/.exec(text)
  return { text, pctAttr, pctShown, done: m ? Number(m[1]) * F[m[2]] : 0, total: m ? Number(m[3]) * F[m[4]] : 0 }
}

/** 等日志流收完（data-state=closed）：补发那一轮跑完才会到这个状态 */
async function waitForStreamClosed(timeout) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    const st = await page.getByTestId('build-stream').getAttribute('data-state')
    if (st === 'closed') return true
    await sleep(500)
  }
  throw new Error(`日志流在 ${timeout}ms 内没结束`)
}

/** 服务端补发的权威日志（= build_events 表里的行） */
async function storedEvents(id) {
  const res = await fetch(`${API}/api/builds/${id}/events?from=0`)
  const text = await res.text()
  const out = []
  for (const block of text.split('\n\n')) {
    const data = block.split('\n').find((l) => l.startsWith('data:'))
    if (!data) continue
    try {
      const o = JSON.parse(data.slice(5).trim())
      if (typeof o?.seq === 'number' && typeof o?.line === 'string') out.push(o)
    } catch {
      /* done 帧之类，忽略 */
    }
  }
  return out
}

function dupes(list) {
  const seen = new Set()
  const out = []
  for (const x of list) if (seen.has(x)) out.push(x); else seen.add(x)
  return out
}

async function waitStatus(id, want, timeout) {
  const deadline = Date.now() + timeout
  let last = ''
  while (Date.now() < deadline) {
    const d = await (await fetch(`${API}/api/builds/${id}`)).json().catch(() => null)
    last = d?.status ?? '?'
    if (last === want) return d
    if (last === 'failed' || last === 'interrupted') throw new Error(`${id} 提前结束在 ${last}：[${d?.err_code}] ${d?.err_text ?? ''}`.slice(0, 300))
    await sleep(5000)
  }
  throw new Error(`${id} 在 ${timeout / 1000}s 内没到 ${want}（最后状态 ${last}）`)
}

/** 后端 pid。pgrep 会把 <defunct> 僵尸也算进来，所以按 /proc/<pid>/stat 的状态再筛一遍 */
function serverPid() {
  const out = execSync('pgrep -x wrt-web-builder || true', { encoding: 'utf8' }).trim().split('\n').filter(Boolean)
  const alive = out.filter((p) => {
    try {
      return !/\) Z /.test(readFileSync(`/proc/${p}/stat`, 'utf8'))
    } catch {
      return false
    }
  })
  if (alive.length === 0) return 0
  return Number(alive[alive.length - 1])
}

/**
 * 杀掉现有后端再用本脚本的环境起一个。
 * TMPDIR 必须抹掉：早先有个后端是从沙箱里起来的，继承了沙箱的 TMPDIR，
 * 沙箱目录一消失，配置注入就报"本地文件读写失败 … No such file or directory"。
 */
async function restartServer(why, { coldIb = false } = {}) {
  const old = serverPid()
  if (old) {
    process.kill(old, 'SIGKILL')
    log(`${why}：kill 旧后端 pid=${old}`)
    await sleep(1500)
  }
  const env = { ...process.env, IWRT_AUTO_REFRESH: '0' }
  // 上限 0 = 一个都不许留：启动时 evict_ib 会清空 ib/，于是工具链必须真下载（才有 MB/%）
  if (coldIb) env.IWRT_IB_MAX_GB = '0' // 只给"立刻清缓存"用，别在要跑构建的服务进程上带着它
  else delete env.IWRT_IB_MAX_GB // 默认 20 GB：这一轮里根本没有淘汰，避免和正在跑的 make 抢目录
  delete env.TMPDIR
  const out = openSync(SERVER_LOG, 'a')
  const err = openSync(SERVER_LOG, 'a')
  const p = spawn(SERVER_CMD, { cwd: REPO, detached: true, stdio: ['ignore', out, err], env })
  p.unref()
  await waitHealth(120_000)
  log(`${why}：后端起来了 pid=${p.pid}（ib 上限 ${env.IWRT_IB_MAX_GB ?? '默认 20 GB'}${coldIb ? ' → 启动时清空，工具链必须真下载' : ''}）`)
  if (coldIb) await waitEvictDone(p.pid)
  return p.pid
}

/** 启动清理（prune_local + evict_ib）是异步的，没清完就提交会和它抢 ib/ 目录 */
async function waitEvictDone(pid) {
  const deadline = Date.now() + 90_000
  while (Date.now() < deadline) {
    const txt = execSync(`tail -c 8000 ${SERVER_LOG}`, { encoding: 'utf8', shell: '/bin/bash' })
    if (txt.includes('ib/ 缓存') || txt.includes('启动检查 ib')) {
      await sleep(3000)
      log(`启动清理已落定（pid=${pid}）`)
      return true
    }
    await sleep(2000)
  }
  log('没在日志里看到启动清理的痕迹，等 15s 再继续')
  await sleep(15_000)
  return false
}

async function waitHealth(timeout) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    const h = await fetch(`${API}/api/health`).then((r) => r.json()).catch(() => null)
    if (h?.ok) return true
    await sleep(1000)
  }
  throw new Error(`后端 ${timeout / 1000}s 内没起来，看 /tmp/iwrt-server.log`)
}

/** 选机型（照 helpers.selectCombo，但版本可变，并且把包加进去） */
async function pick(pg, { version }) {
  await pg.getByTestId('version-chip').filter({ hasText: version }).first().click()
  await pg.getByTestId('select-target').waitFor({ timeout: 30_000 })
  await waitEnabled(pg, 'select-target')
  await pg.getByTestId('select-target').click()
  await pg.getByRole('option', { name: /^ath79/i }).first().click()
  await waitEnabled(pg, 'select-subtarget')
  await pg.getByTestId('select-subtarget').click()
  await pg.getByRole('option', { name: /^generic/i }).first().click()
  await waitEnabled(pg, 'device-combo-target')
  await pg.getByTestId('device-combo-target').click()
  const input = pg.getByPlaceholder(/输入关键字/)
  await input.waitFor({ timeout: 10_000 })
  await input.type('carambola', { delay: 25 })
  const opt = pg.getByTestId('device-option').filter({ hasText: '8dev_carambola2' }).first()
  await opt.waitFor({ timeout: 40_000 })
  await opt.click()
  await pg.getByTestId('device-summary').waitFor({ timeout: 30_000 })
  log(`机型选好：${version}/ath79/generic/8dev_carambola2`)
}

async function waitEnabled(pg, testid, timeout = 30_000) {
  const el = pg.getByTestId(testid)
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    if (!(await el.isDisabled())) return
    await sleep(250)
  }
  throw new Error(`${testid} 一直 disabled`)
}

async function fillNetwork(pg) {
  await pg.getByTestId('net-lan-ip').fill('192.168.1.50')
  await pg.getByTestId('net-hostname').fill('e2e-gw')
  const sw = pg.getByTestId('net-pppoe-enabled')
  if ((await sw.getAttribute('aria-checked')) !== 'true') await sw.click()
  await pg.getByTestId('net-pppoe-username').fill('e2e-user@isp')
  await pg.getByTestId('net-pppoe-password').fill(PW)
  await pg.getByTestId('net-root-password').fill(PW)
  log('网络配置填好（两处口令含 $ 和单引号）')
}

async function addPackage(pg, name) {
  await pg.getByTestId('package-combo').click()
  const input = pg.getByPlaceholder(/输入包名关键字/)
  await input.waitFor({ timeout: 10_000 })
  await input.fill('')
  await input.type(name, { delay: 25 })
  const opt = pg.getByTestId('package-option-' + name)
  await opt.waitFor({ timeout: 40_000 })
  await opt.click()
  await pg.keyboard.press('Escape')
  await pg.getByTestId('pkg-chip-' + name).waitFor({ timeout: 20_000 })
  log(`加入可选包 ${name}`)
}
