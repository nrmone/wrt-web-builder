/**
 * 第 7 步：镜像格式面板。
 * 跑法：node e2e/12-image-formats.mjs
 *
 * 要验的十件事：
 * 1. 面板位置与默认值：在第 6 步（网络）与第 8 步（配方）之间；引导两项 + squashfs 默认开，其余关；
 * 2. **引导开关按机型**（与后端 `build/imagefmt.rs::boot_effect` 同一张表）：
 *    - ath79 / armsr：两项都置灰（点下去状态不变），且**两个都关也不再报错**（前端无红字、后端不因它打回）；
 *    - x86：两项都可点，两个都关才 blocked + 后端 400（x86 文案）；
 *    - loongarch64：只有 UEFI 可点（BIOS 置灰），取消 UEFI → blocked + 后端 400，文案点名 UEFI；
 * 3. 置灰**不改 spec 里已存的值**（老配方存过 true 就灰着显示“开”，刷新后仍是“开”）；
 * 4. 格式组全关：前端红字 + 后端 400（这一组与机型无关）；
 * 5. 勾上 ext4 + targz 后 gate 回 ok，提交前摘要里出现这两项（无效引导项会标「本机型无效」）；
 * 6. 根分区大小（三态）：默认滑块开 + 300；所用格式用到它才可编辑，只勾 ISO/targz 时两者都置灰；
 *    关掉滑块只置灰输入框；填 100 → 红字 + 后端 400 同 field/code；送 null 不得 500；
 *    填了值时 ath79 有「机型定义里没有这个符号」提示，loongarch64 没有（它的 Makefile 用 pad-to，真吃这个值）；
 * 7. 草稿往返：刷新后勾选与根分区大小（含“不覆盖”这一态）原样回来；
 * 8. 老数据兼容：不带 image_formats 的老 spec 存配方，后端按默认补齐再回传（含 target_rootfs_partsizes=300）；
 * 9. 机型提示：ath79 说「Kconfig 里没有这个开关（空操作）」，x86 只勾一种引导 + ISO 时提醒二级门；
 * 10. 后端与前端对同一张表的判定一致（每处都用 POST /api/builds 再验一次 field/code）。
 * 11. **根文件系统这一档按机型官方清单讲**（`data-device-fs` = `images[].filesystem`）：
 *     ath79 官方只有 squashfs → 勾 ext4 说“官方没这一路”；rockchip 两条并列 → 说“官方就出 ext4”、
 *     关 squashfs 说“ext4 补得上”；loongarch64 官方没 squashfs → 不拿 artifact_missing 吓人；
 *     根分区大小的机型提示跟着换（勾了 ext4/虚拟盘 → “一定会被读”；只勾 squashfs → 看 target 源码表）。
 *
 * ⚠ 和 07 同一纪律：只 POST 故意带错的 spec 到 /api/builds（必然 400，不会真起构建）。
 *   本脚本要验“某个组合**不再**被拦”，做法是另塞一个 `lan_ip: 'not-an-ip'`：
 *   请求仍必然 400（不会真构建），但能看清 boot 那一条在不在错误列表里。
 *   配方走 /api/recipes（存/读不发构建），测完删掉。
 */
import { BASE, SRC, openPage, report, selectCombo, shot } from './helpers.mjs'

const TS = Date.now()
const { browser, page, problems } = await openPage({ expectedFailures: [/api\/builds/, /api\/recipes/] })
let ok = true

const log = (m) => {
  console.log(`  ✓ ${m}`)
  return true
}
const fail = (m) => {
  console.log(`  ✗ ${m}`)
  ok = false
  return false
}

const gate = () => page.getByTestId('step-image-formats').getAttribute('data-gate')
const checked = (field) => page.getByTestId(`fmt-${field}`).getAttribute('data-state')
const fmtEffect = (field) => page.getByTestId(`fmt-row-${field}`).getAttribute('data-fmt-effect')
const fmtInert = (field) => page.getByTestId(`fmt-${field}`).getAttribute('data-inert')
async function setFmt(field, want) {
  const el = page.getByTestId(`fmt-${field}`)
  if ((await el.getAttribute('data-state')) === (want ? 'checked' : 'unchecked')) return
  if (await el.isDisabled()) return // 置灰的开关点不动（不要在这里等 30s 超时），由断言去判“没变”
  await el.click()
  await page.waitForTimeout(60)
}
/** 强行点一个置灰开关（绕过 Playwright 的 enabled 检查），看它会不会真的改状态 */
async function clickForce(field) {
  await page.getByTestId(`fmt-${field}`).click({ force: true, timeout: 5000 }).catch(() => {})
  await page.waitForTimeout(80)
}
const hints = () => page.getByTestId('image-format-hint').allInnerTexts()
/**
 * 等机型详情到位：`data-device-fs` = 官方 `images[].filesystem` 里那几档根文件系统。
 * 直接等“期望值”而不是等“不是 unknown”：切换机型时 useApi 会短暂留着上一台的数据，
 * 只判非 unknown 会读到上一台的集合。
 */
async function waitDeviceFs(want) {
  const el = page.getByTestId('step-image-formats')
  const deadline = Date.now() + 25000
  let got = ''
  while (Date.now() < deadline) {
    got = await el.getAttribute('data-device-fs')
    if (got === want) return got
    await page.waitForTimeout(200)
  }
  return got
}
async function ensurePartsizeOn() {
  const sw = page.getByTestId('partsize-enabled')
  if ((await sw.getAttribute('data-state')) !== 'checked') {
    await sw.click()
    await page.waitForTimeout(100)
  }
}
function baseSpec(over = {}) {
  // 与页面当前选择无关的一份合法 ath79 spec（只用来打后端，不起构建）
  // source 写在这里：这些 spec 全部 POST 给 /api/builds，而它必须有 source。
  // 有一处会把它当配方的 spec 送出去（老形状兼容那条），多出来的键后端会忽略 —— 无副作用。
  return {
    source: SRC,
    version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2',
    packages: [], thirdparty: [], pppoe: { enabled: false, username: '', password: '' },
    lan_ip: '123.123.123.123', hostname: '', root_password: '', ipv6: true,
    image_formats: {
      grub_images: true, grub_efi_images: true, iso_images: false, qcow2_images: false, vdi_images: false,
      vmdk_images: false, vhdx_images: false, target_rootfs_squashfs: true, target_rootfs_ext4fs: false, target_rootfs_targz: false,
    },
    ...over,
  }
}
async function backendAgrees(over, field, code) {
  const r = await page.request.post(`${BASE}/api/builds`, { data: baseSpec(over), headers: { 'content-type': 'application/json' } })
  const body = await r.json().catch(() => ({}))
  const errs = body?.error?.detail?.errors ?? []
  const hit = errs.find((e) => e.field === field && e.code === code)
  return r.status() === 400 && hit
    ? log(`后端对同一份 spec 回 400：[${code}] ${field}`)
    : fail(`后端没有按 ${code}/${field} 打回：HTTP ${r.status()} ${JSON.stringify(errs).slice(0, 200)}`)
}

/**
 * 验“某个组合后端**不该**按引导组打回”。塞一个 `lan_ip: 'not-an-ip'` 保证必然 400（不会真起构建），
 * 再看 boot 那条在不在。不这样做的后果：为了证明“放行”而 POST 一份合法 spec → 真起一次构建。
 */
async function backendNotBanned(coord, fmts, what) {
  const spec = baseSpec({ ...coord, lan_ip: 'not-an-ip', image_formats: { ...baseSpec().image_formats, ...fmts } })
  const r = await page.request.post(`${BASE}/api/builds`, { data: spec, headers: { 'content-type': 'application/json' } })
  const errs = (await r.json().catch(() => ({})))?.error?.detail?.errors ?? []
  const boot = errs.find((e) => e.field === 'image_formats.boot')
  const ipv4 = errs.find((e) => e.code === 'invalid_ipv4')
  return r.status() === 400 && ipv4 && !boot
    ? log(`${what}：后端不按引导组打回（只按 lan_ip 回 400，没真起构建）`)
    : fail(`${what}：后端不该按引导组拦，却得到 HTTP ${r.status()} ${JSON.stringify(errs).slice(0, 220)}`)
}

/** 验“这个组合后端该按引导组打回”，并检查文案点到机型/开关 */
async function backendBans(coord, fmts, what, msgPart) {
  const spec = baseSpec({ ...coord, image_formats: { ...baseSpec().image_formats, ...fmts } })
  const r = await page.request.post(`${BASE}/api/builds`, { data: spec, headers: { 'content-type': 'application/json' } })
  const errs = (await r.json().catch(() => ({})))?.error?.detail?.errors ?? []
  const boot = errs.find((e) => e.field === 'image_formats.boot' && e.code === 'image_format_group_empty')
  return r.status() === 400 && boot && (!msgPart || boot.message.includes(msgPart))
    ? log(`${what}：后端 400 打回，文案「${String(boot.message).slice(0, 40)}…」`)
    : fail(`${what}：后端没按预期拦（要含「${msgPart}」）：HTTP ${r.status()} ${JSON.stringify(errs).slice(0, 220)}`)
}

await page.goto(BASE, { waitUntil: 'networkidle' })
await page.getByTestId('image-format-error-count').waitFor()

try {
  await selectCombo(page)

  // ---------- 1. 位置与默认值 ----------
  const order = await page.evaluate(() => {
    const ids = ['network-panel', 'step-image-formats', 'recipe-panel']
    const tops = ids.map((id) => document.querySelector(`[data-testid="${id}"]`)?.getBoundingClientRect().top ?? Number.NaN)
    return tops.every((t, i) => i === 0 || t > tops[i - 1])
  })
  ok &= order ? log('面板在第 6 步（网络）和第 8 步（配方）之间') : fail('面板位置不对（不在网络与配方之间）')

  const defaults = await Promise.all(['grub_images', 'grub_efi_images', 'target_rootfs_squashfs'].map((f) => checked(f)))
  ok &= defaults.every((v) => v === 'checked') ? log('默认：两个引导项 + squashfs 都开着') : fail(`引导/squashfs 默认值不对：${defaults.join(',')}`)
  const offDefaults = await Promise.all(['iso_images', 'qcow2_images', 'vdi_images', 'vmdk_images', 'vhdx_images', 'target_rootfs_ext4fs', 'target_rootfs_targz'].map((f) => checked(f)))
  ok &= offDefaults.every((v) => v === 'unchecked') ? log('默认：ISO/虚拟盘/ext4/targz 都关着') : fail(`这些项默认不该开着：${offDefaults.join(',')}`)
  ok &= (await gate()) === 'ok' ? log('默认配置 gate=ok') : fail('默认配置 gate 不是 ok')

  // ---------- 2. ath79：引导开关置灰且不参与校验 ----------
  // 依据：`GRUB_IMAGES depends on TARGET_x86`、`GRUB_EFI_IMAGES depends on TARGET_x86 || TARGET_armsr || TARGET_loongarch64`
  // （config/Config-images.in:232-250），ath79 两个都看不见 → 写进 .config 是空操作。
  const athEffects = [await fmtEffect('grub_images'), await fmtEffect('grub_efi_images')]
  const athInert = [await fmtInert('grub_images'), await fmtInert('grub_efi_images')]
  ok &= athEffects.every((e) => e === 'no-symbol') && athInert.every((v) => v === 'true')
    ? log('ath79：两个引导项都标 no-symbol + 置灰')
    : fail(`ath79 引导项状态不对：effect=${athEffects} inert=${athInert}`)
  ok &= (await page.getByTestId('fmt-inert-grub_images')).isVisible()
    ? log('ath79：置灰的引导项挂着「本机型无效」徽标')
    : fail('缺少「本机型无效」徽标')
  await clickForce('grub_images')
  ok &= (await checked('grub_images')) === 'checked' && (await gate()) === 'ok'
    ? log('ath79：点置灰的引导项状态不变（不改动户已存的值）')
    : fail(`ath79：置灰开关居然能点：state=${await checked('grub_images')}`)
  ok &= (await page.getByTestId('image-format-error-group-boot').count()) === 0 && (await gate()) === 'ok'
    ? log('ath79：引导组不参与“至少选一个”，没有红字、gate 仍 ok')
    : fail('ath79 上引导组被判成需要“至少选一个”')
  ok &= await backendNotBanned(
    { target: 'ath79' },
    { grub_images: false, grub_efi_images: false },
    'ath79 两个引导都关',
  )
  const sumInert = await page.getByTestId('image-format-summary').innerText()
  ok &= sumInert.includes('本机型无效')
    ? log('面板摘要里的引导项标了「本机型无效」（不然用户以为真产整盘）')
    : fail(`摘要没有标注无效项：${sumInert.slice(0, 200)}`)

  // ---------- 3. 格式组全关 ----------
  await setFmt('target_rootfs_squashfs', false)
  ok &= (await gate()) === 'blocked' && (await page.getByTestId('image-format-error-group-formats')).isVisible()
    ? log('格式组一个不剩：blocked + 组内红字')
    : fail('格式组全关时没有 blocked 或没有组内红字')
  ok &= await backendAgrees({ image_formats: { ...baseSpec().image_formats, target_rootfs_squashfs: false } }, 'image_formats.rootfs', 'image_format_group_empty')
  await setFmt('target_rootfs_ext4fs', true)
  ok &= (await gate()) === 'ok' ? log('只留 ext4 也算合法（组内任一即可）') : fail('ext4 单独开着仍被拦')

  // ---------- 4. ath79 机型提示 + 提交前摘要 ----------
  const athBootHints = await page.getByTestId('image-format-hint').allInnerTexts()
  ok &= athBootHints.some((h) => h.includes('Kconfig 里没有这个开关'))
    ? log('ath79 上有「Kconfig 里没有这个开关（写进 .config 是空操作）」的提示')
    : fail(`ath79 引导开关的提示没出现：${JSON.stringify(athBootHints).slice(0, 300)}`)
  // 旧话术把“引导 + ISO/虚拟盘”混成一句“路由器机型”，loongarch64 会被说反（它真的吃 UEFI）
  ok &= !athBootHints.some((h) => h.includes('没有引导 / ISO / 虚拟盘这些开关'))
    ? log('旧的「路由器机型没有引导…开关」话术已经拆开，不再把引导与 ISO/虚拟盘混着讲')
    : fail(`还在用旧话术：${JSON.stringify(athBootHints).slice(0, 300)}`)

  await setFmt('target_rootfs_targz', true)
  const summary = await page.getByTestId('build-summary').innerText()
  ok &= summary.includes('ext4 镜像') && summary.includes('根文件系统归档')
    ? log('提交前摘要出现 ext4 与归档两项（没点提交，不会真起构建）')
    : fail(`提交前摘要没带上镜像格式：${summary.slice(0, 200)}`)

  // ---------- 5. 根分区大小：默认、可编辑、两种置灰、范围报错 ----------
  const pEnabled = page.getByTestId('partsize-enabled')
  const pValue = page.getByTestId('partsize-value')

  ok &= (await pValue.inputValue()) === '300' && (await pEnabled.getAttribute('data-state')) === 'checked'
    ? log('根分区大小默认：滑块开 + 300 MiB（与后端 ImageFormats::default 一致）')
    : fail(`默认不是「滑块开 + 300」：value=${await pValue.inputValue()} state=${await pEnabled.getAttribute('data-state')}`)

  ok &= (await pEnabled.isEnabled()) && (await pValue.isEnabled())
    ? log('勾了 ext4（用到该参数）：滑块与输入框都可编辑')
    : fail('ext4 开着时滑块/输入框却置灰了')

  // 关掉滑块 = 不覆盖：输入框置灰、滑块仍可点，摘要换成「跟随机型默认」
  await pEnabled.click()
  await page.waitForTimeout(80)
  const sumOff = await page.getByTestId('partsize-summary').innerText()
  ok &= (await pValue.isDisabled()) && !(await pEnabled.isDisabled()) && sumOff.includes('跟随机型默认')
    ? log('关掉滑块：只置灰输入框，摘要写「跟随机型默认」')
    : fail(`关掉滑块后状态不对：inputDisabled=${await pValue.isDisabled()} 摘要=${sumOff}`)
  ok &= (await page.getByTestId('partsize-inherit').isVisible())
    ? log('关掉滑块时有「沿随机型官方 .config」的说明')
    : fail('缺少「沿随机型默认」说明')

  // 重新开滑块要回到刚才那个数字（开关不该吞掉一次填写）
  await pEnabled.click()
  await page.waitForTimeout(80)
  ok &= (await pValue.inputValue()) === '300' ? log('重新开滑块回到刚才的 300') : fail(`开滑块后数字没了：${await pValue.inputValue()}`)

  // 只留 targz（ext4 关掉）：这两个格式不使用该参数 → 滑块与输入框都置灰
  await setFmt('target_rootfs_ext4fs', false)
  await page.waitForTimeout(80)
  ok &= (await pEnabled.isDisabled()) && (await pValue.isDisabled()) && (await page.getByTestId('partsize-disabled').isVisible())
    ? log('只勾 ISO / targz：滑块与输入框都置灰，并说清为什么')
    : fail(`只剩 targz 时没有两者都置灰：switchDisabled=${await pEnabled.isDisabled()} inputDisabled=${await pValue.isDisabled()}`)
  await setFmt('target_rootfs_ext4fs', true)
  await page.waitForTimeout(80)

  // 越界：前端红字 + 后端同一 field/code 打回（填 100 不会真起构建）
  await pValue.fill('100')
  await page.waitForTimeout(120)
  ok &= (await gate()) === 'blocked' && (await page.getByTestId('partsize-error').getAttribute('data-code')) === 'rootfs_partsize_range'
    ? log('填 100：卡片 blocked + 红字 code=rootfs_partsize_range')
    : fail(`填 100 没拦住：gate=${await gate()}`)
  ok &= await backendAgrees(
    { image_formats: { ...baseSpec().image_formats, target_rootfs_partsizes: 100 } },
    'image_formats.target_rootfs_partsizes',
    'rootfs_partsize_range',
  )
  // 送 null（不覆盖）不得把后端弄成 500：拿一个必然 400 的 spec 验它能被正常解析
  const nullProbe = await page.request.post(`${BASE}/api/builds`, {
    data: baseSpec({ lan_ip: 'not-an-ip', image_formats: { ...baseSpec().image_formats, target_rootfs_partsizes: null } }),
    headers: { 'content-type': 'application/json' },
  })
  const nullBody = await nullProbe.json().catch(() => ({}))
  ok &= nullProbe.status() === 400 && (nullBody?.error?.detail?.errors ?? []).some((e) => e.code === 'invalid_ipv4')
    ? log('送 null（不覆盖）后端能正常解析，只按别的字段打回，不会 500')
    : fail(`送 null 的 spec 没有得到预期回错：HTTP ${nullProbe.status()} ${JSON.stringify(nullBody).slice(0, 200)}`)

  await pValue.fill('512')
  await page.waitForTimeout(120)
  ok &= (await gate()) === 'ok' ? log('改回 512：gate 回 ok') : fail('填 512 仍被判非法')
  const buildSum = await page.getByTestId('build-summary').innerText()
  ok &= buildSum.includes('根分区大小') && buildSum.includes('512')
    ? log('提交前摘要带出「根分区大小 512 MiB」')
    : fail(`提交前摘要没有根分区大小：${buildSum.slice(0, 200)}`)

  // ---------- 6. 草稿往返 ----------
  await page.reload({ waitUntil: 'networkidle' })
  await page.getByTestId('step-image-formats').waitFor()
  const after = await Promise.all([checked('target_rootfs_ext4fs'), checked('target_rootfs_targz'), checked('target_rootfs_squashfs'), checked('grub_images')])
  ok &= after[0] === 'checked' && after[1] === 'checked' && after[2] === 'unchecked' && after[3] === 'checked'
    ? log('刷新后四个勾选原样回来（ath79 上引导项是置灰的“开”，没被偷偷改成“关”）')
    : fail(`刷新后勾选变了：ext4=${after[0]} targz=${after[1]} squashfs=${after[2]} grub=${after[3]}`)
  ok &= (await fmtInert('grub_images')) === 'true' && (await checked('grub_images')) === 'checked'
    ? log('置灰只禁交互：已存的值仍是“开”（不改 spec，老配方不会被静默改勾）')
    : fail(`置灰把已存值改了或没置灰：inert=${await fmtInert('grub_images')} state=${await checked('grub_images')}`)
  ok &= (await page.getByTestId('partsize-value').inputValue()) === '512'
    ? log('刷新后根分区大小仍是 512')
    : fail(`刷新后根分区大小没了：${await page.getByTestId('partsize-value').inputValue()}`)

  // 三态的“不覆盖”要能活过刷新（不能悄悄变回“覆盖 512”）；
  // 关掉滑块时输入框不得清空 —— 开关不该吞掉一次填写（刷新后按默认 300 显示，但仍是灰的）
  await page.getByTestId('partsize-enabled').click()
  await page.waitForTimeout(80)
  ok &= (await page.getByTestId('partsize-value').inputValue()) === '512' && (await page.getByTestId('partsize-value').isDisabled())
    ? log('关掉覆盖：输入框仍是刚才的 512，只是置灰（开关不吞填写）')
    : fail(`关掉滑块后输入框没保留刚才的值：${await page.getByTestId('partsize-value').inputValue()}`)
  await page.reload({ waitUntil: 'networkidle' })
  await page.getByTestId('step-image-formats').waitFor()
  const pState = await page.getByTestId('partsize-enabled').getAttribute('data-state')
  const pSum = await page.getByTestId('partsize-summary').innerText()
  ok &= pState === 'unchecked' && (await page.getByTestId('partsize-value').isDisabled()) && pSum.includes('跟随机型默认')
    ? log('刷新后仍是「不覆盖」（没悄悄变回覆盖），输入框置灰')
    : fail(`不覆盖没活过刷新：state=${pState} 摘要=${pSum}`)
  await page.getByTestId('partsize-enabled').click()
  await page.waitForTimeout(80)

  // ---------- 7. 老 spec 兼容：不带 image_formats 存配方，后端按默认补齐 ----------
  // ---------- 6. 老 spec 兼容：不带 image_formats 存配方，后端按默认补齐 ----------
  const oldSpec = baseSpec()
  delete oldSpec.image_formats
  const rec = await page.request.post(`${BASE}/api/recipes`, {
    data: { source: SRC, name: `e2e-格式兼容-${TS}`, note: '不带 image_formats 的老形状', spec: oldSpec, overwrite: false },
    headers: { 'content-type': 'application/json' },
  })
  const recBody = await rec.json().catch(() => ({}))
  const got = recBody?.recipe?.spec?.image_formats ?? recBody?.spec?.image_formats
  ok &= rec.status() < 300 && got?.grub_images === true && got?.grub_efi_images === true && got?.target_rootfs_squashfs === true && got?.target_rootfs_targz === false
    ? log('老配方（缺 image_formats）由后端按默认补齐，前端不会拿到 undefined')
    : fail(`老配方没有按默认补齐：HTTP ${rec.status()} ${JSON.stringify(got ?? {}).slice(0, 200)}`)
  ok &= got?.target_rootfs_partsizes === 300
    ? log('老配方缺 target_rootfs_partsizes → 后端补默认 300（不是 null、也不是 undefined）')
    : fail(`老配方的根分区大小没按默认补：${JSON.stringify(got?.target_rootfs_partsizes)}`)
  const recId = recBody?.recipe?.id ?? recBody?.id
  if (recId) await page.request.delete(`${BASE}/api/recipes/${recId}`)

  // ---------- 8. x86：两个引导都门控 → 只关一个合法、两个都关才拦 ----------
  await selectCombo(page, { target: 'x86', subtarget: '64', device: 'generic' })
  const x86Effects = [await fmtEffect('grub_images'), await fmtEffect('grub_efi_images')]
  const x86Inert = [await fmtInert('grub_images'), await fmtInert('grub_efi_images')]
  ok &= x86Effects.every((e) => e === 'gates') && x86Inert.every((v) => v === 'false')
    ? log('x86：两个引导项都是 gates 且可点（不是置灰）')
    : fail(`x86 引导项状态不对：effect=${x86Effects} inert=${x86Inert}`)
  await setFmt('grub_images', false)
  ok &= (await gate()) === 'ok' && (await page.getByTestId('image-format-error-group-boot').count()) === 0
    ? log('x86：只关一个引导合法（二级门还剩 combined-efi.* 这条路）')
    : fail(`x86 只关一个引导就被拦：gate=${await gate()}`)
  await setFmt('grub_efi_images', false)
  const x86BootErr = page.getByTestId('image-format-error-group-boot')
  ok &= (await gate()) === 'blocked' && (await x86BootErr).isVisible() && (await x86BootErr.getAttribute('data-code')) === 'image_format_group_empty'
    ? log('x86：两个引导都关 → blocked + 组内红字 code=image_format_group_empty')
    : fail(`x86 两个引导都关没拦住：gate=${await gate()}`)
  ok &= await backendBans(
    { target: 'x86', subtarget: '64', profile_key: 'generic' },
    { grub_images: false, grub_efi_images: false },
    'x86 两个引导都关',
    'x86',
  )
  await setFmt('grub_efi_images', true)
  ok &= (await gate()) === 'ok' ? log('x86：勾回 UEFI 引导后 gate 回 ok') : fail('x86 勾回 UEFI 后仍被判非法')

  // 二级门提示（x86 特有：ISO/虚拟盘还要过引导这一道）
  await setFmt('iso_images', true)
  const x86Hints = await page.getByTestId('image-format-hint').allInnerTexts()
  ok &= x86Hints.some((h) => h.includes('二级'))
    ? log('x86 上只勾一种引导 + ISO：提示只会产对应变体')
    : fail(`x86 二级门提示没出现：${JSON.stringify(x86Hints).slice(0, 200)}`)
  await setFmt('iso_images', false)
  const x86Hints2 = await page.getByTestId('image-format-hint').allInnerTexts()
  ok &= !x86Hints2.some((h) => h.includes('二级'))
    ? log('关掉 ISO 后 x86 二级门提示撤走')
    : fail(`关掉 ISO 后二级门提示还在：${JSON.stringify(x86Hints2).slice(0, 240)}`)
  // 本轮之后 x86 不该“零提示”：官方清单里 x86 也出 ext4 / squashfs / targz，根分区大小这次也被读
  ok &= x86Hints2.some((h) => h.includes('本机型官方就出 ext4 产物'))
    ? log('x86：ext4 提示按官方清单出（不再是“零提示”）')
    : fail(`x86 的 ext4 机型提示没出现：${JSON.stringify(x86Hints2).slice(0, 240)}`)
  ok &= x86Hints2.some((h) => h.includes('根分区大小这次一定会被读'))
    ? log('x86 勾了 ext4：partsize 说“一定会被读”')
    : fail(`x86 的 partsize 提示不对：${JSON.stringify(x86Hints2).slice(0, 240)}`)

  // ---------- 9. loongarch64：只有 UEFI 有效，取消它就拦 ----------
  // 这就是本轮补上的那个坑：旧校验按“至少一个”判，loongarch64 上只勾 BIOS 能过去，
  // 结果唯一的整盘镜像 *-combined-efi.img(.gz) 不产，而 make 退出码 0（25.12.2 真机实测）。
  await selectCombo(page, { target: 'loongarch64', subtarget: 'generic', device: 'generic' })
  ok &= (await fmtEffect('grub_images')) === 'no-symbol' && (await fmtInert('grub_images')) === 'true' &&
    (await fmtEffect('grub_efi_images')) === 'gates' && (await fmtInert('grub_efi_images')) === 'false'
    ? log('loongarch64：BIOS 置灰（机型没这个符号）、UEFI 可点')
    : fail(
        `loongarch64 引导项状态不对：bios=${await fmtEffect('grub_images')}/${await fmtInert('grub_images')} efi=${await fmtEffect('grub_efi_images')}/${await fmtInert('grub_efi_images')}`,
      )
  const loongTitle = await page.getByTestId('group-boot').innerText()
  ok &= loongTitle.includes('UEFI') && loongTitle.includes('必选')
    ? log('loongarch64：引导组标题写「只有 UEFI 有效、必选」')
    : fail(`引导组标题没跟着机型变：${loongTitle.slice(0, 120)}`)
  await setFmt('grub_efi_images', false)
  ok &= (await gate()) === 'blocked' && (await page.getByTestId('image-format-error-group-boot')).isVisible()
    ? log('loongarch64：取消 UEFI → blocked（旧版本这里会放行）')
    : fail(`loongarch64 取消 UEFI 没拦住：gate=${await gate()}`)
  ok &= await backendBans(
    { target: 'loongarch64', subtarget: 'generic', profile_key: 'generic' },
    { grub_images: true, grub_efi_images: false },
    'loongarch64 只勾 BIOS',
    'UEFI',
  )
  await setFmt('grub_efi_images', true)
  ok &= (await gate()) === 'ok' ? log('loongarch64：勾回 UEFI gate 回 ok') : fail('loongarch64 勾回 UEFI 仍被拦')
  // loongarch64 真的吃 TARGET_ROOTFS_PARTSIZE（loongarch64/image/Makefile:77-78 的 pad-to），
  // 不该被当成“没这个符号的路由器”讲：loongarch64 的 Makefile:77-78 真在用它
  await setFmt('target_rootfs_ext4fs', true)
  const loongHints = await page.getByTestId('image-format-hint').allInnerTexts()
  ok &= !loongHints.some((h) => h.includes('没有引用 TARGET_ROOTFS_PARTSIZE')) &&
    loongHints.some((h) => h.includes('根分区大小这次一定会被读'))
    ? log('loongarch64 勾 ext4：partsize 说“一定会被读”，不出现“没引用”')
    : fail(`loongarch64 的 partsize 提示不对：${JSON.stringify(loongHints).slice(0, 300)}`)
  await setFmt('target_rootfs_ext4fs', false)
  await setFmt('target_rootfs_squashfs', true)
  const loongHints2 = await page.getByTestId('image-format-hint').allInnerTexts()
  ok &= loongHints2.some((h) => h.includes('image 规则引用了这个参数')) &&
    !loongHints2.some((h) => h.includes('没有引用 TARGET_ROOTFS_PARTSIZE'))
    ? log('loongarch64 只勾 squashfs：partsize 说“本 target 引用了这个参数”（full 那一支）')
    : fail(`loongarch64 只勾 squashfs 的 partsize 提示不对：${JSON.stringify(loongHints2).slice(0, 300)}`)
  await setFmt('target_rootfs_ext4fs', true)

  // ---------- 10. armsr：两个引导都置灰，都不勾也不报错 ----------
  // armsr/image/Makefile:74-77 把 combined-efi.img 放进 IMAGES-y（无条件）→ 引导开关不门控产物
  await selectCombo(page, { target: 'armsr', subtarget: 'armv8', device: 'generic' })
  ok &= (await fmtInert('grub_images')) === 'true' && (await fmtInert('grub_efi_images')) === 'true' &&
    (await fmtEffect('grub_efi_images')) === 'no-gate'
    ? log('armsr：两个引导项都置灰（BIOS 没符号、EFI 有符号但 Makefile 不拿它当门）')
    : fail(
        `armsr 引导项状态不对：bios=${await fmtEffect('grub_images')}/${await fmtInert('grub_images')} efi=${await fmtEffect('grub_efi_images')}/${await fmtInert('grub_efi_images')}`,
      )
  ok &= (await gate()) === 'ok' && (await page.getByTestId('image-format-error-group-boot').count()) === 0
    ? log('armsr：引导组不被要求“至少选一个”（没有红字）')
    : fail('armsr 上引导组仍被当成必选组')
  ok &= await backendNotBanned(
    { target: 'armsr', subtarget: 'armv8', profile_key: 'generic' },
    { grub_images: false, grub_efi_images: false },
    'armsr 两个引导都关',
  )

  // ---------- 11. 根文件系统这一档（squashfs / ext4）按机型官方清单讲 ----------
  // 判据 = `GET /api/device` 里 `images[].filesystem`（与产物对账同一份官方数据）。
  // 旧版本凡是“不是 x86/armsr”就被当路由器讲：Rockchip / 树莓派上勾 ext4 被告知“用不上”，
  // loongarch64 / starfive 被告知“没 squashfs 就没固件”（官方清单里压根没 squashfs 条目）。
  await selectCombo(page, { target: 'ath79', subtarget: 'generic', device: '8dev_carambola2' })
  ok &= (await waitDeviceFs('squashfs')) === 'squashfs'
    ? log('ath79 8dev_carambola2：官方清单里的根文件系统只有 squashfs')
    : fail(`ath79 官方根文件系统不对：${await page.getByTestId('step-image-formats').getAttribute('data-device-fs')}`)
  await setFmt('target_rootfs_ext4fs', false)
  await setFmt('target_rootfs_squashfs', true)
  await ensurePartsizeOn()
  let h = await hints()
  ok &= h.some((x) => x.includes('三分支源码 grep'))
    ? log('ath79 + 只勾 squashfs：partsize 提示说“这个 target 的 image 规则没引用该参数”')
    : fail(`ath79 的 partsize 提示不对：${JSON.stringify(h).slice(0, 300)}`)
  await setFmt('target_rootfs_ext4fs', true)
  h = await hints()
  ok &= h.some((x) => x.includes('本机型官方清单里没有 ext4 这一路')) && !h.some((x) => x.includes('本机型官方就出 ext4 产物'))
    ? log('ath79 勾 ext4：说清官方不出这一路（不是“路由器不认”那种含混说法）')
    : fail(`ath79 的 ext4 提示不对：${JSON.stringify(h).slice(0, 300)}`)
  ok &= h.some((x) => x.includes('根分区大小这次一定会被读')) && !h.some((x) => x.includes('三分支源码 grep'))
    ? log('ath79 勾了 ext4：partsize 改口成“一定会被读”（mkfs/ext4 -l），不再说没人读')
    : fail(`ath79 勾 ext4 后 partsize 提示没换：${JSON.stringify(h).slice(0, 300)}`)

  await selectCombo(page, { target: 'rockchip', subtarget: 'armv8', device: 'friendlyarm_nanopi-r4s' })
  ok &= (await waitDeviceFs('ext4+squashfs')) === 'ext4+squashfs'
    ? log('NanoPi-R4S：官方清单里 squashfs 与 ext4 并列')
    : fail(`rockchip 官方根文件系统不对：${await page.getByTestId('step-image-formats').getAttribute('data-device-fs')}`)
  h = await hints()
  ok &= h.some((x) => x.includes('本机型官方就出 ext4 产物')) && !h.some((x) => x.includes('本机型官方清单里没有 ext4 这一路'))
    ? log('rockchip 勾 ext4：不再被讲成“用不上”，改说官方就出这一档')
    : fail(`rockchip 的 ext4 提示不对：${JSON.stringify(h).slice(0, 320)}`)
  ok &= !h.some((x) => x.includes('ext4 补不了这个缺口')) && !h.some((x) => x.includes('三分支源码 grep'))
    ? log('rockchip：不出现“ext4 补不了缺口”、也不出现“这个 target 没引用 PARTSIZE”')
    : fail(`rockchip 还在用旧话术：${JSON.stringify(h).slice(0, 320)}`)
  await setFmt('target_rootfs_squashfs', false)
  h = await hints()
  ok &= h.some((x) => x.includes('本机型官方同时出 squashfs 与 ext4 两条')) && !h.some((x) => x.includes('artifact_missing'))
    ? log('rockchip 关 squashfs：说“ext4 补得上”，不拿 ath79 那条 artifact_missing 吓人')
    : fail(`rockchip 关 squashfs 的提示不对：${JSON.stringify(h).slice(0, 320)}`)
  await setFmt('target_rootfs_squashfs', true)

  await selectCombo(page, { target: 'loongarch64', subtarget: 'generic', device: 'generic' })
  ok &= (await waitDeviceFs('ext4+targz')) === 'ext4+targz'
    ? log('loongarch64：官方清单是 ext4 + targz，没有 squashfs')
    : fail(`loongarch64 官方根文件系统不对：${await page.getByTestId('step-image-formats').getAttribute('data-device-fs')}`)
  await setFmt('target_rootfs_ext4fs', true)
  await setFmt('target_rootfs_squashfs', false)
  h = await hints()
  ok &= h.some((x) => x.includes('本机型官方清单里没有 squashfs 产物')) && !h.some((x) => x.includes('artifact_missing'))
    ? log('loongarch64 关 squashfs：不再说“没固件”，改说官方不出 squashfs')
    : fail(`loongarch64 的 squashfs 提示不对：${JSON.stringify(h).slice(0, 320)}`)

  await shot(page, '12-image-formats.png')
} catch (err) {
  fail(`脚本异常：${err?.message ?? err}`)
  await shot(page, '12-image-formats-crash.png')
} finally {
  await browser.close()
}

const clean = report('12 镜像格式', problems)
console.log(ok && clean ? '\n全部通过' : '\n有问题，见上面的 ✗')
process.exit(ok && clean ? 0 : 1)
