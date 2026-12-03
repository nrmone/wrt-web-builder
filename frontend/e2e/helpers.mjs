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
// playwright 模块的位置按两档找：IWRT_PLAYWRIGHT_DIR（指向任何一份装有 playwright 的
// node_modules，例如别的目录里已经装好的）→ 否则退回 `npm root -g`。
// 不这样做的后果：容器重建后全局包没了，走查直接 MODULE_NOT_FOUND，
// 报错只说找不到模块，不会告诉你是全局路径变了。
const requireCjs = createRequire(import.meta.url)
const pwRoot =
  process.env.IWRT_PLAYWRIGHT_DIR ?? execSync('npm root -g', { encoding: 'utf8' }).trim()
const { chromium } = requireCjs(pwRoot + '/playwright')

const here = dirname(fileURLToPath(import.meta.url))
export const SHOT_DIR = resolve(here, 'shots')
export const BASE = process.env.E2E_BASE ?? 'http://127.0.0.1:5173'

/**
 * 走查打哪个下载源（默认 immortalwrt；两个源都要走查就 `E2E_SOURCE=openwrt` 重跑一遍）。
 *
 * 为什么放在公共处：换源之后**每个** /api/* 都必须带 source —— 后端刻意不给默认值，
 * 缺参数直接 400。各脚本自己写死字符串的话，"漏带 source"就表现为某条断言莫名失败，
 * 报错只说 400，看不出来是没带参数。
 */
export const SRC = process.env.E2E_SOURCE ?? 'immortalwrt'

/** 查询串：`srcQ('limit=10')` → `source=immortalwrt&limit=10` */
export function srcQ(extra = '') {
  return extra ? `source=${SRC}&${extra}` : `source=${SRC}`
}

/** POST body 里补 source（构建与配方都从 body 读它） */
export function withSrc(body) {
  return { ...body, source: SRC }
}

mkdirSync(SHOT_DIR, { recursive: true })

/** 允许出现的"预期失败"请求（故意造的错、心跳、以及走查中途主动 kill 后端的窗口）。 */
const IGNORED_URL_PATTERNS = [/favicon/, /fonts\.googleapis/]

// 走查自己造的 404：pageImport 去探前端源模块时，对着二进制内嵌的产物必然 404
// （产物里没有 /src/**，前端被打成 hash 后的 js）。只在探测那一段放行，
// 免得它被记成「应用的非预期失败请求」；窗口之外 /src/ 的 404 照旧记录 ——
// 万一哪天真把 /src/ 漏发进产物，这条还能抓到。
let srcProbeWindow = false
const SRC_PROBE_RE = /\/src\//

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
    if (srcProbeWindow && SRC_PROBE_RE.test(loc)) return
    if (/Failed to load resource/i.test(text) && opts.expectedFailures?.some((re) => re.test(loc))) return
    problems.console.push(text)
  })
  page.on('pageerror', (err) => problems.console.push(`pageerror: ${err.message}`))
  page.on('response', (res) => {
    const url = res.url()
    if (IGNORED_URL_PATTERNS.some((re) => re.test(url))) return
    if (srcProbeWindow && SRC_PROBE_RE.test(url)) return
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

/**
 * 在页面里 import 前端自己的源模块（例：/src/lib/artifacts.ts）。
 * 只有 vite dev 才有 /src/**；对着二进制内嵌的产物，前端被打成 hash 后的 js，
 * 这个 import 必定失败 —— 所以这里不抛错，拿不到就返回 null，调用方自己带退路。
 * 不这样做会怎样：P3 那样写死 import 的走查，一换成"浏览器连的是打包产物"就在最后一步
 * 整条崩掉（Failed to fetch dynamically imported module），前面几十步的证据全都白拿。
 */
export async function pageImport(page, spec) {
  srcProbeWindow = true
  try {
    return await page.evaluate(async (s) => {
      try {
        return await import(/* @vite-ignore */ s)
      } catch {
        return null
      }
    }, spec)
  } finally {
    // console / response 事件是异步送达的，晚一点再关窗，否则会漏一条 404 进来
    await new Promise((r) => setTimeout(r, 400))
    srcProbeWindow = false
  }
}

/**
 * 页面上直接按后端的错误体拿 {status, code, message}。
 * 与前端 fetchArtifact 的抛错同构，用来在"没有源模块可 import"时继续验错误语义。
 */
export async function pageApiError(page, url) {
  return page.evaluate(async (u) => {
    const r = await fetch(u)
    if (r.ok) return { status: r.status, message: '（下载成功）' }
    const j = await r.json().catch(() => ({}))
    return { status: r.status, code: j?.error?.code, message: j?.error?.message ?? '' }
  }, url)
}
