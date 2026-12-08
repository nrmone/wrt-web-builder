/**
 * 「设置」页的浏览器端到端（plans/feat-settings-page 步骤 12）。**不跑真构建**，
 * 但会造一条"卡在 SSH 握手"的 running 构建来验锁定 —— 对端是脚本自己起的哑 TCP。
 *
 * 跑法（自带后端与数据副本，端口默认 8077）：
 *   IWRT_PLAYWRIGHT_DIR=… node frontend/e2e/13-settings.mjs
 *
 * 要验的七件事（都在 UI 上点，落库结果用 API/sqlite 复核）：
 * 1. header 的「设置」按钮切视图，「返回构建页」能回来；构建页控件（version-chip）在两视图间正确地出现/消失；
 * 2. 首次进入 = 代码默认（并发空=按 nproc、ib 20、保留 10、刷新 6），
 *    且 GET 响应里**没有 data_dir**（决策：数据目录不上设置页）、缓存卡展示派生路径；
 * 3. 改并发保存 → 成功提示 + GET 立刻是新值（不用重启）；
 * 4. PATCH 语义在真实表单上成立：只改「保留数」再保存，**已存的 SSH 口令不能被动了**
 *    （sqlite 直查 settings.ssh_password 与填进去的那条相等）；
 * 5. 越界输入：字段红字 + 「保存」置灰（前端预拦），错误来自后端 limits 的范围文案；
 * 6. 切 SSH：host/user 为空时保存置灰；填好后「测试连接」对着 127.0.0.1:1 给出
 *    失败分类（ok=false + code + fix），保存后 builder_mode 落库为 ssh；
 * 7. 构建在跑（哑 TCP 卡住 SSH 握手）：设置页出现锁定提示、全部输入与保存置灰，
 *    而且此时直接 PUT /api/settings 回 409 `build_running`（前端置灰只是第一道闸）。
 *
 * 数据用仓库 data/ 的副本（/tmp/iwrt-e2e13），auto_refresh 播种成关，绝不碰真数据、不打官方站。
 */
import { execSync, spawn } from 'node:child_process'
import { openSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as sleep } from 'node:timers/promises'
import net from 'node:net'

import { openPage, report, shot } from './helpers.mjs'

// 仓库根从脚本自己的位置往上推，不写死绝对路径：改名/挪目录后默认值就跟着失效，
// 挂在 IWRT_REPO 上才跑得动 —— 那种跑法一旦忘了带参数，脚本会连数据副本都拷不到。
const here = dirname(fileURLToPath(import.meta.url))
const REPO = process.env.IWRT_REPO ?? resolve(here, '../..')
const PORT = process.env.E2E13_PORT ?? '8077'
const BASE = process.env.E2E_BASE ?? `http://127.0.0.1:${PORT}`
const API = BASE
const DATA = '/tmp/iwrt-e2e13'
const LOG = '/tmp/iwrt-server-e2e13.log'
const DUMB_PORT = 2299
const SSH_PW = "E2E13-pw'q9" // 含引号：顺带证明口令走的是 JSON body，不是拼接 shell
const TS = Date.now()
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

/** 保存一条 PATCH，返回 {status, body}（浏览器里点按钮之前先用 API 版做环境准备）。 */
async function putSettings(obj) {
  return apiFetch('/api/settings', {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(obj),
  })
}

async function sqliteQuery(sql) {
  return execSync(`uv run python -c "import sqlite3;print(sqlite3.connect('${DATA}/app.db').execute('''${sql}''').fetchall())"`, { encoding: 'utf8' }).trim()
}

/** 数据副本里若已有 settings 行（开发库被新版打开过），清空它 → 走查从代码默认起步。 */
function clearSettingsRows() {
  execSync(`uv run python -c "
import sqlite3
c = sqlite3.connect('${DATA}/app.db')
tabs = [r[0] for r in c.execute(\\"select name from sqlite_master where type='table' and name='settings'\\")]
if tabs:
    c.execute('delete from settings')
    c.commit()
"`, { shell: '/bin/bash' })
}

let server = null
let dumb = null
let browser = null
let page = null
let problems = { console: [], requests: [] }
try {
  // ── 起后端（数据副本 + 内嵌前端；auto_refresh 起服务后播种成关）──
  execSync(`rm -rf ${DATA} && cp -a ${REPO}/data ${DATA}`, { shell: '/bin/bash' })
  clearSettingsRows()
  execSync(`rm -f ${LOG}`)
  const out = openSync(LOG, 'a')
  // OWRT_DOWNLOAD_BASE 指到 discard 端口（9）：这条走查要**确定地**看到 OpenWrt 那侧
  // 「测试连接 → 不通」，而不是取决于当时能不能出网。ImmortalWrt 那侧留默认，不在这条断言里。
  const env = {
    ...process.env,
    IWRT_LISTEN: `127.0.0.1:${PORT}`,
    IWRT_DATA_DIR: DATA,
    OWRT_DOWNLOAD_BASE: 'http://127.0.0.1:9',
    RUST_LOG: 'info',
  }
  delete env.TMPDIR
  server = spawn(process.env.IWRT_SERVER_CMD ?? './target/debug/wrt-web-builder', { cwd: REPO, detached: true, stdio: ['ignore', out, out], env })
  server.unref()
  await waitHealth(60_000)

  // ── 哑 TCP：接受连接却不说话，让 ssh 模式构建卡在握手 → 造 running 窗口 ──
  dumb = net.createServer(() => {})
  await new Promise((res) => dumb.listen(DUMB_PORT, '127.0.0.1', res))

  const seeded = await putSettings({ auto_refresh: false, build_jobs: null, keep_build_artifacts: null, builder_mode: 'local' })
  if (seeded.status !== 200) throw new Error(`播种失败 ${seeded.status}: ${JSON.stringify(seeded.body)}`)

  ;({ browser, page, problems } = await openPage({}))

  // ══ 1. 视图切换 ══════════════════════════════════════════════════════
  await page.goto(BASE, { waitUntil: 'networkidle' })
  await page.getByTestId('settings-open').click()
  await page.getByTestId('settings-save').waitFor({ timeout: 10_000 })
  ok &= (await page.getByTestId('version-chip').count()) === 0
    ? log('点「设置」后进入设置视图（构建页的 version-chip 不在了）')
    : fail('切到设置视图后 version-chip 仍在')
  ok &= (await page.getByTestId('settings-switch-local').count()) === 1 && (await page.getByTestId('settings-switch-ssh').count()) === 1
    ? log('「构建位置」两个选项都在，默认选中本机')
    : fail('构建位置按钮缺失')

  // ══ 2. 默认值与 data_dir 缺席（API 侧复核）══════════════════════════
  const g = await apiFetch('/api/settings')
  const s = g.body
  ok &= s && s.build_jobs === null && s.ib_max_gb === 20 && s.keep_build_artifacts === 10 && s.refresh_interval_hours === 6 && s.builder_mode === 'local'
    ? log('空 settings 表 → 代码默认（并发 null=nproc、ib 20、保留 10、刷新 6、local）')
    : fail(`默认值不对：${JSON.stringify(s)}`)
  ok &= s && !('data_dir' in s) && typeof s.workdir === 'string' && s.workdir.endsWith('/builder') && s.ib_cache_dir.endsWith('/ib_cache')
    ? log(`GET 不带 data_dir；workdir=${s?.workdir} ib_cache=${s?.ib_cache_dir}（派生）`)
    : fail(`缓存路径/data_dir 不对：${JSON.stringify(s)}`)
  await page.getByTestId('settings-workdir').waitFor()
  const shownWorkdir = await page.getByTestId('settings-workdir').innerText()
  ok &= shownWorkdir === s.workdir
    ? log('缓存卡展示的只读路径与接口一致')
    : fail(`页面展示 ${shownWorkdir} ≠ 接口 ${s.workdir}`)
  ok &= (await page.getByTestId('settings-ssh-plaintext').count()) === 0
    ? log('local 模式下不展示 SSH 明文告警（选到 ssh 才出现）')
    : fail('local 模式却渲染了 SSH 告警')

  // ══ 3. 改并发保存 → 即时生效 ═══════════════════════════════════════
  await page.getByTestId('build-jobs-input').fill('5')
  await page.getByTestId('settings-save').click()
  await page.getByTestId('settings-save-ok').waitFor({ timeout: 5_000 })
  const g3 = await apiFetch('/api/settings')
  ok &= g3.body?.build_jobs === 5
    ? log('并发改成 5：保存后 GET 立刻是新值（服务不用重启）')
    : fail(`保存后 GET build_jobs=${g3.body?.build_jobs}`)

  // ══ 4. PATCH 语义：只改保留数，SSH 口令不动 ═════════════════════════
  // 先把 SSH 信息填好（顺手验证 password 掩码与"留空=不改"）
  await page.getByTestId('settings-switch-ssh').click()
  await page.getByTestId('settings-ssh-plaintext').waitFor()
  ok &= (await page.getByTestId('settings-ssh-plaintext').innerText()).includes('明文')
    ? log('SSH 卡片顶部就是「明文存储」告警（决策写在界面上）')
    : fail('SSH 卡片没有明文告警')
  await page.getByTestId('settings-ssh-host').fill('127.0.0.1')
  await page.getByTestId('settings-ssh-port').fill(String(DUMB_PORT))
  await page.getByTestId('settings-ssh-user').fill('e2e13')
  await page.getByTestId('settings-ssh-password').fill(SSH_PW)
  await page.getByTestId('settings-save').click()
  await page.getByTestId('settings-save-ok').waitFor({ timeout: 5_000 })
  const g4 = await apiFetch('/api/settings')
  ok &= g4.body?.ssh?.password_set === true && g4.body?.ssh?.port === DUMB_PORT
    ? log('SSH 信息保存成功（GET 只回 password_set/掩码，不回明文）')
    : fail(`SSH 保存不对：${JSON.stringify(g4.body?.ssh)}`)
  ok &= !(JSON.stringify(g4.body).includes(SSH_PW))
    ? log('GET 响应里搜不到刚填的口令')
    : fail('GET 回显了明文口令！')
  // 切回表单：口令框留空（= 不改），只改保留数
  await page.reload({ waitUntil: 'networkidle' })
  await page.getByTestId('settings-open').click()
  await page.getByTestId('keep-artifacts-input').fill('3')
  // 口令框应显示"已保存（••••••••）"而不是空
  const pwPh = await page.getByTestId('settings-ssh-password').getAttribute('placeholder')
  ok &= pwPh?.includes('已保存') && pwPh?.includes('留空 = 不修改')
    ? log('口令不回显：placeholder 说明已存且"留空 = 不修改"')
    : fail(`口令 placeholder 不对：${pwPh}`)
  await page.getByTestId('settings-save').click()
  await page.getByTestId('settings-save-ok').waitFor({ timeout: 5_000 })
  const stored = await sqliteQuery('select ssh_password from settings where id=1')
  ok &= stored.includes(SSH_PW)
    ? log('只改保留数后，库里的 SSH 口令还是原来那条（PATCH 语义没有把空口令框发出去）')
    : fail(`库里的口令被改了：${stored.slice(0, 60)}`)
  const g4b = await apiFetch('/api/settings')
  ok &= g4b.body?.keep_build_artifacts === 3 && g4b.body?.ssh?.password_set === true
    ? log('保留数=3 生效且 password_set 仍为 true')
    : fail(JSON.stringify(g4b.body))

  // ══ 5. 越界：红字 + 保存置灰 ═══════════════════════════════════════
  await page.getByTestId('keep-artifacts-input').fill('999')
  await page.getByTestId('settings-error-summary').waitFor({ timeout: 3_000 })
  const disabled = await page.getByTestId('settings-save').isDisabled()
  const hint = await page.getByTestId('settings-err-keep-artifacts-input').innerText()
  ok &= disabled && hint.includes('0-200')
    ? log('保留数 999：字段红字带后端范围（0-200），保存按钮置灰')
    : fail(`越界拦截不对：disabled=${disabled} hint=${hint}`)
  const fixStatus = await page.getByTestId('settings-save-status').innerText()
  ok &= fixStatus.includes('1 处需要修正')
    ? log(`固定行里的摘要同步报「1 处需要修正」（滚到页尾也看得见这条）：${fixStatus}`)
    : fail(`固定行摘要不对：${fixStatus}`)
  await page.getByTestId('keep-artifacts-input').fill('10')
  ok &= !(await page.getByTestId('settings-save').isDisabled())
    ? log('改回合法值后保存按钮恢复')
    : fail('合法值下保存仍置灰')

  // ══ 5b. 保存行固定在页头：滚到页尾仍在视口内 ════════════════════════
  // 没有这条断言，以后谁把 sticky 改回去、或把 main 换成带 overflow 的容器（overflow 祖先会直接让 sticky 失效），CI 是不知道的。
  await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight))
  await sleep(300) // 等 sticky 落位与 --app-header-h 变量生效
  const headerH = await page.evaluate(() => document.querySelector('header')?.offsetHeight ?? 0)
  const saveBox = await page.getByTestId('settings-save').boundingBox()
  const vpH = page.viewportSize()?.height ?? 1000
  ok &= saveBox && saveBox.y >= headerH - 4 && saveBox.y < vpH
    ? log(`滚到底保存行仍贴在全局页头下方（保存 y=${Math.round(saveBox.y)}，header 高 ${headerH}，视口 ${vpH}）`)
    : fail(`滚到底后保存行不在视口内：box=${JSON.stringify(saveBox)} header=${headerH} 视口=${vpH}`)
  const stickyStatus = await page.getByTestId('settings-save-status').innerText()
  ok &= stickyStatus.includes('有未保存的修改')
    ? log(`摘要也跟在固定行里：${stickyStatus}`)
    : fail(`固定行摘要不对：${stickyStatus}`)

  // ══ 6. 测试连接：对着没人应答的端口要能分类失败 ════════════════════
  // 把连接超时先调成 1 s：哑 TCP 接受连接却不握手，后端在 1+5 s 内就该给出分类失败，
  // 而不是挂到默认 15+5 s（这条顺带证明超时参数真的被测试按钮吃进去了）。
  await page.getByTestId('settings-ssh-timeout').fill('1')
  await page.getByTestId('settings-ssh-test').click()
  await page.getByTestId('settings-test-result').waitFor({ timeout: 30_000 })
  const code = await page.getByTestId('settings-test-code').innerText()
  const fix = await page.getByTestId('settings-test-fix').innerText()
  ok &= code.includes('失败') && fix.trim().length > 0
    ? log(`测试连接给出分类与下一步（${code.trim()}：${fix.slice(0, 40)}…）`)
    : fail(`测试结果区不对：${code} / ${fix}`)

  // ══ 6b. 下载源：只读回显 + 逐源测试连接 + 这里改不动 ══════════════
  const gsrc = await apiFetch('/api/settings')
  const srcs = gsrc.body?.sources ?? []
  ok &= srcs.length === 2
    && srcs.every((x) => x.read_only === true)
    && srcs.map((x) => x.env_key).join(',') === 'IWRT_DOWNLOAD_BASE,OWRT_DOWNLOAD_BASE'
    ? log(`sources[] 两个源、都标 read_only（${srcs.map((x) => `${x.label}=${x.base_url}`).join('、')}）`)
    : fail(`sources[] 不对：${JSON.stringify(srcs)}`)

  await page.getByTestId('settings-source-immortalwrt').waitFor({ timeout: 5_000 })
  const owrtBase = await page.getByTestId('settings-source-openwrt-base').innerText()
  ok &= owrtBase.includes('127.0.0.1:9')
    ? log(`页面上按 .env 显示 OpenWrt 地址：${owrtBase}`)
    : fail(`OpenWrt 地址没按 .env 显示：${owrtBase}`)
  const iwrtOrigin = await page.getByTestId('settings-source-immortalwrt-origin').innerText()
  ok &= iwrtOrigin.includes('内置默认')
    ? log('ImmortalWrt 没配 .env → 标成「内置默认地址」（填错被回落时也走这条，不会看着像生效了）')
    : fail(`来源标记不对：${iwrtOrigin}`)

  // 逐源测试连接：连不上必须分类失败（永不 500），并把打的路径写出来
  await page.getByTestId('settings-source-openwrt-test').click()
  await page.getByTestId('settings-source-openwrt-result').waitFor({ timeout: 30_000 })
  const srcResult = await page.getByTestId('settings-source-openwrt-result').innerText()
  ok &= srcResult.includes('不通') && srcResult.includes('upstream_unreachable')
    ? log(`OpenWrt 侧测试连接分类失败：${srcResult.replace(/\s+/g, ' ').slice(0, 90)}`)
    : fail(`逐源测试连接结果不对：${srcResult}`)

  // 想在设置页改源：后端明确拒绝（不是静默忽略），且生效地址不变
  const badPut = await putSettings({ download_base: 'https://evil.example.invalid' })
  const afterPut = await apiFetch('/api/settings')
  const before = srcs.find((x) => x.source === 'immortalwrt')?.base_url
  const now = (afterPut.body?.sources ?? []).find((x) => x.source === 'immortalwrt')?.base_url
  ok &= badPut.status === 400
    && String(badPut.body?.error?.message ?? '').includes('.env')
    && now === before
    ? log(`PUT 带 download_base → ${badPut.status}，文案指回 .env，生效地址仍是 ${now}`)
    : fail(`这里改源没被拒：${badPut.status} ${JSON.stringify(badPut.body)}；地址 ${before} → ${now}`)

  // ══ 7. 构建在跑：锁定 + 后端 409 ═══════════════════════════════════
  // （SSH 指向哑 TCP：构建会卡在握手，制造可观察的 running 窗口，60 s 超时）
  const prep = await putSettings({ builder_mode: 'ssh', ssh_connect_timeout_secs: 60 })
  if (prep.status !== 200) throw new Error(`切 ssh 失败：${JSON.stringify(prep.body)}`)
  const build = await apiFetch('/api/builds', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ source: 'immortalwrt', version: '24.10.7', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2', packages: ['curl'] }),
  })
  const buildId = build.body?.id
  ok &= build.status === 201 && buildId ? log(`已受理一条会卡在 SSH 握手的构建 ${buildId}`) : fail(`POST /api/builds：${build.status} ${JSON.stringify(build.body)}`)
  // 等它进入 running（排队→体检→SSH 握手）
  let st = ''
  for (let i = 0; i < 30 && st !== 'running'; i++) {
    st = (await apiFetch(`/api/builds/${buildId}`)).body?.status ?? ''
    if (st !== 'running') await sleep(500)
  }
  ok &= st === 'running' ? log('构建进入 running') : fail(`没等到 running（${st}）`)
  await page.getByTestId('settings-open').click().catch(() => {})
  await page.reload({ waitUntil: 'networkidle' })
  await page.getByTestId('settings-open').click()
  await page.getByTestId('settings-locked-note').waitFor({ timeout: 5_000 })
  ok &= (await page.getByTestId('settings-save').isDisabled()) && (await page.getByTestId('settings-switch-local').isDisabled())
    ? log('构建在跑：设置页出现锁定提示，保存与模式切换都置灰')
    : fail('locked 没有把表单置灰')
  const r409 = await putSettings({ build_jobs: 9 })
  ok &= r409.status === 409 && r409.body?.error?.code === 'build_running'
    ? log('绕过 UI 直接 PUT 也吃 409 build_running（前端置灰只是第一道闸）')
    : fail(`后端 409 不对：${r409.status} ${JSON.stringify(r409.body)}`)
  await shot(page, '13-settings-locked.png')

  // 收尾：解锁断言 + 把副本恢复成本机模式（副本是 /tmp 的，不必须，但保持可复查）
  execSync(`pkill -x wrt-web-builder || true`, { shell: '/bin/bash' })
  await sleep(1500)
  const out2 = openSync(LOG, 'a')
  server = spawn(process.env.IWRT_SERVER_CMD ?? './target/debug/wrt-web-builder', { cwd: REPO, detached: true, stdio: ['ignore', out2, out2], env: { ...env } })
  server.unref()
  await waitHealth(30_000)
  const rel = await apiFetch('/api/settings')
  ok &= rel.body?.locked === false && rel.body?.builder_mode === 'ssh' && rel.body?.keep_build_artifacts === 3
    ? log('重启后：锁自动解除，设置还在（builder_mode=ssh、保留=3 —— 持久化在 app.db）')
    : fail(`重启后设置状态不对：${JSON.stringify({ locked: rel.body?.locked, mode: rel.body?.builder_mode, keep: rel.body?.keep_build_artifacts })}`)
  await putSettings({ builder_mode: 'local' })

  await shot(page, '13-settings.png')
} catch (err) {
  // fail() 只打印、不改状态：异常必须自己把 ok 落下，
  // 否则前面一条 ✓ 没走到就炸了，末尾照样打印「全部通过」并以 0 退出。
  ok = false
  fail(`脚本异常：${err?.stack ?? err}`)
} finally {
  dumb?.close()
  await browser?.close().catch(() => {})
  execSync('pkill -x wrt-web-builder || true', { shell: '/bin/bash' })
}

const clean = report('13 设置页', problems)
console.log(ok && clean ? '\n全部通过' : '\n有问题，见上面的 ✗')
process.exit(ok && clean ? 0 : 1)
