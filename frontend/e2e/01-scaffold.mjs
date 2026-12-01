/**
 * 3.1 脚手架自检：页面能渲染、Tailwind 生效、/api 代理打通。
 * 跑法：NODE_PATH=$(npm root -g) node e2e/01-scaffold.mjs
 */
import { BASE, openPage, report, shot } from './helpers.mjs'

const { browser, page, problems } = await openPage()
let ok = true

await page.goto(BASE, { waitUntil: 'networkidle' })

const title = await page.locator('h1').first().innerText()
ok &= title.includes('ImmortalWrt 固件构建工具') ? log('标题渲染正常') : fail(`标题不对：${title}`)

// 后端健康信息是通过 vite 的 /api 代理拿到的；拿不到说明代理没通
const badge = await page.locator('header').getByText(/P1-元数据层/).first().innerText()
ok &= badge.includes('P1-元数据层') ? log(`代理链路 OK：${badge}`) : fail(`代理链路异常：${badge}`)

// Tailwind 是否真的编译进了样式：body 背景应等于 --background（白），且不是默认透明
const styleProbe = await page.evaluate(() => {
  const body = getComputedStyle(document.body)
  const header = document.querySelector('header')
  // 比较 --background 时不能拿 CSS 里的字面量去比：生产构建会过 lightningcss，
  // 颜色字面量被规范化（源码里写 oklch(1 0 0)，产物里变成 oklch(100% 0 0)），
  // 而 computed style 又规范成第三种写法。dev server 不压 CSS，所以 P3 那样比"恰好"是绿的，
  // 对着内嵌产物就是假红灯。这里改成让浏览器自己算：临时挂一个用 var(--background) 的元素，
  // 比较两个 computed 值，走的是同一套规范化。
  const tmp = document.createElement('div')
  tmp.style.background = 'var(--background)'
  document.body.appendChild(tmp)
  const varBg = getComputedStyle(tmp).backgroundColor
  tmp.remove()
  return {
    bodyBg: body.backgroundColor,
    bodyFont: body.fontFamily,
    headerSticky: header ? getComputedStyle(header).position : null,
    cssVars: getComputedStyle(document.documentElement).getPropertyValue('--primary').trim(),
    bgVar: varBg,
  }
})
// body 背景应等于主题变量 --background（Tailwind v4 直接把 var 透传到 computed style）
ok &= styleProbe.bodyBg === styleProbe.bgVar && styleProbe.bodyBg !== '' ? log(`Tailwind 生效：body 背景 = --background = ${styleProbe.bodyBg}`) : fail(`Tailwind 疑似未生效：${JSON.stringify(styleProbe)}`)
ok &= styleProbe.headerSticky === 'sticky' ? log('组件 class 生效（header sticky）') : fail(`header position=${styleProbe.headerSticky}`)
ok &= styleProbe.cssVars.length > 0 ? log(`主题变量存在：--primary=${styleProbe.cssVars}`) : fail('--primary 变量缺失')

const file = await shot(page, '01-scaffold.png')
ok &= report('01 脚手架', problems)

console.log(`截图：${file}`)
await browser.close()
process.exit(ok ? 0 : 1)

function log(msg) {
  console.log(`✓ ${msg}`)
  return true
}
function fail(msg) {
  console.log(`✗ ${msg}`)
  return false
}
