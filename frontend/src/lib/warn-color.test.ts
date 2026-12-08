/**
 * 防回归：不许再写 `text-warn` 当**文字**颜色。
 *
 * 背景：设计系统里 `--warn` 是**背景**色令牌（浅色主题下是接近白的淡黄，
 * 专门配 `bg-warn` 用），文字色是另一个令牌 `--warn-foreground`（深棕）。
 * 把 `text-warn` 当文字色写在浅色主题下对比度约 1.1:1 —— WCAG 要求 4.5:1，
 * 也就是说字几乎看不见，但代码看着完全正常、构建也不报错。
 * 全站有 9 处这么写过，2026-12-05 一次性修掉。
 *
 * 为什么用测试而不是 lint 规则：oxlint 没有"检查 Tailwind 类名语义"这类规则，
 * 加自定义插件的成本远大于收益。一条 20 行的扫描测试能达到同样目的，
 * 而且跟着 `npm test` 一起跑。
 *
 * 正确的写法：
 * - 文字 / 图标颜色 → `text-warn-foreground`
 * - 背景 → `bg-warn`（或 `bg-warn/10` 这类带透明度的）
 * - 边框 → `border-warn` / `border-warn/50`
 */
import assert from 'node:assert/strict'
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'

const SRC = fileURLToPath(new URL('../', import.meta.url))

function tsxFiles(dir: string, out: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name)
    if (statSync(p).isDirectory()) tsxFiles(p, out)
    else if (name.endsWith('.tsx')) out.push(p)
  }
  return out
}

/** 裸的 `text-warn`：后面不接 `-` 才算（`text-warn-foreground` 是对的写法） */
const BARE = /(^|[^-])\btext-warn\b(?!-)/

describe('text-warn 只当背景/边框令牌用，不当文字色', () => {
  it('src 下的 .tsx 里没有裸 text-warn', () => {
    const bad: string[] = []
    for (const file of tsxFiles(SRC)) {
      const lines = readFileSync(file, 'utf8').split('\n')
      lines.forEach((line, i) => {
        const t = line.trim()
        // 跳过整行注释：文档里解释这条规则时必然会提到 `text-warn` 这个词本身
        if (t.startsWith('//') || t.startsWith('*') || t.startsWith('/*')) return
        if (BARE.test(line)) bad.push(`${file.slice(SRC.length)}:${i + 1}: ${t}`)
      })
    }
    assert.deepEqual(
      bad,
      [],
      `这些地方把 --warn（背景色令牌）当成了文字色，浅色主题下几乎看不见：\n${bad.join('\n')}\n文字请用 text-warn-foreground。`,
    )
  })

  it('确实有地方在用 text-warn-foreground（别把规则写成空转）', () => {
    // 这条是元测试：如果上面那条因为扫描路径写错而永远通过，这里会先炸
    let hits = 0
    for (const file of tsxFiles(SRC)) {
      hits += readFileSync(file, 'utf8').match(/text-warn-foreground/g)?.length ?? 0
    }
    assert.ok(hits >= 9, `扫到 ${hits} 处 text-warn-foreground，比修掉的那 9 处还少 —— 扫描路径大概写错了`)
  })
})