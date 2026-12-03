/**
 * 3.9 产物下载：真构建出来的文件真下载、sha256 真对账、下不了的三种情况各有说法。
 *
 * 跑法（脚本不重启后端，只要求后端和 vite 活着；构建机凭据在后端进程的环境里）：
 *   node frontend/e2e/09-artifacts.mjs
 *
 * 为什么必须真下载真算哈希：这一页的全部价值就是"用户刷进去的那份文件是对的"。
 * 只看页面显示了 64 位字符串没有任何意义 —— 页面上的字符串和实际发出去的字节
 * 是两条代码路径，对不上就是刷砖。所以每一步都比 sha。
 *
 * 四种"下不了"分别验（docs/api.md §14 刻意不合并它们）：
 *   1. kind=other + present=0（sha256sums / profiles.json / bom.cdx.json）→ 真构建里天然就有；
 *   2. 保留策略清理（artifacts_kept=0）→ 用已有历史构建（?build= 深链接进面板）；
 *   3. 名字非法（../）→ 真请求打到后端，验它 400；
 *   4. 页面加载之后文件才被清掉（按钮还是亮的）→ 用 page.route 造一个后端原文的 409，
 *      验前端把 message 显示出来。这条不造假数据、不动后端目录，只替换这一次响应。
 */
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { setTimeout as sleep } from 'node:timers/promises'

import { BASE, focusShot, openPage, pageApiError, pageImport, report, selectCombo, shot, srcQ } from './helpers.mjs'

const API = process.env.E2E_API ?? 'http://127.0.0.1:8080'
const VERSION = '25.12.2'
// 故意发的请求要提前登记，否则会被“全程无非预期 4xx”这道门抢下来。
// 只登记“我们主动发的那几条”（名字非法 / 清单里没这个名字 / 已清理的旧构建），
// 真下载那几条失败依旧会被报出来 —— 不然这道门就等于没关。
const EXTRA_FAIL = [
  /(artifacts\/\.\.%2f|etc%2fpasswd)/i, // 非法名字（%2f 可能被浏览器改成 %2F，所以不区分大小写）
  /\/artifacts\/nope\.bin$/,
  /\/artifacts\/immortalwrt-does-not-exist\.bin$/,
]

const ok = { v: true }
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

function sha256Of(buf) {
  return createHash('sha256').update(buf).digest('hex')
}

async function waitStatus(id, want, timeout) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    const { body } = await apiGet(`/api/builds/${id}`)
    if (body && body.status === want) return body
    if (body && (body.status === 'failed' || body.status === 'interrupted')) {
      throw new Error(`构建 ${id} 变成 ${body.status}：[${body.err_code}] ${String(body.err_text).replace(/\s+/g, ' ').slice(0, 160)}`)
    }
    await sleep(4000)
  }
  throw new Error(`构建 ${id} 在 ${timeout / 1000}s 内没到 ${want}`)
}

const { browser, page, problems } = await openPage({ expectedFailures: EXTRA_FAIL })

try {
  // ---------- 0. 前提：后端 + vite 都活着 ----------
  const health = await apiGet('/api/health')
  if (!health.body?.ok) throw new Error(`后端 ${API} 不通`)
  const viaProxy = await fetch(`${BASE}/api/health`).then((r) => r.json()).catch(() => null)
  if (!viaProxy?.ok) throw new Error(`前端 ${BASE} 或它的 /api 代理不通（vite 没起？）`)
  log(`前提：后端 ${API} 与前端 ${BASE}（/api 代理）都活着`)

  // 留着做"已被保留策略清理"用例的历史构建
  const list = await apiGet(`/api/builds?${srcQ('limit=50')}`)
  const pruned = list.body?.builds?.find((b) => !b.artifacts_kept && b.status === 'succeeded')
  if (!pruned) throw new Error('历史里找不到 artifacts_kept=false 的构建，409（已清理）这一档没法验')
  // 这一条只封“那条已清理旧构建的产物接口”：它的按钮在 UI 里全置灰，
  // 所以对它发请求的只有脚本自己，不会顺手把新构建的下载失败也盖掉
  EXTRA_FAIL.push(new RegExp(`/api/builds/${pruned.id}/artifacts/`))
  log(`历史里可用于"产物已清理"的构建：${pruned.id}（记录 ${pruned.artifact_count} 条，文件已删）`)

  // ---------- 1. 真构建：25.12.2 / ath79 / generic / 8dev_carambola2 + curl htop ----------
  await page.goto(BASE, { waitUntil: 'networkidle' })
  await selectCombo(page, { version: VERSION })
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
  log('组合选好并加了 curl、htop（manifest 要拿这两个包当证据）')

  await page.getByTestId('build-submit').click()
  await page.getByTestId('build-id').waitFor({ timeout: 20_000 })
  const buildId = (await page.getByTestId('build-id').innerText()).trim()
  log(`提交成功：${buildId}`)

  // 后端从构建一开始就把官方清单里的名字插成 present=0（artifact.rs seed()）。
  // 所以跑着的时候出表格 = 每行都写"没有产出"，用户会以为构建挂了。这条是设计约束，要盯着。
  await page.getByTestId('artifact-panel').waitFor({ timeout: 10_000 })
  const emptyWhileRunning = await page.getByTestId('artifact-empty').innerText().catch(() => '')
  ok.v &=
    (await page.getByTestId('artifact-row').count()) === 0 && (await emptyWhileRunning).includes('构建还没结束')
      ? log('构建进行中：产物区只说"还没结束"，没有把 seed() 的空行摆成"没有产出"')
      : fail('构建进行中产物区就摆出了产物行（seed() 的 present=0 行会被读成构建失败）')
  await focusShot(page, 'artifact-panel', '09-artifact-running.png')

  const detail = await waitStatus(buildId, 'succeeded', 900_000)
  log(`构建成功，用时 ${detail.summary?.duration_secs} s；manifest 里 ${detail.summary?.manifest_packages} 个包`)

  // 面板自己每 4s 轮详情，等它把表格刷出来
  await page.getByTestId('artifact-row').first().waitFor({ timeout: 60_000 })
  await sleep(1000)

  // ---------- 2. 行内容：类型 / 文件系统 / 大小 / sha256 / 官方原件 / 不可下载的原因 ----------
  const rowInfo = []
  const trs = page.getByTestId('artifact-row')
  const n = await trs.count()
  for (let i = 0; i < n; i++) {
    const tr = trs.nth(i)
    rowInfo.push({
      name: await tr.getAttribute('data-name'),
      kind: await tr.getAttribute('data-kind'),
      origin: await tr.getAttribute('data-origin'),
      present: await tr.getAttribute('data-present'),
      sha: await tr.locator('[data-testid="artifact-sha"]').getAttribute('data-sha256'),
      text: (await tr.innerText()).replace(/\s+/g, ' '),
      officialBadge: (await tr.locator('[data-testid="artifact-official"]').count()) > 0,
      note: (await tr.locator('[data-testid="artifact-note"]').count()) > 0 ? (await tr.locator('[data-testid="artifact-note"]').innerText()).trim() : '',
      canClick: (await tr.locator('[data-testid="artifact-download"]').count()) > 0,
      disabled: (await tr.locator('[data-testid="artifact-download-disabled"]').count()) > 0,
    })
  }
  const byKind = Object.fromEntries(rowInfo.map((r) => [r.kind, r]))
  log(`产物区 ${n} 行：${rowInfo.map((r) => `${r.kind}/${r.origin}/present=${r.present}`).join(' ')}`)

  // 顺序也是产品决定：要刷的那个排第一，manifest 第二，ImageBuilder 的中间文件排最后
  ok.v &= rowInfo[0]?.kind === 'sysupgrade'
    ? log('第一行就是 sysupgrade（要刷的那个排在最前）')
    : fail(`首行不是 sysupgrade，而是 ${rowInfo[0]?.kind}`)

  const sys = byKind.sysupgrade
  ok.v &= sys && sys.present === '1' && sys.origin === 'build' && sys.canClick && /^[0-9a-f]{64}$/.test(sys.sha ?? '')
    ? log(`sysupgrade 可下载，sha256 完整 64 位：${sys.sha.slice(0, 12)}…${sys.sha.slice(-6)}`)
    : fail(`sysupgrade 行不对：${JSON.stringify(sys).slice(0, 220)}`)
  ok.v &= /\.(bin)$/.test(sys?.name ?? '') && /squashfs/.test(sys?.text ?? '')
    ? log(`sysupgrade 名字与文件系统列：${sys.name} · squashfs`)
    : fail(`sysupgrade 的名字或文件系统列不对：${sys?.text?.slice(0, 160)}`)

  const man = byKind.manifest
  ok.v &= man && man.present === '1' && man.canClick
    ? log('manifest 可下载（它是"包到底装没装进去"的唯一凭据）')
    : fail(`manifest 行不对：${JSON.stringify(man).slice(0, 220)}`)

  const ker = byKind.kernel
  ok.v &= ker && ker.origin === 'official' && ker.officialBadge
    ? log(`initramfs-kernel.bin 标成"官方原件"：${ker.note.slice(0, 46)}…`)
    : fail(`kernel 行没标官方原件：${JSON.stringify(ker).slice(0, 220)}`)
  ok.v &= /没有你选的包/.test(ker?.note ?? '')
    ? log('官方原件的说明里讲清了"里面没有你选的包/配置"')
    : fail(`官方原件说明没讲清后果：${ker?.note}`)

  const others = rowInfo.filter((r) => r.kind === 'other')
  ok.v &= others.length > 0 && others.every((r) => r.present === '0' && r.disabled && /官方发布清单/.test(r.note))
    ? log(`不可下载的 ${others.length} 个中间文件（${others.map((r) => r.name).join('、')}）都有"名字不在官方发布清单里"的说明，按钮置灰`)
    : fail(`kind=other 行的提示不对：${JSON.stringify(others.map((r) => r.note)).slice(0, 260)}`)

  ok.v &= !(await page.getByTestId('artifact-panel').innerText()).includes('undefined') && !(await page.getByTestId('artifact-panel').innerText()).includes('null')
    ? log('产物区文案里没有 undefined / null 漏出来')
    : fail('产物区把 undefined 或 null 显示出来了')
  await focusShot(page, 'artifact-panel', '09-artifact-list.png')

  // ---------- 3. 真下载 + 真算 sha256（三个文件都算） ----------
  const targets = [
    { row: sys, label: 'sysupgrade' },
    { row: man, label: 'manifest' },
    { row: ker, label: 'initramfs（官方原件）' },
  ]
  for (const { row, label } of targets) {
    // 不写死"三件一定能点"：initramfs 那件是官方代抓，官方站此刻不让抓就 present=0、按钮不出现。
    // 那是上游链路的问题，不该让整条走查卡在"等一个不存在的按钮"上（P4 实测遇到过一次）。
    if (!(await page.locator(`[data-testid="artifact-download"][data-name="${row.name}"]`).count())) {
      log(`（${label} 这次 present=0：官方代抓没成功或本次没产出，跳过 sha 对账，行内说明已在上面验过）`)
      continue
    }
    const dl = page.waitForEvent('download', { timeout: 120_000 })
    await page.locator(`[data-testid="artifact-download"][data-name="${row.name}"]`).click()
    const download = await dl
    const path = await download.path()
    if (!path) throw new Error(`${label} 下载没落盘`)
    const bytes = readFileSync(path)
    const got = sha256Of(bytes)
    // 三方对账：落盘文件算出来的 / 页面上那一列 / 后端下载接口的 X-Sha256 头
    const head = await apiGet(`/api/builds/${buildId}/artifacts/${row.name}`)
    const apiSha = head.headers['x-sha256'] ?? head.headers['xSha256']
    ok.v &= got === row.sha
      ? log(`${label}：落盘 sha256 == 页面显示（${got.slice(0, 12)}…，${bytes.length} 字节，文件名 ${download.suggestedFilename()}）`)
      : fail(`${label}：落盘 sha256 ${got} != 页面 ${row.sha}`)
    ok.v &= head.status === 200 && apiSha === got
      ? log(`${label}：后端 X-Sha256 与本地算出来的一致（下载接口大小头 ${head.headers['x-artifact-size']}）`)
      : fail(`${label}：后端 X-Sha256 ${apiSha} 与本地 ${got} 不一致（HTTP ${head.status}）`)
    if (label === 'manifest') {
      const text = bytes.toString('utf8')
      ok.v &= /\bcurl\b/.test(text) && /\bhtop\b/.test(text)
        ? log('manifest 内容里确实有 curl 和 htop —— 页面选的包真进了固件')
        : fail(`manifest 里找不到 curl / htop：${text.slice(0, 120)}`)
    }
    if (label.startsWith('initramfs')) {
      const official = detail.summary?.official_reference_artifacts ?? []
      ok.v &= official.includes(row.name)
        ? log('initramfs 出现在 summary.official_reference_artifacts 里（官方代抓，不是本地做的）')
        : fail(`summary 里没把 initramfs 记成官方代抓：${JSON.stringify(official)}`)
    }
  }
  await focusShot(page, 'artifact-panel', '09-artifact-downloaded.png')

  // 页面自己算 sha256 的对账提示（127.0.0.1 是安全上下文，crypto.subtle 可用）
  const notes = await page.getByTestId('artifact-download-note').allInnerTexts()
  ok.v &= notes.length >= 2 && notes.every((t) => t.includes('sha256') && !/对不上/.test(t))
    ? log(`下载后页面上的对账话术：${notes[0].slice(0, 60)}…`)
    : fail(`下载后没有 sha256 对账提示：${JSON.stringify(notes).slice(0, 200)}`)

  // sha256 一键复制：表里那串是省略过的，复制必须给完整 64 位。
  // 无头 Chromium 里“读回剪贴板”需要权限（这个上下文不给），所以改盯“应用交给 clipboard 的那个字符串”：
  // 比的就是应用手里的那串，不是浏览器存进去的串，这一点要算清楚。
  const clip = await page.evaluate(async (name) => {
    const calls = []
    if (!navigator.clipboard) Object.defineProperty(navigator, 'clipboard', { value: {}, configurable: true })
    const orig = navigator.clipboard.writeText?.bind(navigator.clipboard)
    navigator.clipboard.writeText = async (t) => {
      calls.push(t)
      if (orig) await orig(t)
    }
    document.querySelector(`[data-testid="artifact-copy"][aria-label*="${name}"]`)?.click()
    await new Promise((r) => setTimeout(r, 400))
    return calls
  }, sys.name)
  const copiedShown = (await page.getByTestId('artifact-copied').count()) > 0
  ok.v &= clip.length === 1 && clip[0] === sys.sha && copiedShown
    ? log(`sha256 复制按钮交给剪贴板的是完整 64 位（不是省略号那截），并显示“已复制”`)
    : fail(`复制按钮不对：拿到 ${JSON.stringify(clip).slice(0, 120)}，应为 ${sys.sha}；“已复制”提示=${copiedShown}`)

  // ---------- 4. 409（保留策略已清理）：用历史构建 + ?build= 深链接 ----------
  await page.goto(`${BASE}/?build=${pruned.id}`, { waitUntil: 'networkidle' })
  await page.getByTestId('artifact-pruned').waitFor({ timeout: 20_000 })
  const prunedText = await page.getByTestId('artifact-pruned').innerText()
  const prunedRows = await page.getByTestId('artifact-row').count()
  const prunedDisabled = await page.getByTestId('artifact-download-disabled').count()
  ok.v &= /保留策略/.test(prunedText) && prunedRows > 0 && prunedDisabled === prunedRows
    ? log(`产物已清理的构建（${pruned.id}）：横幅说明"记录与日志还在，要文件请重新构建"，${prunedDisabled}/${prunedRows} 行按钮全部置灰`)
    : fail(`已清理构建的提示不对：横幅="${prunedText.slice(0, 80)}" 行 ${prunedRows} 置灰 ${prunedDisabled}`)
  // 面板顶上只会显示"已经回来的那一条"，所以等到它等于目标 id 才算切过去（新详情还在飞时不读）
  await page.getByTestId('artifact-build-id').filter({ hasText: pruned.id }).waitFor({ timeout: 30_000 })
  ok.v &= (await page.getByTestId('artifact-build-id').innerText()).trim() === pruned.id
    ? log('?build=<id> 深链接能把产物区指向任意一条历史构建')
    : fail('?build= 深链接没生效')
  const prunedNotes = await page.getByTestId('artifact-note').allInnerTexts()
  ok.v &= prunedNotes.every((t) => /保留策略/.test(t))
    ? log('已清理构建的每一行各自也写了"文件已按保留策略清理"')
    : fail(`已清理构建的行内文案不统一：${JSON.stringify(prunedNotes).slice(0, 200)}`)
  await focusShot(page, 'artifact-panel', '09-artifact-pruned.png')

  // ---------- 5. 真请求后端：非法名字 400 与 present=0 的 404，文案必须不同 ----------
  // 这里不 import 前端源模块：那只有 vite dev 才有 /src/**，对着二进制内嵌的产物会整条崩。
  // 要验的是"后端三种下不了的情形给出不同状态码和不同说法"，直接在页面上打接口就够了；
  // 有源模块时（dev）再顺手对一遍前端 fetchArtifact 抛出的形状是否同构。
  const badUrl = `/api/builds/${buildId}/artifacts/..%2f..%2fetc%2fpasswd`
  const codes = {
    bad: await pageApiError(page, badUrl),
    unknown: await pageApiError(page, `/api/builds/${buildId}/artifacts/nope.bin`),
    // 这条构建的产物清单里没这个名字
    missingRow: await pageApiError(page, `/api/builds/${buildId}/artifacts/immortalwrt-does-not-exist.bin`),
  }
  const artMod = await pageImport(page, '/src/lib/artifacts.ts')
  if (artMod) {
    const viaModule = await page.evaluate(async (url) => {
      const m = await import('/src/lib/artifacts.ts')
      try {
        await m.fetchArtifact({ name: 'x', url })
        return { status: 200, message: '（下载成功）' }
      } catch (e) {
        return { status: e.status, code: e.code, message: e.message }
      }
    }, badUrl)
    ok.v &= viaModule.status === codes.bad.status && viaModule.message === codes.bad.message
      ? log('前端 fetchArtifact 抛的 status/message 与裸请求一致（错误不用在前端二次翻译）')
      : fail(`前端 fetchArtifact 与裸请求不一致：${JSON.stringify({ viaModule, bare: codes.bad }).slice(0, 240)}`)
  } else {
    log('（内嵌产物里没有 /src 源模块：fetchArtifact 那一层的比对只在 vite dev 下做，错误语义已直接对着后端验）')
  }

  ok.v &= codes.bad.status === 400 && /不合法/.test(codes.bad.message)
    ? log(`非法名字（../）→ HTTP ${codes.bad.status}：${codes.bad.message}`)
    : fail(`非法名字没拿到 400：${JSON.stringify(codes.bad).slice(0, 200)}`)
  ok.v &= codes.missingRow.status === 404 && /产物清单里没有/.test(codes.missingRow.message)
    ? log(`清单里没这个名字 → HTTP ${codes.missingRow.status}：${codes.missingRow.message}`)
    : fail(`清单里没有的名字没拿到 404（要和"没这个构建"分开）：${JSON.stringify(codes.missingRow).slice(0, 200)}`)
  ok.v &= codes.bad.message !== codes.missingRow.message
    ? log('400（名字非法）与 404（这个构建没这个产物）是两句话，没合并成"下载失败"')
    : fail('400 和 404 的文案撞成同一句')

  // 保留策略那条 409 用真后端拿（已清理的历史构建）
  const prunedLiveUrl = await page.evaluate(async (id) => {
    const d = await fetch(`/api/builds/${id}`).then((r) => r.json())
    return d.artifacts.find((a) => a.present)?.url ?? null
  }, pruned.id)
  const conflict = prunedLiveUrl
    ? await pageApiError(page, prunedLiveUrl)
    : { status: 0, message: '（这条历史构建连 present=1 的行都没有）' }
  ok.v &= conflict.status === 409 && /保留策略/.test(conflict.message)
    ? log(`已清理产物真去下载 → HTTP ${conflict.status}：${conflict.message}`)
    : fail(`已清理产物没拿到 409：${JSON.stringify(conflict).slice(0, 200)}`)

  // present=0 的两种 origin（官方没抓到 / 这次没产出）与 kind=other 必须是三句不同的话
  // 这一段调的是前端自己的 artifactView，只有 vite dev 能 import 到源模块；
  // 内嵌产物下跳过，但页面上每一行的行内文案已按真构建逐行验过（上面几步）。
  if (artMod) {
    const views = await page.evaluate(async () => {
      const m = await import('/src/lib/artifacts.ts')
      const base = { filesystem: '', size: 1, sha256: '', present: false, url: '/x' }
      return {
        officialMiss: m.artifactView({ ...base, name: 'o.bin', kind: 'kernel', origin: 'official' }, true),
        buildMiss: m.artifactView({ ...base, name: 'b.bin', kind: 'sysupgrade', origin: 'build' }, true),
        extra: m.artifactView({ ...base, name: 'sha256sums', kind: 'other', origin: 'build' }, true),
        pruned: m.artifactView({ ...base, name: 'p.bin', kind: 'sysupgrade', origin: 'build' }, false),
      }
    })
    const notes4 = [views.officialMiss.note, views.buildMiss.note, views.extra.note, views.pruned.note]
    ok.v &= new Set(notes4).size === 4 && notes4.every((t) => t && !t.includes('下载失败'))
      ? log(`present=0 / 已清理 四种情形各有各的说法：${notes4.map((t) => t.slice(0, 14) + '…').join(' | ')}`)
      : fail(`"下不了"的文案被合并了：${JSON.stringify(notes4).slice(0, 300)}`)
  } else {
    log('（内嵌产物：artifactView 的四种文案比对只在 vite dev 下做，页面上真构建的行内文案已逐行验过）')
  }

  // ---------- 6. 兜底：页面加载之后文件才没了（按钮还亮着）→ 前端要把后端原文显示出来 ----------
  // 只拦截这一条 URL，用后端真实的 409 响应体；不改后端、不动 data/builds 目录。
  // “预期失败”只在这一段里放开（EXTRA_FAIL 就是 openPage 里用的那个数组实例），
  // 不然上面那几次真下载真的 4xx 会被一并放过去。
  const mockPattern = new RegExp(`artifacts/${sys.name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`)
  EXTRA_FAIL.push(mockPattern)
  // 上一段把页面开到了历史构建上，先把产物区换回这条新构建（按钮得在页面上才点得到）
  await page.goto(`${BASE}/?build=${buildId}`, { waitUntil: 'networkidle' })
  await page.locator(`[data-testid="artifact-download"][data-name="${sys.name}"]`).waitFor({ timeout: 20_000 })
  await page.route(`**/api/builds/${buildId}/artifacts/${sys.name}`, (route) =>
    route.fulfill({
      status: 409,
      contentType: 'application/json',
      body: JSON.stringify({ error: { code: 'invalid_request', detail: null, message: `${sys.name} 的产物文件已按保留策略清理（记录与日志还在），需要的话请重新构建` } }),
    }),
  )
  await page.locator(`[data-testid="artifact-download"][data-name="${sys.name}"]`).click()
  await page.getByTestId('artifact-download-error').waitFor({ timeout: 15_000 })
  const errText = await page.getByTestId('artifact-download-error').innerText()
  ok.v &= /HTTP 409/.test(errText) && /保留策略/.test(errText)
    ? log(`文件在页面加载之后才没了：按钮旁边直接显示后端原文（${errText.slice(0, 70)}…），不是一个点了没反应的按钮`)
    : fail(`409 没有显示在行内：${errText.slice(0, 160)}`)
  await page.unroute(`**/api/builds/${buildId}/artifacts/${sys.name}`)
  EXTRA_FAIL.splice(EXTRA_FAIL.indexOf(mockPattern), 1)
  await focusShot(page, 'artifact-panel', '09-artifact-409.png')

  const file = await shot(page, '09-artifacts-full.png')
  ok.v &= report('09 产物下载', problems)
  console.log(`构建：${buildId} · 已清理的历史构建：${pruned.id}`)
  console.log(`截图：${file}`)
} catch (e) {
  console.log(`✗ 脚本异常：${e?.stack ?? e}`)
  ok.v = false
} finally {
  await browser.close()
}

process.exit(ok.v ? 0 : 1)
