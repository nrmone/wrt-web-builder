/**
 * 第 6 步：镜像格式面板。
 * 跑法：node e2e/12-image-formats.mjs
 *
 * 要验的六件事：
 * 1. 面板位置与默认值：在第 5 步（网络）与第 7 步（配方）之间；引导两项 + squashfs 默认开，其余关；
 * 2. 两组各自的"至少选一个"：前端红字 + 卡片 gate=blocked，且后端对同一份 spec 回 400，
 *    field/code 与前端一致（就算绕过前端也提交不出去）；
 * 3. 勾上 ext4 + targz 后 gate 回 ok，提交前摘要里出现这两项；
 * 4. 草稿往返：刷新后勾选状态原样回来；
 * 5. 老数据兼容：不带 image_formats 的老 spec 存配方，后端按默认补齐再回传（老配方不会因新字段坏掉）；
 * 6. 机型提示：路由器机型提醒"引导/虚拟盘开关无效"，x86 勾 ISO 只勾一种引导时提醒二级门。
 *
 * ⚠ 和 07 同一纪律：只 POST 故意带错的 spec 到 /api/builds（必然 400，不会真起构建）。
 *   配方走 /api/recipes（存/读不发构建），测完删掉。
 */
import { BASE, openPage, report, selectCombo, shot } from './helpers.mjs'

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
async function setFmt(field, want) {
  const el = page.getByTestId(`fmt-${field}`)
  if ((await el.getAttribute('data-state')) === (want ? 'checked' : 'unchecked')) return
  await el.click()
  await page.waitForTimeout(60)
}
function baseSpec(over = {}) {
  // 与页面当前选择无关的一份合法 ath79 spec（只用来打后端，不起构建）
  return {
    version: '25.12.2', target: 'ath79', subtarget: 'generic', profile_key: '8dev_carambola2',
    packages: [], thirdparty: [], pppoe: { enabled: false, username: '', password: '' },
    lan_ip: '123.123.123.123', hostname: '', wifi: { ssid: '', key: '' }, root_password: '', ipv6: true,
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
  ok &= order ? log('面板在第 5 步（网络）和第 7 步（配方）之间') : fail('面板位置不对（不在网络与配方之间）')

  const defaults = await Promise.all(['grub_images', 'grub_efi_images', 'target_rootfs_squashfs'].map((f) => checked(f)))
  ok &= defaults.every((v) => v === 'checked') ? log('默认：两个引导项 + squashfs 都开着') : fail(`引导/squashfs 默认值不对：${defaults.join(',')}`)
  const offDefaults = await Promise.all(['iso_images', 'qcow2_images', 'vdi_images', 'vmdk_images', 'vhdx_images', 'target_rootfs_ext4fs', 'target_rootfs_targz'].map((f) => checked(f)))
  ok &= offDefaults.every((v) => v === 'unchecked') ? log('默认：ISO/虚拟盘/ext4/targz 都关着') : fail(`这些项默认不该开着：${offDefaults.join(',')}`)
  ok &= (await gate()) === 'ok' ? log('默认配置 gate=ok') : fail('默认配置 gate 不是 ok')

  // ---------- 2. 引导组全关：前端红字 + 后端同样打回 ----------
  await setFmt('grub_images', false)
  ok &= (await page.getByTestId('image-format-error-group-boot').count()) === 0 && (await gate()) === 'ok'
    ? log('只关一个引导项完全合法（gate 仍 ok）')
    : fail('只关一个引导项就被拦了（应该合法）')
  await setFmt('grub_efi_images', false)
  ok &= (await gate()) === 'blocked' && (await page.getByTestId('image-format-error-group-boot')).isVisible()
    ? log('两个引导项都关：卡片 blocked + 引导组下面红字')
    : fail('两个引导项都关时没有 blocked 或没有组内红字')
  ok &= (await page.getByTestId('image-format-error-group-boot').getAttribute('data-code')) === 'image_format_group_empty'
    ? log('前端错误 code=image_format_group_empty')
    : fail('前端错误 code 不对')
  ok &= await backendAgrees({ image_formats: { ...baseSpec().image_formats, grub_images: false, grub_efi_images: false } }, 'image_formats.boot', 'image_format_group_empty')

  await setFmt('grub_efi_images', true)

  // ---------- 3. 格式组全关 ----------
  await setFmt('target_rootfs_squashfs', false)
  ok &= (await gate()) === 'blocked' && (await page.getByTestId('image-format-error-group-formats')).isVisible()
    ? log('格式组一个不剩：blocked + 组内红字')
    : fail('格式组全关时没有 blocked 或没有组内红字')
  ok &= await backendAgrees({ image_formats: { ...baseSpec().image_formats, target_rootfs_squashfs: false } }, 'image_formats.rootfs', 'image_format_group_empty')
  await setFmt('target_rootfs_ext4fs', true)
  ok &= (await gate()) === 'ok' ? log('只留 ext4 也算合法（组内任一即可）') : fail('ext4 单独开着仍被拦')

  // ---------- 4. 路由器机型提示 + 提交前摘要 ----------
  const hints = await page.getByTestId('image-format-hint').allInnerTexts()
  ok &= hints.some((h) => h.includes('路由器机型'))
    ? log('ath79 上有「引导/虚拟盘开关无效」的机型提示')
    : fail(`路由器机型提示没出现：${JSON.stringify(hints).slice(0, 200)}`)

  await setFmt('target_rootfs_targz', true)
  const summary = await page.getByTestId('build-summary').innerText()
  ok &= summary.includes('ext4 镜像') && summary.includes('根文件系统归档')
    ? log('提交前摘要出现 ext4 与归档两项（没点提交，不会真起构建）')
    : fail(`提交前摘要没带上镜像格式：${summary.slice(0, 200)}`)

  // ---------- 5. 草稿往返 ----------
  await page.reload({ waitUntil: 'networkidle' })
  await page.getByTestId('step-image-formats').waitFor()
  const after = await Promise.all([checked('target_rootfs_ext4fs'), checked('target_rootfs_targz'), checked('target_rootfs_squashfs'), checked('grub_images')])
  ok &= after[0] === 'checked' && after[1] === 'checked' && after[2] === 'unchecked' && after[3] === 'unchecked'
    ? log('刷新后四个勾选原样回来（含引导项"只关了一个"这个细节）')
    : fail(`刷新后勾选变了：ext4=${after[0]} targz=${after[1]} squashfs=${after[2]} grub=${after[3]}`)

  // ---------- 6. 老 spec 兼容：不带 image_formats 存配方，后端按默认补齐 ----------
  const oldSpec = baseSpec()
  delete oldSpec.image_formats
  const rec = await page.request.post(`${BASE}/api/recipes`, {
    data: { name: `e2e-格式兼容-${TS}`, note: '不带 image_formats 的老形状', spec: oldSpec, overwrite: false },
    headers: { 'content-type': 'application/json' },
  })
  const recBody = await rec.json().catch(() => ({}))
  const got = recBody?.recipe?.spec?.image_formats ?? recBody?.spec?.image_formats
  ok &= rec.status() < 300 && got?.grub_images === true && got?.grub_efi_images === true && got?.target_rootfs_squashfs === true && got?.target_rootfs_targz === false
    ? log('老配方（缺 image_formats）由后端按默认补齐，前端不会拿到 undefined')
    : fail(`老配方没有按默认补齐：HTTP ${rec.status()} ${JSON.stringify(got ?? {}).slice(0, 200)}`)
  const recId = recBody?.recipe?.id ?? recBody?.id
  if (recId) await page.request.delete(`${BASE}/api/recipes/${recId}`)

  // ---------- 7. x86 二级门提示 ----------
  await selectCombo(page, { target: 'x86', subtarget: '64', device: 'generic' })
  await setFmt('iso_images', true)
  const x86Hints = await page.getByTestId('image-format-hint').allInnerTexts()
  ok &= x86Hints.some((h) => h.includes('二级'))
    ? log('x86 上只勾一种引导 + ISO：提示只会产对应变体')
    : fail(`x86 二级门提示没出现：${JSON.stringify(x86Hints).slice(0, 200)}`)
  await setFmt('iso_images', false)
  ok &= (await page.getByTestId('image-format-hint').count()) === 0 ? log('关掉 ISO 后 x86 提示撤走') : fail('关掉 ISO 后提示还在')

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
