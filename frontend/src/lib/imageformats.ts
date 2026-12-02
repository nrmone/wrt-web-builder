/**
 * 第 6 步「镜像格式」的选项表与前端校验。
 *
 * 这里每一条校验都照抄后端 `spec.rs::check()` 的镜像格式部分（field/code/message 一字不差），
 * 与 lib/network.ts 同一个道理：前端先拦是为了省往返，真正判据在后端；
 * 两边不一致的表现只是"提交后才报错"，不会前端放行后端又按另一套标准。
 *
 * 字段名 = 后端 `CONFIG_<大写>` 符号去掉 `CONFIG_` 后的小写，
 * 前端 key / spec 字段 / `.config` 符号三处共用一套名字（后端由
 * `crates/server/src/build/imagefmt.rs::FORMATS` 钉死这条机械映射）。
 */
import type { BuildSpec, ImageFormatsSpec, SpecProblem } from '@/api/types'

export interface FormatDef {
  field: keyof ImageFormatsSpec
  /** 写进 ImageBuilder `.config` 的 Kconfig 符号 */
  config: string
  /** 分组：引导镜像 / 镜像格式。与后端「两组各至少选一个」一一对应 */
  group: 'boot' | 'format'
  label: string
  /** 一行中文解释（含工具依赖 —— 缺工具时构建前预检会拦，文案要提前说） */
  hint: string
}

export const FORMAT_DEFS: FormatDef[] = [
  {
    field: 'grub_images',
    config: 'CONFIG_GRUB_IMAGES',
    group: 'boot',
    label: 'BIOS 引导镜像 (GRUB_IMAGES)',
    hint: 'BIOS 引导的整盘镜像（combined.img.gz）；x86 上它还是 ISO 与虚拟盘的二级开关',
  },
  {
    field: 'grub_efi_images',
    config: 'CONFIG_GRUB_EFI_IMAGES',
    group: 'boot',
    label: 'UEFI 引导镜像 (GRUB_EFI_IMAGES)',
    hint: 'UEFI 引导的整盘镜像（combined-efi.img.gz）；x86 上 ISO/虚拟盘的 EFI 变体靠它',
  },
  {
    field: 'iso_images',
    config: 'CONFIG_ISO_IMAGES',
    group: 'format',
    label: 'ISO 镜像 (ISO_IMAGES)',
    hint: '构建生成可引导 ISO；需要构建机装了 mkisofs/genisoimage/xorriso 之一 —— 工具链包里那个 mkisofs 只是指向系统 genisoimage 的软链，机器没装会在构建前直接报错拦下',
  },
  {
    field: 'qcow2_images',
    config: 'CONFIG_QCOW2_IMAGES',
    group: 'format',
    label: 'qcow2 虚拟盘 (QCOW2_IMAGES)',
    hint: '用 qemu-img 转 qcow2（KVM/QEMU 常用）；构建机缺 qemu-img 会在下载包之前被拦下',
  },
  {
    field: 'vdi_images',
    config: 'CONFIG_VDI_IMAGES',
    group: 'format',
    label: 'VirtualBox 虚拟盘 (VDI_IMAGES)',
    hint: '用 qemu-img 转 VDI；构建机缺 qemu-img 会在下载包之前被拦下',
  },
  {
    field: 'vmdk_images',
    config: 'CONFIG_VMDK_IMAGES',
    group: 'format',
    label: 'VMware 虚拟盘 (VMDK_IMAGES)',
    hint: '用 qemu-img 转 VMDK；构建机缺 qemu-img 会在下载包之前被拦下',
  },
  {
    field: 'vhdx_images',
    config: 'CONFIG_VHDX_IMAGES',
    group: 'format',
    label: 'Hyper-V 虚拟盘 (VHDX_IMAGES)',
    hint: '用 qemu-img 转 VHDX；构建机缺 qemu-img 会在下载包之前被拦下',
  },
  {
    field: 'target_rootfs_squashfs',
    config: 'CONFIG_TARGET_ROOTFS_SQUASHFS',
    group: 'format',
    label: 'squashfs 文件系统 (TARGET_ROOTFS_SQUASHFS)',
    hint: '编 squashfs 根文件系统 —— 路由器 sysupgrade 镜像的默认形态，一般别关',
  },
  {
    field: 'target_rootfs_ext4fs',
    config: 'CONFIG_TARGET_ROOTFS_EXT4FS',
    group: 'format',
    label: 'ext4 镜像 (TARGET_ROOTFS_EXT4FS)',
    hint: '构建生成 ext4 格式的镜像（可写文件系统）；多数路由器机型不认 ext4 的 sysupgrade',
  },
  {
    field: 'target_rootfs_targz',
    config: 'CONFIG_TARGET_ROOTFS_TARGZ',
    group: 'format',
    label: '根文件系统归档 (TARGET_ROOTFS_TARGZ)',
    hint: '产出 rootfs.tar.gz（不是能刷的固件）；官方清单里没有这个文件时会标注「按你选的格式生成」',
  },
]

/** 两组各自的空组错误，与后端 spec.rs::check() 的 field/code/message 完全一致 */
export function imageFormatErrors(spec: BuildSpec): SpecProblem[] {
  const f = spec.image_formats
  const out: SpecProblem[] = []
  if (!f.grub_images && !f.grub_efi_images) {
    out.push({
      field: 'image_formats.boot',
      code: 'image_format_group_empty',
      message: '引导镜像至少要选一个（GRUB / GRUB EFI）：两个都不选时，x86 上的整盘镜像、ISO、qcow2/vdi/vmdk/vhdx 全都不会产出',
    })
  }
  if (
    !(
      f.iso_images ||
      f.qcow2_images ||
      f.vdi_images ||
      f.vmdk_images ||
      f.vhdx_images ||
      f.target_rootfs_squashfs ||
      f.target_rootfs_ext4fs ||
      f.target_rootfs_targz
    )
  ) {
    out.push({
      field: 'image_formats.rootfs',
      code: 'image_format_group_empty',
      message: '镜像格式至少要选一个（squashfs / ext4 / targz / iso / qcow2 / vdi / vmdk / vhdx）：一个都不选就没有任何根文件系统，固件刷不进',
    })
  }
  return out
}

/**
 * 机型相关提示（只有勾了对应项才显示）。文案来自实测的包内规则：
 * - x86：ISO/qcow2/vdi/vmdk/vhdx 还要经过 `IMAGES-$(CONFIG_GRUB_IMAGES)` /
 *   `IMAGES-$(CONFIG_GRUB_EFI_IMAGES)` 二级门（target/linux/x86/image/Makefile）；
 * - armsr：qcow2/vmdk 直接进 IMAGES-y，没有二级门；
 * - 路由器机型（ath79 这类）：官方机型定义里根本没有 GRUB/ISO/虚拟盘这些开关，
 *   勾了静默无效；只选 ext4 可能产出刷不进的 sysupgrade。
 */
export function targetHints(target: string, f: ImageFormatsSpec): string[] {
  const out: string[] = []
  const wantsFormat = f.iso_images || f.qcow2_images || f.vdi_images || f.vmdk_images || f.vhdx_images
  if (target === 'x86' && wantsFormat) {
    if (!f.grub_images && f.grub_efi_images) {
      out.push('x86 上 ISO / 虚拟盘还要经过引导镜像这道二级开关：只勾了 UEFI 引导，所以只会产出带 -efi. 的变体（如 *-efi.qcow2），BIOS 版不会生成。')
    }
    if (f.grub_images && !f.grub_efi_images) {
      out.push('x86 上 ISO / 虚拟盘还要经过引导镜像这道二级开关：只勾了 BIOS 引导，所以只会产出不带 -efi. 的变体，UEFI 版不会生成。')
    }
  }
  if (target === 'armsr' && (f.qcow2_images || f.vmdk_images)) {
    out.push('armsr 的 qcow2 / vmdk 不经过引导开关（实测包内规则），引导两项只影响 combined 系列镜像。')
  }
  if (target !== 'x86' && target !== 'armsr') {
    const bootOrVirtual = f.grub_images || f.grub_efi_images || f.iso_images || f.qcow2_images || f.vdi_images || f.vmdk_images || f.vhdx_images
    if (bootOrVirtual) {
      out.push('路由器机型（如 ath79）的机型定义里没有引导 / ISO / 虚拟盘这些开关：勾了不会报错，但也不会产出对应文件（日志里能看到「已写入但机型不认」）。')
    }
    if (!f.target_rootfs_squashfs) {
      out.push('没勾 squashfs：路由器机型的 sysupgrade 就是按 squashfs 拼的 —— 真机实测（ath79）关掉它 make 会正常跑完，但产物目录里一个固件都没有，构建会在产物检查这步报 artifact_missing。ext4 补不了这个缺口：机型定义不引用 ext4 产物，勾了只会让构建机多算一份用不上的镜像。')
    }
  }
  return out
}

/** 提交前摘要 / 历史详情用的一句话：启用项的简短中文名列表（去掉括号里的符号名，那是给排错用的） */
export function formatSummaryList(f: ImageFormatsSpec): string {
  const on = FORMAT_DEFS.filter((d) => f[d.field]).map((d) => d.label.split(' (')[0])
  return on.length > 0 ? on.join('、') : '（无）'
}
