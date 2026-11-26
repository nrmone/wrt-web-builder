/**
 * 浏览器走查公共工具。
 *
 * 用全局 playwright（`NODE_PATH=$(npm root -g) node e2e/xxx.mjs`），
 * 不给前端 package.json 加依赖。
 *
 * 每个脚本都必须带上 console / 请求失败的收集：P3 的验收标准之一是
 * "全程 console 无未捕获错误、无非预期 4xx/5xx"，靠人眼看日志是不靠谱的。
 */
import { mkdirSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { execSync } from 'node:child_process'
import { createRequire } from 'node:module'

// 全局装了 playwright 1.65（含 chromium-1255），这里不把它写进 package.json：
// 前端产物不该带测试依赖，而 browsers 已在 ~/.cache/ms-playwright，装了反而会触发下载。
const requireCjs = createRequire(import.meta.url)
const { chromium } = requireCjs(execSync('npm root -g', { encoding: 'utf8' }).trim() + '/playwright')

const here = dirname(fileURLToPath(import.meta.url))
export const SHOT_DIR = resolve(here, 'shots')
export const BASE = process.env.E2E_BASE ?? 'http://127.0.0.1:5173'

mkdirSync(SHOT_DIR, { recursive: true })

/** 允许出现的"预期失败"请求（故意造的错、心跳、以及走查中途主动 kill 后端的窗口）。 */
const IGNORED_URL_PATTERNS = [/favicon/, /fonts\.googleapis/]

export async function openPage(opts = {}) {
  const browser = await chromium.launch({ headless: true })
  const context = await browser.newContext({
    viewport: { width: 1440, height: 1000 },
    locale: 'zh-CN',
    ignoreHTTPSErrors: true,
  })
  const page = await context.newPage()
  const problems = { console: [], requests: [] }

  page.on('console', (msg) => {
    if (msg.type() !== 'error') return
    const text = msg.text()
    // React DevTools 提示、SSE 断开重连的噪音不算应用错误
    if (/DevTools|Download the React/i.test(text)) return
    if (/ERR_CONNECTION|EventSource/i.test(text) && opts.allowSseNoise) return
    // 浏览器为失败请求自动打的 "Failed to load resource"，URL 在 location 里而不是 text 里。
    // 故意造的 4xx 会同时命中 response 和 console 两个通道，expectedFailures 得两边都管。
    const loc = msg.location()?.url ?? ''
    if (/Failed to load resource/i.test(text) && opts.expectedFailures?.some((re) => re.test(loc))) return
    problems.console.push(text)
  })
  page.on('pageerror', (err) => problems.console.push(`pageerror: ${err.message}`))
  page.on('response', (res) => {
    const url = res.url()
    if (IGNORED_URL_PATTERNS.some((re) => re.test(url))) return
    if (res.status() >= 400) {
      // 只看 URL：允许状态码进来会一路放宽（"我预期 400"变成任何 4xx 都放行）
      if (opts.expectedFailures?.some((re) => re.test(url))) return
      problems.requests.push(`${res.status()} ${res.request().method()} ${url}`)
    }
  })

  return { browser, context, page, problems }
}

export function shotPath(name) {
  return resolve(SHOT_DIR, name)
}

export async function shot(page, name, fullPage = true) {
  const file = shotPath(name)
  await page.screenshot({ path: file, fullPage })
  return file
}

/** 断言并打印结果；有问题就非 0 退出。 */
export function report(label, problems) {
  const bad = [...problems.console, ...problems.requests]
  if (bad.length === 0) {
    console.log(`✓ ${label}: console 无错误、无非预期失败请求`)
    return true
  }
  console.log(`✗ ${label}: 发现 ${bad.length} 个问题`)
  for (const item of bad.slice(0, 20)) console.log(`   - ${item}`)
  return false
}

/**
 * 把页面选到构建组合 25.12.2 / ath79 / generic / 8dev_carambola2（P2 已实测过的那台）。
 * 06/07/08/09/10 都要从这个状态起步，抄五遍一定会各写各的。
 */
export async function selectCombo(page, { version = '25.12.2', target = 'ath79', subtarget = 'generic', device = '8dev_carambola2' } = {}) {
  await page.getByTestId('version-chip').filter({ hasText: version }).first().click()
  await waitEnabled(page, 'select-target')
  await page.getByTestId('select-target').click()
  await page.getByRole('option', { name: new RegExp(`^${target}`, 'i') }).first().click()

  await waitEnabled(page, 'select-subtarget')
  await page.getByTestId('select-subtarget').click()
  await page.getByRole('option', { name: new RegExp(`^${subtarget}`, 'i') }).first().click()

  await waitEnabled(page, 'device-combo-target')
  await page.getByTestId('device-combo-target').click()
  const input = page.getByPlaceholder(/输入关键字/)
  await input.waitFor({ timeout: 10000 })
  await input.type(String(device).split('_')[1] ?? device, { delay: 25 })
  const opt = page.getByTestId('device-option').filter({ hasText: device }).first()
  await opt.waitFor({ timeout: 30000 })
  await opt.click()
  await page.getByTestId('device-summary').waitFor({ timeout: 20000 })
}

/** 等控件从 disabled 变可用；轮询必须有截止，否则后端一慢就整脚本僵死看不出卡在哪 */
export async function waitEnabled(page, testid, timeout = 30000) {
  const el = page.getByTestId(testid)
  await el.waitFor({ timeout })
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    if (!(await el.isDisabled())) return
    await page.waitForTimeout(250)
  }
  throw new Error(`${testid} 在 ${timeout}ms 内一直是 disabled`)
}

/**
 * 滚动到某个区块后只截视口。
 * 页面头部是 sticky 的，fullPage 截图会把它画在页面中间，看上去像凭空多了个浮层 —— 复查截图时很误导。
 */
export async function focusShot(page, testid, name) {
  await page.getByTestId(testid).scrollIntoViewIfNeeded()
  await page.waitForTimeout(300)
  const file = shotPath(name)
  await page.screenshot({ path: file, fullPage: false })
  return file
}
