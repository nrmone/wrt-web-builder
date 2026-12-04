/**
 * 「根文件系统底盘」门的前端单测（node --test，Node ≥23.6 原生剥 TS 类型；不加 vitest 依赖）。
 *
 * 为什么钉这块：`imageFormatErrors()` 是后端 `spec.rs::check()` 的镜像（field/code/message 一字不差）。
 * 两边不一致的表现不是崩溃，而是「前端显示校验通过 → 提交后才被打回」，或更糟：
 * 前端拦了一条后端没拦的（同一份配方网页建不了、API 能建）。
 * 这条规则源自 2026-12-04 线上现场（构建 b20261204-102121-a8717d）：
 * x86 只勾 UEFI 引导 + VMDK，页面「校验通过」、构建报成功，产物只有 kernel.bin ——
 * 因为 ISO / 虚拟盘 / 整盘都不是独立产物，squashfs / ext4 都没勾就没有底盘。
 *
 * 运行：`cd frontend && npm run test:unit`。
 */
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'

import {
  DERIVED_FIELDS,
  NEEDS_ROOTFS_MESSAGE,
  ROOTFS_BASE_FIELDS,
  imageFormatErrors,
  needsRootfsBase,
  partsizeApplicable,
} from './imageformats.ts'

import { DEFAULT_IMAGE_FORMATS } from '../api/types.ts'
import type { BuildSpec, ImageFormatsSpec } from '../api/types.ts'

function makeSpec(target: string, subtarget: string, fmts: Partial<ImageFormatsSpec> = {}): BuildSpec {
  return {
    version: '25.12.2',
    target,
    subtarget,
    profile_key: 'generic',
    packages: [],
    thirdparty: [],
    thirdparty_refresh: false,
    pppoe: { enabled: false, username: '', password: '' },
    lan_ip: '192.168.1.1',
    hostname: '',
    root_password: '',
    ipv6: true,
    image_formats: { ...DEFAULT_IMAGE_FORMATS, ...fmts },
  }
}

describe('底盘表的形状（与后端 imagefmt.rs 同构）', () => {
  it('两表都在开关字段内、互不重叠，targz 既不是底盘也不是派生', () => {
    const fields = Object.keys(DEFAULT_IMAGE_FORMATS).filter((k) => k !== 'target_rootfs_partsizes')
    for (const k of [...ROOTFS_BASE_FIELDS, ...DERIVED_FIELDS]) {
      assert.ok(fields.includes(k), `${k} 得是真实的开关字段`)
    }
    assert.ok(!ROOTFS_BASE_FIELDS.includes('target_rootfs_targz' as never))
    assert.ok(!DERIVED_FIELDS.includes('target_rootfs_targz' as never), 'targz 不算底盘也不算派生，单独勾合法')
    for (const b of ROOTFS_BASE_FIELDS) {
      assert.ok(!DERIVED_FIELDS.includes(b), `${b} 不该同时出现在两张表里`)
    }
  })
})

describe('needsRootfsBase（与后端 needs_rootfs_base 同一判据）', () => {
  it('线上现场：x86 只勾 grub_efi + vmdk，无底盘 → 判真', () => {
    const f: ImageFormatsSpec = {
      ...DEFAULT_IMAGE_FORMATS,
      grub_images: false,
      grub_efi_images: true,
      vmdk_images: true,
      target_rootfs_squashfs: false,
    }
    assert.equal(needsRootfsBase(f, 'x86'), true)
    // 补上 ext4 底盘就放行（给用户的修法）
    assert.equal(needsRootfsBase({ ...f, target_rootfs_ext4fs: true }, 'x86'), false)
  })

  it('派生那一路不按机型放宽：路由器上 ISO / 虚拟盘同样判真', () => {
    const noBoot = { ...DEFAULT_IMAGE_FORMATS, grub_images: false, grub_efi_images: false, target_rootfs_squashfs: false }
    assert.equal(needsRootfsBase({ ...noBoot, iso_images: true }, 'ath79'), true)
    assert.equal(needsRootfsBase({ ...noBoot, vdi_images: true }, 'armsr'), true)
  })

  it('引导那一路只数真门控的开关：armsr / 路由器的空操作引导不单独触发', () => {
    // 引导按页面默认（两个都勾着）—— 与后端 needs_rootfs_base_matrix 同一份输入
    const targzOnly: ImageFormatsSpec = {
      ...DEFAULT_IMAGE_FORMATS,
      target_rootfs_squashfs: false,
      target_rootfs_targz: true,
      target_rootfs_partsizes: null,
    }
    assert.equal(needsRootfsBase(targzOnly, 'ath79'), false, 'ath79 只勾 targz：引导是空操作，交给产物闸兜，不在这条误伤')
    assert.equal(needsRootfsBase(targzOnly, 'armsr'), false, 'armsr 的引导开关不门控')
    assert.equal(needsRootfsBase(targzOnly, 'x86'), true, 'x86 上引导真门控 combined/ISO/虚拟盘')
    assert.equal(needsRootfsBase(targzOnly, 'loongarch64'), true, 'loongarch64 的整盘只有 EFI 那条路')
  })

  it('默认选择（squashfs 底盘）永远不触发', () => {
    assert.equal(needsRootfsBase(DEFAULT_IMAGE_FORMATS, 'x86'), false)
    assert.equal(needsRootfsBase(DEFAULT_IMAGE_FORMATS, 'ath79'), false)
  })
})

describe('imageFormatErrors 镜像后端（field/code/message）', () => {
  it('把 b20261204-102121 的 spec 原样构造 → 必须 error 且 code/field 正确', () => {
    const spec = makeSpec('x86', '64', {
      grub_images: false,
      grub_efi_images: true,
      vmdk_images: true,
      target_rootfs_squashfs: false,
      target_rootfs_partsizes: 512,
    })
    const errs = imageFormatErrors(spec)
    const hit = errs.find((e) => e.code === 'image_format_needs_rootfs')
    assert.ok(hit, `vmdk 无底盘必须被前端先拦：${JSON.stringify(errs)}`)
    assert.equal(hit.field, 'image_formats.rootfs', '错误挂在「镜像格式」分组下（面板按这个 field 取 problem）')
    for (const frag of ['squashfs', 'ext4', 'rootfs.tar.gz', 'b20261204-102121-a8717d']) {
      assert.ok(hit.message.includes(frag), `文案缺关键子串 ${frag}`)
    }
    assert.equal(hit.message, NEEDS_ROOTFS_MESSAGE, 'message 就是那份常量（与后端一字不差由后端测试钉常量本身）')
  })

  it('同一份补上 target_rootfs_ext4fs → 0 条错误（这就是给用户的修法）', () => {
    const spec = makeSpec('x86', '64', {
      grub_images: false,
      grub_efi_images: true,
      vmdk_images: true,
      target_rootfs_squashfs: false,
      target_rootfs_ext4fs: true,
      target_rootfs_partsizes: 512,
    })
    assert.deepEqual(imageFormatErrors(spec), [])
    assert.equal(partsizeApplicable(spec.image_formats), true, '勾了 ext4 / vmdk 时滑块应当可用')
  })

  it('ath79 只勾 targz → 0 条（不误伤；能不能出固件交给产物闸说破）', () => {
    const spec = makeSpec('ath79', 'generic', {
      grub_images: false,
      grub_efi_images: false,
      target_rootfs_squashfs: false,
      target_rootfs_targz: true,
      target_rootfs_partsizes: null,
    })
    assert.deepEqual(imageFormatErrors(spec), [])
  })

  it('空组与底盘门不叠加：八个全关仍只报 image_format_group_empty', () => {
    const spec = makeSpec('x86', '64', {
      grub_images: false,
      grub_efi_images: false,
      iso_images: false,
      qcow2_images: false,
      vdi_images: false,
      vmdk_images: false,
      vhdx_images: false,
      target_rootfs_squashfs: false,
      target_rootfs_ext4fs: false,
      target_rootfs_targz: false,
    })
    const errs = imageFormatErrors(spec)
    const codes = errs.map((e) => e.code).sort()
    assert.deepEqual(codes, ['image_format_group_empty', 'image_format_group_empty'], JSON.stringify(errs))
  })
})
