/**
 * 「清除历史」确认框文案的单元测试（node --test，原生剥 TS 类型；不加 vitest 依赖）。
 *
 * 为什么单独钉这块：确认框里的数字是用户点「确认清除」前**唯一**的判断依据，
 * 而这个操作不可逆。文案算错（少报一项、把 0 说成有、字节数算串）不会报错，
 * 只会让人对着一个偏小的数字点了确认。这类 bug e2e 也看不见 —— 页面上它长得一模一样。
 *
 * 运行：`cd frontend && npm test`。
 */
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'

import { clearIbLine, clearPreviewLines, clearResultText } from './history.ts'
import type { ClearPreview, ClearResult } from '../api/types.ts'

/** `noUncheckedIndexedAccess` 下取第 n 行；取不到给空串，让断言失败信息更好读 */
function line(lines: string[], i: number): string {
  return lines[i] ?? `<缺少第 ${i} 行，实际只有 ${lines.length} 行>`
}

function preview(over: Partial<ClearPreview> = {}): ClearPreview {
  return {
    source: 'immortalwrt',
    label: 'ImmortalWrt',
    builds: 23,
    artifact_builds: 3,
    artifact_files: 8,
    artifact_bytes: 138_412_032, // 132 MiB 整
    ib_dirs: 1,
    ib_bytes: 1_610_612_736,
    blocked: false,
    blocked_builds: [],
    ...over,
  }
}

describe('clearPreviewLines', () => {
  it('记录条数那行永远在，且说明删了不能复盘', () => {
    const lines = clearPreviewLines(preview())
    assert.match(line(lines, 0), /构建记录 23 条/)
    assert.match(line(lines, 0), /不能复盘/, '要说清不可逆，别只报个数字')
  })

  it('有产物时同时给个数与字节数', () => {
    const lines = clearPreviewLines(preview())
    assert.match(line(lines, 1), /8 个/)
    assert.match(line(lines, 1), /132\.0 MB/)
    assert.match(line(lines, 1), /3 条构建/, '要说清这些文件属于几条构建')
  })

  it('一个产物文件都没有时，说清是"文件没了、记录还在"而不是空白', () => {
    const lines = clearPreviewLines(preview({ artifact_builds: 0, artifact_files: 0, artifact_bytes: 0 }))
    assert.equal(lines.length, 2)
    assert.match(line(lines, 1), /没有/)
    assert.match(line(lines, 1), /记录还留着/, '保留策略删过文件的情况要点名，别让用户以为记录也没了')
  })

  it('0 条构建时不报出"0 个 / 0 B"这种废话', () => {
    const lines = clearPreviewLines(preview({ builds: 0, artifact_builds: 0, artifact_files: 0, artifact_bytes: 0 }))
    assert.match(line(lines, 0), /构建记录 0 条/)
    assert.doesNotMatch(line(lines, 1), /0 个 \/ 0 B/)
  })
})

describe('clearIbLine', () => {
  it('有组合时报个数与体积', () => {
    // fmtBytes 对 <10 的值保留两位小数（1.50 GB），这里钉住用户实际看到的样子
    assert.match(clearIbLine(preview()), /1 个组合 \/ 1\.50 GB/)
  })

  it('没有组合时也要说，别让勾选框看起来是坏的', () => {
    const s = clearIbLine(preview({ ib_dirs: 0, ib_bytes: 0 }))
    assert.match(s, /没有缓存组合/)
    assert.match(s, /0 个/)
  })

  it('扫不动（ib_error）与"真的没有缓存"是两句话', () => {
    // 都显示成"0 个"的话，用户会以为没东西可清而放过它，
    // 而实际上缓存还占着盘 —— 原因必须说出来
    const s = clearIbLine(preview({ ib_dirs: 0, ib_bytes: 0, ib_error: '读不到工具链缓存 /data/ib_cache：连接超时' }))
    assert.match(s, /读不到/)
    assert.match(s, /连接超时/)
    assert.doesNotMatch(s, /没有缓存组合/)
  })
})

describe('clearResultText', () => {
  it('只删记录不删缓存时，不提工具链', () => {
    const r: ClearResult = {
      source: 'immortalwrt',
      deleted_builds: 5,
      deleted_events: 120,
      deleted_artifact_rows: 5,
      artifact_dirs: 2,
      freed_bytes: 20_971_520, // 20 MiB
      ib: false,
      ib_dirs: 0,
      ib_freed_bytes: 0,
      remote_build_dirs: [],
      failed: [],
    }
    const s = clearResultText(r)
    assert.match(s, /5 条构建记录/)
    assert.match(s, /120 行日志/)
    assert.match(s, /2 个产物目录/)
    assert.doesNotMatch(s, /工具链/, '没清缓存就别提，免得用户以为连缓存一起删了')
  })

  it('勾了缓存且真删掉了才报工具链那一段', () => {
    const r: ClearResult = {
      source: 'immortalwrt',
      deleted_builds: 1,
      deleted_events: 10,
      deleted_artifact_rows: 1,
      artifact_dirs: 1,
      freed_bytes: 1024,
      ib: true,
      ib_dirs: 2,
      ib_freed_bytes: 3_221_225_472,
      remote_build_dirs: [],
      failed: [],
    }
    assert.match(clearResultText(r), /工具链缓存 2 个组合 \/ 3\.00 GB/)
  })

  it('有没删干净的路径时要顶到结论后面说', () => {
    const r: ClearResult = {
      source: 'openwrt',
      deleted_builds: 1,
      deleted_events: 1,
      deleted_artifact_rows: 1,
      artifact_dirs: 0,
      freed_bytes: 0,
      ib: false,
      ib_dirs: 0,
      ib_freed_bytes: 0,
      remote_build_dirs: [],
      failed: ['/data/builds/b1：Permission denied'],
    }
    const s = clearResultText(r)
    assert.match(s, /1 处没删干净/)
    assert.match(s, /Permission denied/, '要把后端给的原因原样带出来，别吞掉')
  })
})