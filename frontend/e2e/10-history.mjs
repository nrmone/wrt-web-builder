/**
 * 3.10 构建历史 + 本地草稿。
 *
 * 跑法（脚本不重启后端，只要求后端和 vite 活着；构建机凭据在后端进程的环境里）：
 *   node frontend/e2e/10-history.mjs
 *
 * 为什么要真提交两条：队列位次（`queue_position`）是后端现算、不写回的。
 * 不真排队就只能看到"前端自己写了个第 2 位"，而这件事正是最容易写错的地方 ——
 * 位次在第一条跑完之后会从"排队第 N 位"变成没有位次，脚本要看到这一变。
 *
 * 草稿那条也真验：填一半 → 刷新 → 内容还在；并且真读 localStorage 确认
 * 三类口令不在里面（口令存浏览器 = 把后端刚清掉的东西又摆回更容易读的地方）。
 *
 * 「清除历史」只走到**取消**（见第 6b 段）：这个脚本跑的是真构建，
 * 真清会把后面几条断言的素材删掉。真清那一条在 14-dual-source.mjs 第 5b 段
 * （那里自带数据副本，清坏了无所谓）。
 */
import { setTimeout as sleep } from 'node:timers/promises'

import { BASE, focusShot, openPage, report, selectCombo, shot, srcQ } from './helpers.mjs'

const API = process.env.E2E_API ?? 'http://127.0.0.1:8080'
// 草稿按下载源分开存（0.3.0 起改名前的老键 iwrt.draft.v1 已完全失效，见 14 脚本第 2 段）
const DRAFT_KEY = 'wrt.draft.immortalwrt.v1'
const OTHER_DRAFT_KEY = 'wrt.draft.openwrt.v1'
const PW = 'draft-secret-$9-x' // 含 $：既验它被填进去了，也验草稿里搜不到它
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
  return { status: r.status, body: await r.json().catch(() => null) }
}

/** 确认框有没有把"另一页不动"说出来（两页长得一样，不说清边界用户不敢点） */
function dlgMentionsOtherSource(text) {
  return /OpenWrt/.test(text) && /不动|不受影响|一条不动/.test(text)
}

async function waitStatus(id, want, timeout) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    const { body } = await apiGet(`/api/builds/${id}`)
    if (body && body.status === want) return body
    if (body && (body.status === 'failed' || body.status === 'interrupted')) {
      throw new Error(`${id} 变成 ${body.status}：[${body.err_code}] ${String(body.err_text).replace(/\s+/g, ' ').slice(0, 160)}`)
    }
    await sleep(4000)
  }
  throw new Error(`${id} 在 ${timeout / 1000}s 内没到 ${want}`)
}

/** 历史表里某一行的文本（按 data-id 定位，不靠行序：列表会随新构建变） */
async function rowText(id) {
  const tr = page.getByTestId('history-row').filter({ has: page.locator(`[data-testid="history-open"][data-id="${id}"]`) })
  return (await tr.innerText()).replace(/\s+/g, ' ')
}

const { browser, page, problems } = await openPage({ allowSseNoise: true })

try {
  const health = await apiGet('/api/health')
  if (!health.body?.ok) throw new Error(`后端 ${API} 不通`)
  const front = await fetch(`${BASE}/api/health`).then((r) => r.json()).catch(() => null)
  if (!front?.ok) throw new Error(`前端 ${BASE} 或它的 /api 代理不通（vite 没起？）`)
  log(`前提：后端 ${API} 与前端 ${BASE}（/api 代理）都活着`)

  // ---------- 1. 草稿：填一半 → 刷新 → 还在；口令不在草稿里 ----------
  await page.goto(BASE, { waitUntil: 'networkidle' })
  await selectCombo(page, { version: '25.12.2' })
  await page.getByTestId('package-combo').click()
  const pkgInput = page.getByPlaceholder(/输入包名关键字/)
  await pkgInput.waitFor({ timeout: 10_000 })
  await pkgInput.type('curl', { delay: 25 })
  await page.getByTestId('package-option-curl').click()
  await page.keyboard.press('Escape')
  await page.getByTestId('pkg-chip-curl').waitFor({ timeout: 20_000 })

  await page.getByTestId('net-lan-ip').fill('192.168.9.9')
  await page.getByTestId('net-hostname').fill('draft-host')
  const sw = page.getByTestId('net-pppoe-enabled')
  if ((await sw.getAttribute('aria-checked')) !== 'true') await sw.click()
  await page.getByTestId('net-pppoe-username').fill('draft-user@isp')
  await page.getByTestId('net-root-password').fill(PW)
  await page.getByTestId('draft-note').waitFor({ timeout: 10_000 })
  const note1 = await page.getByTestId('draft-note').innerText()
  ok.v &= /已自动存在这台电脑的浏览器里/.test(note1) && /口令不存草稿/.test(note1)
    ? log(`草稿提示写明了存哪儿、以及"三类口令不存草稿"：${note1.slice(0, 70)}…`)
    : fail(`草稿提示不清楚：${note1.slice(0, 160)}`)

  const stored = await page.evaluate((k) => localStorage.getItem(k), DRAFT_KEY)
  // 只查现在真有的那两类口令：无线口令字段（"key"）随无线配置一起下线了，
  // 留着它这条会永远假失败 —— 而且因为跑的人常接 `| tail`，退出码被管道吃掉，
  // 假失败会一路静默到下一次有人认真看输出。
  ok.v &= stored && !stored.includes(PW) && /"root_password":""/.test(stored) && /"password":""/.test(stored)
    ? log('localStorage 里确实有草稿，且两类口令字段都是空串（明文搜不到）')
    : fail(`草稿里搜到了口令或没存上：${String(stored).slice(0, 160)}`)

  await page.reload({ waitUntil: 'networkidle' })
  const back = await page.evaluate(() => ({
    lan: document.querySelector('[data-testid="net-lan-ip"]')?.value ?? null,
    host: document.querySelector('[data-testid="net-hostname"]')?.value ?? null,
    user: document.querySelector('[data-testid="net-pppoe-username"]')?.value ?? null,
    rootpw: document.querySelector('[data-testid="net-root-password"]')?.value ?? null,
    pkg: !!document.querySelector('[data-testid="pkg-chip-curl"]'),
    version: document.querySelector('[data-testid="device-summary"]')?.innerText ?? '',
  }))
  ok.v &= back.lan === '192.168.9.9' && back.host === 'draft-host' && back.user === 'draft-user@isp' && back.pkg
    ? log(`刷新后表单还在：LAN ${back.lan} / 主机名 ${back.host} / PPPoE 账号 ${back.user} / 包 curl 还在`)
    : fail(`刷新后表单丢了：${JSON.stringify(back)}`)
  ok.v &= back.rootpw === ''
    ? log('刷新后 root 口令是空的（草稿不存口令，页面上那句话就是讲这件事）')
    : fail(`刷新后 root 口令被存回来了：${back.rootpw}`)
  await focusShot(page, 'draft-line', '10-draft-restored.png')

  // ---------- 1b. 草稿按源分开：切到另一页不能把这份表单带过去 ----------
  // 两个源的版本号一模一样（都有 25.12.2），共用一份草稿就会在另一页显示出
  // "我从没填过的 LAN / 主机名 / 包"，提交后包索引对不上才发现那是另一源的表单。
  await page.getByTestId('tab-openwrt').click()
  await page.waitForTimeout(800)
  const other = await page.evaluate((k) => ({
    raw: localStorage.getItem(k),
    lan: document.querySelector('[data-testid="net-lan-ip"]')?.value ?? null,
    host: document.querySelector('[data-testid="net-hostname"]')?.value ?? null,
  }), OTHER_DRAFT_KEY)
  ok.v &= other.raw === null && other.lan === '192.168.1.1' && !other.host
    ? log('切到 OpenWrt 页：没有那份草稿（键不存在），表单是默认空值，没被另一页带过去')
    : fail(`另一页被串了：${JSON.stringify(other).slice(0, 200)}`)
  await page.getByTestId('tab-immortalwrt').click()
  await page.waitForTimeout(800)
  const backAgain = await page.evaluate(() => document.querySelector('[data-testid="net-hostname"]')?.value ?? null)
  ok.v &= backAgain === 'draft-host'
    ? log('切回 ImmortalWrt 页：这份草稿又读回来了（两页各存一份，互不覆盖）')
    : fail(`切回来表单丢了：${backAgain}`)

  // ---------- 2. 连投两条真构建：位次必须是真排队 ----------
  await page.getByTestId('build-submit').click()
  await page.getByTestId('build-id').first().waitFor({ timeout: 20_000 })
  const id1 = (await page.getByTestId('build-id').first().innerText()).trim()
  await sleep(1500)
  await page.getByTestId('build-submit').click()
  await sleep(1500)
  const ids = await page.getByTestId('build-id').allInnerTexts()
  const id2 = ids.map((t) => t.trim()).filter((t) => t !== id1)[0]
  if (!id2) throw new Error(`第二次提交没出现新的构建 id（拿到 ${JSON.stringify(ids)}）`)
  log(`投了两条：${id1}（先跑）、${id2}（应排队）`)

  // 排队那条的位次：页面写的数字必须等于后端 queue_position（现算，不是前端自己数的）
  let apiPos = null
  for (let i = 0; i < 20; i++) {
    const { body } = await apiGet(`/api/builds?${srcQ('limit=10')}`)
    const row = body?.builds?.find((b) => b.id === id2)
    if (row?.status === 'queued' && row.queue_position != null) {
      apiPos = row.queue_position
      break
    }
    await sleep(1500)
  }
  ok.v &= apiPos != null ? log(`后端给 ${id2.slice(-6)} 的现算名次：第 ${apiPos} 位`) : fail('没抓到排队那条的 queue_position')
  const posSel = `[data-testid="history-row"][data-id="${id2}"] [data-testid="history-queue-pos"]`
  await page.locator(posSel).waitFor({ timeout: 30_000 }).catch(() => null)
  const posText = await page.locator(posSel).innerText().catch(() => '')
  ok.v &= posText.includes(`排队第 ${apiPos} 位`)
    ? log(`历史里的位次就是后端那个数：${posText}`)
    : fail(`历史位次与后端不一致：页面="${posText}" 后端=第 ${apiPos} 位`)
  let queueBadge = ''
  let snapQueue = null
  for (let i = 0; i < 10; i++) {
    queueBadge = await page.getByTestId('history-queue').innerText()
    snapQueue = (await apiGet(`/api/builds?${srcQ('limit=10')}`)).body?.queue ?? null
    const wantRunning = snapQueue?.running?.id ?? ''
    const wantQueued = snapQueue?.queued?.length ?? 0
    const textMatches = wantRunning
      ? queueBadge.includes(wantRunning) && queueBadge.includes(`后面还排着 ${wantQueued} 个`)
      : /队列是空的|在排队/.test(queueBadge)
    if (textMatches) break
    await sleep(2000)
  }
  // 不写死“1 个”：上一轮脚本遗留的构建可能还在跑，那么“后面还排着几个”就是另一个数。
  // 比的是“页面那句摘要跟后端同一份快照说的一致”
  const q = snapQueue ?? {}
  const badgeOk = q.running
    ? queueBadge.includes(q.running.id) && queueBadge.includes(`后面还排着 ${q.queued.length} 个`)
    : (q.queued?.length ?? 0) > 0
      ? /在排队/.test(queueBadge)
      : /队列是空的/.test(queueBadge)
  ok.v &= badgeOk
    ? log(`页头队列快照与后端同一份快照一致（读 queue.running/queue.queued，不是扫列表数的）：${queueBadge}`)
    : fail(`队列快照与后端不一致：页面="${queueBadge}" 后端=${JSON.stringify(q)}`)
  await focusShot(page, 'history-panel', '10-history-queued.png')

  // ---------- 3. 列表面貌：状态 / 耗时 / "产物已清理" 标记 ----------
  await page.getByTestId('history-refresh').click()
  await sleep(1200)
  const rows = await page.getByTestId('history-row').count()
  const keptCells = await page.getByTestId('history-artifacts').allInnerTexts()
  const prunedIds = await page.evaluate(() =>
    Array.from(document.querySelectorAll('[data-testid="history-row"]'))
      .filter((tr) => tr.querySelector('[data-testid="history-artifacts"]')?.getAttribute('data-kept') === '0')
      .map((tr) => tr.getAttribute('data-id')),
  )
  const statuses = await page.getByTestId('history-status').allInnerTexts()
  ok.v &= rows >= 3 && statuses.length === rows
    ? log(`历史表 ${rows} 行，状态列：${[...new Set(statuses.map((s) => s.trim()))].join(' / ')}`)
    : fail(`历史表不对劲：${rows} 行 / 状态 ${statuses.length} 个`)
  const prunedId = prunedIds[0]
  ok.v &= prunedId && keptCells.some((t) => /产物已清理/.test(t))
    ? log(`"产物已清理"标记出现在 ${prunedIds.length} 条上（例：${prunedId}）`)
    : fail('历史里看不到"产物已清理"标记')

  // ---------- 4. 点开一条已清理的：产物区切过去、按钮置灰、说明原因 ----------
  await page.locator(`[data-testid="history-open"][data-id="${prunedId}"]`).click()
  // 要等产物区**真的切到这条**，而不是"上一条的画面还留着"：新详情在飞的时候面板顶上仍是上一条，
  // 直接读会读到上一条的 id 和上一条的按钮数量（P4 对着打包产物回归时撞上的）
  await page.getByTestId('artifact-build-id').filter({ hasText: prunedId }).waitFor({ timeout: 30_000 })
  const artId = (await page.getByTestId('artifact-build-id').innerText()).trim()
  const urlHasBuild = await page.evaluate(() => new URLSearchParams(window.location.search).get('build'))
  const disabled = await page.getByTestId('artifact-download-disabled').count()
  const enabled = await page.getByTestId('artifact-download').count()
  const prunedBanner = await page.getByTestId('artifact-pruned').innerText().catch(() => '')
  const rowNotes = await page.getByTestId('artifact-note').allInnerTexts()
  ok.v &= artId === prunedId && urlHasBuild === prunedId
    ? log(`点开历史行：产物区切到 ${artId}，URL 也写成 ?build=${prunedId}（可收藏 / 发给别人）`)
    : fail(`产物区没跟着历史走：产物区=${artId} URL=${urlHasBuild} 期望 ${prunedId}`)
  ok.v &= disabled > 0 && enabled === 0 && /保留策略/.test(prunedBanner) && rowNotes.every((t) => /保留策略/.test(t))
    ? log(`已清理的构建：${disabled} 个下载按钮全置灰，横幅和每行都写了原因（记录/日志/sha256 还在，要文件请重新构建）`)
    : fail(`已清理的构建显示不对：置灰 ${disabled} 可点 ${enabled} 横幅="${prunedBanner.slice(0, 60)}"`)
  await focusShot(page, 'artifact-panel', '10-history-pruned.png')

  // ---------- 5. 点开一条已结束的成功构建：回放完整日志 ----------
  const list = await apiGet(`/api/builds?${srcQ('limit=20')}`)
  // 挑一条"当初确实填过口令"的已结束构建：口令能不能显示成 ***，只能问后端的 secret_flags
  // （库里那三份恒为空串，这是后端的决定，前端没有别的地方可查）
  let older = null
  for (const b of list.body.builds) {
    if (b.status !== 'succeeded' || b.id === id1 || b.id === id2) continue
    const d = (await apiGet(`/api/builds/${b.id}`)).body
    const f = d?.secret_flags ?? {}
    if (d?.event_count > 0 && (f.root_password || f.pppoe_password)) {
      older = { ...b, flags: f }
      break
    }
  }
  if (!older) throw new Error('历史里没有"已结束 + 填过口令"的构建，回放与口令展示这两件事都没法验')
  log(`回放对象：${older.id}（secret_flags：root=${older.flags.root_password ? '有' : '无'} PPPoE=${older.flags.pppoe_password ? '有' : '无'}）`)
  const olderDetail = await apiGet(`/api/builds/${older.id}`)
  const wantEvents = olderDetail.body.event_count
  await page.locator(`[data-testid="history-open"][data-id="${older.id}"]`).click()
  await page.getByTestId('history-watch').waitFor({ timeout: 20_000 })
  const watchScope = page.locator('[data-testid="history-watch"]')
  await watchScope.getByTestId('build-watch').waitFor({ timeout: 20_000 })
  // 先确认回放区显示的就是目标这条（`build-id` 就是它自己顶上的构建号）。
  // 不这样做会怎样：换历史行的一瞬间，回放区可能还挂着上一条的日志行，
  // 于是"页面 357 行 / 库里 313 行"这种数字对不上其实是脚本读早了，不是产品在漏行。
  await watchScope.getByTestId('build-id').filter({ hasText: older.id }).waitFor({ timeout: 30_000 })
  // 补发要一个来回，等它把行数稳定下来（要正好等于库里的条数，多了也算不对）
  let shown = 0
  for (let i = 0; i < 12; i++) {
    shown = await watchScope.getByTestId('log-line').count()
    if (shown === wantEvents) break
    await sleep(1500)
  }
  const streamState = await watchScope.getByTestId('build-stream').getAttribute('data-state')
  const stages = await watchScope.locator('[data-testid^="log-stage-"]').count()
  const watchId = (await watchScope.getByTestId('build-id').innerText()).trim()
  ok.v &= shown === wantEvents
    ? log(`历史详情回放完整日志：页面 ${shown} 行 = 库里 ${wantEvents} 行（${older.id}）`)
    : fail(`日志回放不完整：回放区是 ${watchId}，页面 ${shown} 行 / 库里 ${wantEvents} 行（期望 ${older.id}）`)
  ok.v &= stages >= 3 && streamState === 'closed'
    ? log(`回放里按阶段分组 ${stages} 段，日志流状态=${streamState}（结束的构建不挂着连接）`)
    : fail(`回放状态不对：分组 ${stages} 段，流=${streamState}`)
  const watchText = await watchScope.innerText()
  const secretRow = await page.getByTestId('history-detail').innerText()
  const flagsLine = (secretRow.split('\n').find((l, i, a) => a[i - 1] === '口令') ?? '').trim()
  const wantFlags = [
    older.flags.root_password ? 'root ***（已设置，不保存）' : 'root 未设置',
    older.flags.pppoe_password ? 'PPPoE ***' : 'PPPoE 无口令',
  ]
  const flagMiss = wantFlags.filter((t) => !flagsLine.includes(t))
  ok.v &= flagMiss.length === 0 && /不能从历史回填/.test(secretRow)
    ? log(`历史摘要的口令列与后端 secret_flags 一致（"${flagsLine}"），并写明"不能从历史回填，重新构建要重填"`)
    : fail(`历史摘要的口令列不对：行="${flagsLine}" 应为 ${wantFlags.join(' / ')}；缺 ${flagMiss.join(', ')}`)
  const dl = await page.getByTestId('history-detail-fields').innerText()
  ok.v &= /构建成功|阶段|日志/.test(watchText) ? log('历史详情里的回放视图带阶段条与日志区（复用的是第 9 步那套组件）') : fail('历史详情回放缺阶段条/日志区')
  const want = ['坐标', '提交 / 开始 / 结束', '可选包', '第三方包', 'manifest 包数', 'ImageBuilder', '口令', '产物']
  const missing = want.filter((k) => !dl.includes(k))
  ok.v &= missing.length === 0
    ? log('历史摘要八个字段都在（坐标 / 时间 / 包 / manifest 包数 / ImageBuilder / 口令 / 产物）')
    : fail(`历史摘要缺字段：${missing.join(', ')}`)
  await focusShot(page, 'history-watch', '10-history-replay.png')

  // ---------- 6. 等两条真构建跑完：位次从"排队第 N 位"变成没有位次 ----------
  const d1 = await waitStatus(id1, 'succeeded', 900_000)
  const d2 = await waitStatus(id2, 'succeeded', 900_000)
  log(`两条都成功：${id1.slice(-6)} 用时 ${d1.summary?.duration_secs} s、${id2.slice(-6)} 用时 ${d2.summary?.duration_secs} s`)
  await page.getByTestId('history-refresh').click()
  await sleep(2000)
  const t1 = await rowText(id1)
  const t2 = await rowText(id2)
  ok.v &= /成功/.test(t1) && /成功/.test(t2) && /\d+ s/.test(t1) && /\d+ s/.test(t2)
    ? log(`历史里两条都是"成功"且带耗时：${t1.slice(0, 70)}… / ${t2.slice(0, 70)}…`)
    : fail(`跑完之后历史不对劲：${t1.slice(0, 120)} / ${t2.slice(0, 120)}`)
  const posAfter = await page.evaluate((ids2) => {
    const out = []
    for (const tr of document.querySelectorAll('[data-testid="history-row"]')) {
      if (!ids2.includes(tr.getAttribute('data-id'))) continue
      out.push(tr.querySelector('[data-testid="history-queue-pos"]')?.innerText ?? '无位次')
    }
    return out
  }, [id1, id2])
  ok.v &= posAfter.length === 2 && posAfter.every((t) => t === '无位次')
    ? log('跑完之后位次列空了（名次是现算的，不在队列里就没有名次）—— 不是把旧位次钉在页面上')
    : fail(`位次没随队列变化：${JSON.stringify(posAfter)}`)
  const queueBadge2 = await page.getByTestId('history-queue').innerText()
  ok.v &= /队列是空的/.test(queueBadge2) ? log(`跑完之后队列快照：${queueBadge2}`) : fail(`队列快照没收尾：${queueBadge2}`)
  await focusShot(page, 'history-panel', '10-history-done.png')

  // ---------- 6b. 「清除历史」按钮与确认框（只走到取消，不真清） ----------
  // 这一段钉的是**历史面板这一层**的接线：按钮在不在、点开有没有把数字摆出来、
  // 取消是不是真的一位都没动。数字对不对、清完另一页还在不在，由 14-dual-source 第 5b 段管。
  // 不在这里真清的理由见文件头：这个脚本的素材是刚跑出来的两条真构建。
  {
    const rowsBefore = await page.locator('[data-testid="history-row"]').count()
    ok.v &= (await page.getByTestId('history-clear').count()) === 1
      ? log('历史卡片右上角有「清除历史」')
      : fail('历史卡片上没有「清除历史」按钮')
    await page.getByTestId('history-clear').click()
    await page.getByTestId('history-clear-dialog').waitFor({ timeout: 10_000 })
    await page.getByTestId('history-clear-preview').waitFor({ timeout: 15_000 })
    const pv = await page.getByTestId('history-clear-preview').innerText()
    // 数字必须是后端现算的：这里只断言"摆出来了且不是空的"，具体数值对不对由 14 那条跟磁盘对
    ok.v &= /\d+ 条/.test(pv) && pv.includes('不能复盘')
      ? log(`确认框摆出了会删掉什么：${pv.replace(/\s+/g, ' ').slice(0, 70)}…`)
      : fail(`确认框里的预览不对：${pv.replace(/\s+/g, ' ').slice(0, 160)}`)
    ok.v &= (await page.getByTestId('history-clear-ib').isChecked()) === false
      ? log('工具链缓存那个勾默认不勾（删了下次要重下约 120 MB，得用户显式点头）')
      : fail('工具链缓存默认被勾上了')
    ok.v &= dlgMentionsOtherSource(await page.getByTestId('history-clear-dialog').innerText())
      ? log('确认框写清了"只清这一页，另一页不动"')
      : fail('确认框没说清边界')
    await page.getByTestId('history-clear-cancel').click()
    await page.waitForTimeout(600)
    const rowsAfter = await page.locator('[data-testid="history-row"]').count()
    ok.v &= (await page.getByTestId('history-clear-dialog').count()) === 0 && rowsAfter === rowsBefore
      ? log(`点「算了」关掉，${rowsBefore} 条历史一条没少（取消不是"半清"）`)
      : fail(`取消之后不对劲：对话框还在=${(await page.getByTestId('history-clear-dialog').count()) > 0} 行数 ${rowsBefore}→${rowsAfter}`)
  }

  // ---------- 7. 清草稿 ----------
  await page.getByTestId('draft-clear').click()
  await sleep(800)
  const cleared = await page.evaluate((k) => ({
    raw: localStorage.getItem(k),
    lan: document.querySelector('[data-testid="net-lan-ip"]')?.value,
    host: document.querySelector('[data-testid="net-hostname"]')?.value,
    rootpw: document.querySelector('[data-testid="net-root-password"]')?.value,
    pkg: !!document.querySelector('[data-testid="pkg-chip-curl"]'),
    note: document.querySelector('[data-testid="draft-note"]')?.innerText,
  }), DRAFT_KEY)
  ok.v &= cleared.raw === null && cleared.lan === '192.168.1.1' && !cleared.host && !cleared.rootpw && !cleared.pkg && /还没有草稿/.test(cleared.note ?? '')
    ? log('清草稿：localStorage 键删了，表单回到默认（LAN 192.168.1.1、包清空、口令空的）')
    : fail(`清草稿不彻底：${JSON.stringify(cleared).slice(0, 240)}`)

  const file = await shot(page, '10-history-full.png')
  ok.v &= report('10 构建历史 + 草稿', problems)
  console.log(`构建：${id1}、${id2} · 回放用的历史构建：${older.id}`)
  console.log(`截图：${file}`)
} catch (e) {
  console.log(`✗ 脚本异常：${e?.stack ?? e}`)
  ok.v = false
} finally {
  await browser.close()
}

// 明确打一行总结：跑的人经常接 `| tail`，退出码会被管道吃掉，
// 没有这一行时"有问题"和"全通过"在输出里长得一模一样（这次改双源就撞上过一次）。
console.log(ok.v ? '\n全部通过' : '\n有问题，见上面的 ✗')

process.exit(ok.v ? 0 : 1)
