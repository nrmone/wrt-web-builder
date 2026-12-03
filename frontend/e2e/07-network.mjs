/**
 * 3.7 网络表单 + 校验。
 * 跑法：node e2e/07-network.mjs
 *
 * 要验的四件事：
 * 1. 错 IPv4 / 开了 PPPoE 但账号空 / 主机名不合法 —— 三种都给字段级提示，卡片 gate=blocked；
 * 2. 关掉 PPPoE 时账号留空**不报错**（保持 DHCP 是正常配置，跟着后端条件走，别自己多加严）；
 * 3. 含 $ 和 ' 的 root 口令能正常通过校验（前端不拦 + 后端也不挑这个字段）；
 * 4. 第 9 步提交卡片的摘要（`build-summary`）里口令是 ***，明文只待在输入框自己的 value 里
 *    —— 网络卡底部那份「配置摘要」已删，"口令不外泄"这件事现在只有这一个 UI 落点，所以挂在这里。
 *
 * 关于"阻止提交"：真正的"开始构建"按钮在 3.8。这里用两个落点断言：
 *   a) 卡片上的 data-gate（3.8 的提交按钮 disabled 条件就会并上它）；
 *   b) 当场拿同一份 spec POST /api/builds，确认后端 400 的 field/code 和前端提示一致 ——
 *      也就是"就算绕过前端也提交不出去"，而不是只有一句红字。
 * ⚠ 因此本脚本只 POST 故意带错的 spec，绝不 POST 合法 spec（那会真起一次构建）。
 */
import { BASE, SRC, focusShot, openPage, report, selectCombo, shot } from './helpers.mjs'

const PW = 'Adm$in\'Pw`1' // 含 $ 、单引号、反引号：shell 拼接最容易翻车的三种
const TS = Date.now()

const { browser, page, problems } = await openPage({ expectedFailures: [/api\/builds/, /api\/recipes/] })
let ok = true

await page.goto(BASE, { waitUntil: 'networkidle' })
await page.getByTestId('network-panel').waitFor()

try {
  await selectCombo(page)

  // ---------- 1. 默认状态：合法，gate=ok ----------
  const lan = await page.getByTestId('net-lan-ip').inputValue()
  ok &= (await gate()) === 'ok' && (await page.getByTestId('network-error-count').innerText()).includes('校验通过')
    ? log(`默认配置合法（LAN ${lan}）`)
    : fail(`默认配置就被判不合法：gate=${await gate()} 徽标=${await page.getByTestId('network-error-count').innerText()}`)

  // ---------- 2. 错 IPv4 ----------
  for (const [bad, why] of [
    ['192.168.1.256', '第四段超 255'],
    ['192.168.1', '只有三段'],
    ['192.168.01.1x', '含非数字'],
  ]) {
    await setField('net-lan-ip', bad)
    await expectError('net-lan-ip', 'invalid_ipv4', bad)
    await expectBackendAgrees({ lan_ip: bad }, 'lan_ip', 'invalid_ipv4')
  }
  await setField('net-lan-ip', '192.168.100.1')
  ok &= (await gate()) === 'ok' ? log('改回 192.168.100.1 后报错消失、gate 回 ok') : fail('改回合法地址后仍然 blocked')

  // ---------- 3. PPPoE：开了必须填账号，关了不校验 ----------
  await setToggle('net-pppoe-enabled', true)
  await expectError('net-pppoe-username', 'required', '')
  await expectBackendAgrees({ pppoe: { enabled: true, username: '', password: '' } }, 'pppoe.username', 'required')

  await setField('net-pppoe-username', 'user@isp.example')
  ok &= (await page.getByTestId('net-error-net-pppoe-username').count()) === 0 && (await gate()) === 'ok'
    ? log('填上账号后提示消失')
    : fail('填了账号但提示还在')

  // 关掉 PPPoE：账号留空是完全正常的（保持 DHCP），前端后端都不该报错。
  // 注意框会整个收起（收起来的输入框不该继续报错），而 spec 里 username 仍是空串 ——
  // 所以真正要验的是"这份带空账号的 spec 前后端都放行"。
  await setToggle('net-pppoe-enabled', false)
  ok &= (await page.getByTestId('net-pppoe-username').count()) === 0 ? log('关闭 PPPoE 后账号密码输入框收起') : fail('关闭 PPPoE 后账号框还在')
  ok &= (await page.getByTestId('net-error-net-pppoe-username').count()) === 0 && (await gate()) === 'ok'
    ? log('关闭 PPPoE 后不校验账号（空账号不报错、gate=ok）')
    : fail('关闭 PPPoE 却还在要求填账号')
  ok &= (await page.getByTestId('net-pppoe-off-hint').isVisible()) ? log('关着时页面说明"留空是正常的"') : fail('关闭 PPPoE 时没有解释文案')
  await expectBackendIgnores({ pppoe: { enabled: false, username: '', password: '' } }, 'pppoe.username')

  // ---------- 4. 网络卡只剩三行：无线块与底部摘要都没了 ----------
  for (const gone of ['net-wifi-ssid', 'net-wifi-key', 'net-summary']) {
    ok &= (await page.getByTestId(gone).count()) === 0
      ? log(`${gone} 不存在（无线配置已下线 / 摘要改挂到提交卡片）`)
      : fail(`${gone} 还在页面上`)
  }

  // ---------- 5. 主机名 / 换行 ----------
  await setField('net-hostname', '-bad-name-')
  await expectError('net-hostname', 'invalid_hostname', '-bad-name-')
  await setField('net-hostname', 'gw-home')

  // ---------- 5b. 换行：表单收不进来，拦得住的是后端 ----------
  // <input> 有 HTML 的"值清洗"规则：赋进去的 \r\n 会被直接去掉（粘贴多行也一样）。
  // 所以 newline_in_value 在这套表单里点不出来 —— 配方那条路也拦（后端存配方前跑 check()）。
  // 前端 lib/network.ts 仍然留着这条规则：它是 spec 校验的一部分，哪天换了 textarea 或从别处灌进 spec 就生效。
  // 无线字段下线后，这条挂在**拨号账号**上（后端 newline_in_value 对它仍然生效）。
  await setToggle('net-pppoe-enabled', true)
  await setField('net-pppoe-username', 'bad\nuser')
  const userAfter = await page.getByTestId('net-pppoe-username').inputValue()
  ok &= !/[\r\n]/.test(userAfter) && (await page.getByTestId('net-error-net-pppoe-username').count()) === 0 && (await gate()) === 'ok'
    ? log(`单行输入框把换行吃掉了（框里变成 ${JSON.stringify(userAfter)}），所以不会拿一个"看不见但非法"的值去提交`)
    : fail(`输入框竟然收下了换行：${JSON.stringify(userAfter)}`)
  await expectBackendAgrees({ pppoe: { enabled: true, username: 'bad\nuser', password: '' } }, 'pppoe.username', 'newline_in_value')
  const nlRec = await page.request.post(`${BASE}/api/recipes`, {
    data: { source: SRC, name: `e2e-换行-${TS}`, spec: { version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2', pppoe: { enabled: true, username: 'bad\nuser', password: 'whatever' } } },
    headers: { 'content-type': 'application/json' },
  })
  const nlBody = await nlRec.json()
  ok &= nlRec.status() === 400 && (nlBody?.error?.detail?.errors ?? []).some((e) => e.code === 'newline_in_value' && e.field === 'pppoe.username')
    ? log('配方这条路也拦得住换行（存之前就 400），不会攒下一条刷上去才炸的配置')
    : fail(`配方没收换行？HTTP ${nlRec.status()} ${JSON.stringify(nlBody).slice(0, 160)}`)
  await setField('net-pppoe-username', 'user@isp.example')

  // ---------- 6. 含 $ 和 ' 的 root 口令：前端不拦，后端也不挑这个字段 ----------
  await setField('net-root-password', PW)
  const filled = await page.getByTestId('net-root-password').inputValue()
  ok &= filled === PW && (await gate()) === 'ok'
    ? log(`root 口令 ${filled.length} 位原样保存（含 $、'、反引号），前端没有报错`)
    : fail(`root 口令被改动或被拦：输入 ${JSON.stringify(PW)} 框里 ${JSON.stringify(filled)} gate=${await gate()}`)
  ok &= (await page.getByTestId('net-root-password').getAttribute('type')) === 'password'
    ? log('口令框默认 type=password，眼睛按钮才切换明文')
    : fail('口令框默认不是 password 类型')

  // 后端也认这份口令：故意塞一个 "-htop" 让请求必然 400，
  // 如果 400 里只提 packages、不提 root_password，就说明口令这关过了（不会真起构建）
  const resp = await postBuild({ packages: ['-htop'], root_password: PW, pppoe: { enabled: false, username: '', password: '' }, lan_ip: '192.168.100.1', hostname: 'gw-home' })
  const errs = resp?.error?.detail?.errors ?? []
  const pwErr = errs.filter((e) => /root_password/.test(e.field))
  const dashErr = errs.find((e) => e.field === 'packages')
  ok &= resp.status === 400 && errs.length > 0 && pwErr.length === 0 && dashErr
    ? log(`后端只驳在 packages（${dashErr.code}），只字未提 root_password —— 说明这份口令过校验`)
    : fail(`带 $ 和 ' 的口令被后端挑了：${JSON.stringify(errs).slice(0, 240)}`)

  // 配方这条路也要收得下这份口令（存进去会被脱敏，但 201 说明它没被判非法）
  const rec = await page.request.post(`${BASE}/api/recipes`, {
    data: { source: SRC, name: `e2e-口令配方-${TS}`, spec: { version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2', root_password: PW, pppoe: { enabled: true, username: 'user@isp', password: PW } } },
    headers: { 'content-type': 'application/json' },
  })
  const recBody = await rec.json()
  ok &= rec.status() === 201 && recBody.spec.root_password === '' && recBody.secret_flags?.root_password === true
    ? log('同一份口令存进配方返回 201，回读 spec.root_password 是空串、secret_flags 记着"填过"')
    : fail(`存配方这条路没收下：HTTP ${rec.status()} ${JSON.stringify(recBody).slice(0, 200)}`)
  await page.request.delete(`${BASE}/api/recipes/${recBody.id}`)

  // ---------- 7. 摘要里只有 *** ----------
  // 网络卡底部不再有摘要，口令不外泄这件事挂在第 9 步提交卡片的 build-summary 上
  const buildCard = page.getByTestId('build-panel')
  ok &= (await buildCard.getByTestId('build-summary').count()) === 1 ? log('提交卡片里有摘要块（build-summary），网络卡底部不再有摘要') : fail('提交卡片里没有 build-summary')
  const summary = await page.getByTestId('build-summary').innerText()
  ok &= summary.includes('***') && !summary.includes(PW)
    ? log(`提交摘要里口令是 ***：${summary.replace(/\s+/g, ' ').match(/root 口令 [^\n]*/)?.[0] ?? ''}`)
    : fail(`摘要泄露口令或没有 ***：${summary.replace(/\s+/g, ' ').slice(0, 200)}`)
  const bodyText = await page.locator('body').innerText()
  ok &= !bodyText.includes(PW) ? log('整页可见文本里搜不到口令明文') : fail('页面上出现了口令明文')

  await focusShot(page, 'network-panel', '07-network.png')

  // ---------- 8. 套用配方后：口令字段提示"需重填" ----------
  const driftId = await page.request.post(`${BASE}/api/recipes`, {
    data: {
      source: SRC,
      name: `e2e-需重填-${TS}`,
      spec: { version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2', root_password: PW, pppoe: { enabled: true, username: 'user@isp', password: PW } },
    },
    headers: { 'content-type': 'application/json' },
  })
  const drift = await driftId.json()
  await page.getByTestId('recipe-refresh').click()
  await page.getByTestId(`recipe-apply-${drift.id}`).click()
  await page.getByTestId('recipe-apply-result').waitFor({ timeout: 20000 })

  for (const t of ['net-refill-net-root-password', 'net-refill-net-pppoe-password']) {
    const el = page.getByTestId(t)
    ok &= (await el.isVisible().catch(() => false)) ? log(`${t} 提示"配方里原本填过、需重填"`) : fail(`${t} 没出现`)
  }
  const pwAfterApply = await page.getByTestId('net-root-password').inputValue()
  ok &= pwAfterApply === '' ? log('套用后口令框是空的（配方里没有明文）') : fail(`套用后框里竟然有值：${JSON.stringify(pwAfterApply)}`)
  ok &= (await gate()) === 'ok' ? log('套用后的配置本身校验通过（PPPoE 已开且账号非空）') : fail(`套用后 gate=${await gate()}`)

  await focusShot(page, 'net-refill-net-root-password', '07-network-refill.png')
  const file = await shot(page, '07-network-full.png')
  ok &= report('07 网络表单', problems)
  console.log(`截图：${file}`)
} finally {
  await browser.close()
}

process.exit(ok ? 0 : 1)

// ---------------------------------------------------------------- helpers

async function gate() {
  return (await page.getByTestId('network-panel').getAttribute('data-gate')) ?? 'missing'
}

async function setField(testid, value) {
  const el = page.getByTestId(testid)
  await el.click()
  await el.fill('')
  await el.fill(value)
  await page.waitForTimeout(150)
}

async function setToggle(testid, on) {
  const el = page.getByTestId(testid)
  if (((await el.getAttribute('aria-checked')) === 'true') !== on) await el.click()
  await page.waitForTimeout(150)
}

async function expectError(testid, code, needle) {
  const el = page.getByTestId(`net-error-${testid}`)
  const visible = await el.isVisible().catch(() => false)
  const text = visible ? (await el.innerText()).replace(/\s+/g, ' ') : '(无提示)'
  const actual = visible ? await el.getAttribute('data-code') : null
  const inputInvalid = (await page.getByTestId(testid).getAttribute('data-invalid')) === 'true'
  const isGated = (await gate()) === 'blocked'
  const hit = visible && actual === code && (!needle || text.includes(needle)) && inputInvalid && isGated
  ok &= hit
    ? log(`字段级提示 [${code}] 挂上了（输入框标红 + gate=blocked）：${text.slice(0, 80)}`)
    : fail(`期望 [${code}] 实际 [${actual}]：${text} 输入框标红=${inputInvalid} gate=${await gate()}`)
}

/**
 * 断言后端"不看"某个字段（关闭 PPPoE 不该要求账号）。
 * 请求里必须留一个别的错（-htop），否则这份 spec 是合法的 —— 合法 spec 一 POST 就真起构建了。
 */
async function expectBackendIgnores(patch, field) {
  const spec = { version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2', thirdparty: [], packages: ['-htop'], ...patch }
  const resp = await postBuild(spec)
  const errs = resp?.error?.detail?.errors ?? []
  const mentioned = errs.find((e) => e.field === field)
  ok &= resp.status === 400 && !mentioned && errs.some((e) => e.field === 'packages')
    ? log(`后端在 ${field} 上没意见（只驳了故意塞的 -htop）`)
    : fail(`后端对 ${field} 提了意见：${JSON.stringify(errs).slice(0, 200)}`)
}

/** 前端拦下的 field/code 必须和后端一致，否则用户绕过前端就会看到另一套说法 */
async function expectBackendAgrees(patch, field, code) {
  const spec = { version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2', thirdparty: [], ...patch }
  const resp = await postBuild(spec)
  const errs = resp?.error?.detail?.errors ?? []
  const hit = errs.find((e) => e.field === field && e.code === code)
  ok &= resp.status === 400 && hit
    ? log(`后端同一份 spec 也驳在同一处：[${code}] ${field} → ${hit.message.slice(0, 60)}`)
    : fail(`后端没有驳在 ${field}/${code}：HTTP ${resp.status} ${JSON.stringify(errs).slice(0, 200)}`)
}

async function postBuild(spec) {
  const res = await page.request.post(`${BASE}/api/builds`, { data: { ...spec, source: SRC }, headers: { 'content-type': 'application/json' } })
  return { status: res.status(), ...(await res.json()) }
}

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  return false
}
