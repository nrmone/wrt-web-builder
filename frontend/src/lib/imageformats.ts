/**
 * 第 7 步「镜像格式」的选项表与前端校验。
 *
 * 这里每一条校验都照抄后端 `spec.rs::check()` 的镜像格式部分（field/code/message 一字不差），
 * 与 lib/network.ts 同一个道理：前端先拦是为了省往返，真正判据在后端；
 * 两边不一致的表现只是"提交后才报错"，不会前端放行后端又按另一套标准。
 *
 * 字段名 = 后端 `CONFIG_<大写>` 符号去掉 `CONFIG_` 后的小写，
 * 前端 key / spec 字段 / `.config` 符号三处共用一套名字（后端由
 * `crates/server/src/build/imagefmt.rs::FORMATS` 钉死这条机械映射）。
 */
import type { BuildSpec, ImageFormatsSpec, OfficialImage, SpecProblem } from '@/api/types'

/** 10 个开关的字段名（不含根分区大小那个三态字段） */
export type BoolFormatField = Exclude<keyof ImageFormatsSpec, 'target_rootfs_partsizes'>

export interface FormatDef {
  /**
   * 开关型字段。`target_rootfs_partsizes` 不是开关（它是三态的尺寸），故意排除在这个名字之外：
   * 否则 `<Switch checked={...}>` 会拿到 `number | null`，类型上就拦住了“把尺寸当开关”的写法。
   */
  field: BoolFormatField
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
    hint: 'BIOS 引导的整盘镜像（combined.img.gz）；只有 x86 有这个开关（loongarch64 / armsr / 路由器上 Kconfig 里就没这一项）',
  },
  {
    field: 'grub_efi_images',
    config: 'CONFIG_GRUB_EFI_IMAGES',
    group: 'boot',
    label: 'UEFI 引导镜像 (GRUB_EFI_IMAGES)',
    hint: 'UEFI 引导的整盘镜像（combined-efi.img.gz）；x86 与 loongarch64 靠它出整盘（loongarch64 只有这一个引导开关），x86 上 ISO/虚拟盘的 EFI 变体也靠它',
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
    hint: '构建生成 ext4 格式的镜像（可写文件系统）：SD/eMMC 起步的机型（树莓派、Rockchip、sunxi、mvebu 这类）常靠它出固件，flash 路由器多半不认 —— 你这台认不认看下面的机型提示',
  },
  {
    field: 'target_rootfs_targz',
    config: 'CONFIG_TARGET_ROOTFS_TARGZ',
    group: 'format',
    label: '根文件系统归档 (TARGET_ROOTFS_TARGZ)',
    hint: '产出 rootfs.tar.gz（不是能刷的固件）；官方清单里没有这个文件时会标注「按你选的格式生成」',
  },
]

/**
 * 根分区大小（`CONFIG_TARGET_ROOTFS_PARTSIZE`）的口径：默认值与范围只写这一份，
 * 面板、校验、摘要、提交前概览、历史页都从这里取 —— 否则会出现“界面上写 160–8192、
 * 后端拦的是另一个区间”这种漂移（跟 FORMAT_DEFS 同一道理）。
 *
 * 300 不是随手选的：上游 Kconfig 是 `default 300 if BUILDBOT` / `default 160`，
 * 官方 x86-64 25.12.2 ImageBuilder 的 `.config` 实测就是 300；下限 160 是上游非 BUILDBOT 默认。
 * 证据与实测边界见 `plans/research-kernel-rootfs-partsize.md`。
 */
export const PARTSIZE = {
  field: 'target_rootfs_partsizes',
  config: 'CONFIG_TARGET_ROOTFS_PARTSIZE',
  def: 300,
  min: 160,
  max: 8192,
} as const

/**
 * 引导开关在某个 target 上的**真实作用**，与后端 `build/imagefmt.rs::BootEffect` / `boot_effect()`
 * 同构（上游源码行号列在后端那个枚举的注释里，实测结果见 内部设计记录 04 §9.8）。
 *
 * 为什么两边各存一份而不是查接口：前端要在选完机型那一刻就决定“置不置灰、文案怎么说”，
 * 不想多一次往返（与 `imageFormatErrors` 照抄后端校验同一个思路）。
 * 不这样做的代价：之前后端按 x86 拦、前端按“不是 x86/armsr 就是路由器”讲，
 * 于是 loongarch64 上前端说“引导开关无效”、用户关掉 UEFI，结果拿回一个不能引导的裸 rootfs。
 */
export type BootEffect = 'gates' | 'no-gate' | 'no-symbol'

const BOOT_FIELDS: BoolFormatField[] = ['grub_images', 'grub_efi_images']

/** 没列在这个表里的 target = 两个引导开关都不存在（ath79 / ramips / …） */
const BOOT_EFFECTS: Record<string, Partial<Record<BoolFormatField, BootEffect>>> = {
  x86: { grub_images: 'gates', grub_efi_images: 'gates' },
  loongarch64: { grub_efi_images: 'gates' },
  armsr: { grub_efi_images: 'no-gate' },
}

/** 非引导字段返 `null`（= 这张表不管它），不能当成“无效”去置灰一个开关 */
export function bootEffect(target: string, field: BoolFormatField): BootEffect | null {
  if (!BOOT_FIELDS.includes(field)) return null
  return BOOT_EFFECTS[target]?.[field] ?? 'no-symbol'
}

/** 本机型上“关掉真的会少产物”的引导字段（校验用它，与后端 `boot_gating_fields` 同口径） */
export function bootGatingFields(target: string): BoolFormatField[] {
  return BOOT_FIELDS.filter((fl) => bootEffect(target, fl) === 'gates')
}

/** 无效引导开关的提示文案（与后端 `BootEffect::label()` 保持同一句话） */
export function bootEffectLabel(e: BootEffect): string {
  if (e === 'gates') return ''
  return e === 'no-gate'
    ? '开关存在，但机型 Makefile 不拿它当门（空操作）'
    : 'Kconfig 里没有这个开关（写进 .config 是空操作）'
}

/** 引导组报错文案：与后端 `spec.rs::boot_group_message()` 一字不差 */
function bootGroupMessage(target: string): string {
  if (target === 'x86') {
    return '引导镜像至少要选一个（GRUB / GRUB EFI）：两个都不选时，x86 上的整盘镜像、ISO、qcow2/vdi/vmdk/vhdx 全都不会产出'
  }
  if (target === 'loongarch64') {
    return 'loongarch64 上只有 UEFI 引导开关（CONFIG_GRUB_EFI_IMAGES）有效：BIOS 那个开关这个机型根本没有，而 UEFI 一关，它唯一的整盘镜像 *-combined-efi.img(.gz) 就不产出 —— 剩下的裸 rootfs 不能引导，而 make 会正常退出 0'
  }
  const symbols = bootGatingFields(target)
    .map((fl) => FORMAT_DEFS.find((d) => d.field === fl)?.config ?? fl)
    .join(' / ')
  return `${target} 上引导镜像至少要选一个（本机型有效的引导开关：${symbols}）：都不选就没有可引导的整盘镜像`
}

/**
 * 哪些格式会用到根分区大小 —— 与后端 `build/imagefmt.rs::PARTSIZE_CONSUMERS` 一一对应。
 * ISO 与 targz 不在里面不是遗漏：`Build/iso` 只有 `mkisofs -R -b …`（全程没有分区/尺寸参数），
 * targz 是 `tar | gzip`（没有尺寸概念）。
 */
export const PARTSIZE_CONSUMERS: (keyof ImageFormatsSpec)[] = [
  'qcow2_images',
  'vdi_images',
  'vmdk_images',
  'vhdx_images',
  'target_rootfs_squashfs',
  'target_rootfs_ext4fs',
]

/** 本次所选格式里有没有用到根分区大小的（= 滑块与尺寸框能不能编辑）。 */
export function partsizeApplicable(f: ImageFormatsSpec): boolean {
  return PARTSIZE_CONSUMERS.some((k) => f[k])
}

/**
 * 「根文件系统底盘」门 —— 与后端 `build/imagefmt.rs::ROOTFS_BASE_FIELDS / DERIVED_FIELDS /
 * needs_rootfs_base()` 同构（上游 Kconfig 依赖与真机现场见后端那节的注释与 内部设计记录 04 §9.10）。
 *
 * ISO / qcow2 / vdi / vmdk / vhdx 与本机型的整盘引导都从 `root.squashfs` / `root.ext4` 派生：
 * squashfs / ext4 一档都不勾时必然零产物，而 `make image` 照常退出 0、构建会“成功”。
 * 不拦的现场就是页面显示「校验通过」、跑满 10 分钟只回来一个 kernel.bin（构建 b20261204-102121-a8717d）。
 */
export const ROOTFS_BASE_FIELDS: BoolFormatField[] = ['target_rootfs_squashfs', 'target_rootfs_ext4fs']
export const DERIVED_FIELDS: BoolFormatField[] = ['iso_images', 'qcow2_images', 'vdi_images', 'vmdk_images', 'vhdx_images']

/** 至少勾了一档底盘（squashfs 或 ext4）？ */
export function hasRootfsBase(f: ImageFormatsSpec): boolean {
  return ROOTFS_BASE_FIELDS.some((k) => f[k])
}

/** 「勾了派生格式或本机型真门控的引导，但一档底盘都没勾」= 必然零产物（与后端同一判据）。 */
export function needsRootfsBase(f: ImageFormatsSpec, target: string): boolean {
  if (hasRootfsBase(f)) return false
  return DERIVED_FIELDS.some((k) => f[k]) || bootGatingFields(target).some((fl) => f[fl])
}

/** 底盘错误文案：与后端 `imagefmt::NEEDS_ROOTFS_MESSAGE` 一字不差（沿用本文件开头那条约定） */
export const NEEDS_ROOTFS_MESSAGE =
  '勾了 ISO / qcow2 / vdi / vmdk / vhdx 或整盘引导镜像，就必须至少勾一档根文件系统（squashfs 或 ext4）当底盘：' +
  '这些文件不是独立产物 —— ImageBuilder 先按 squashfs / ext4 编出 `root.squashfs` / `root.ext4`，再拼 `combined` / `combined-efi` 整盘，' +
  '再 `qemu-img convert` 成 vmdk / qcow2 / vdi / vhdx。两档都不勾就没有底盘：`make image` 会正常退出 0，' +
  '但产物目录里只剩 `kernel.bin` 和 manifest，一个能刷、能开的镜像都没有（25.12.2 x86-64/generic 真机实测，见构建 b20261204-102121-a8717d）。\n' +
  '要 VMware / VirtualBox 虚拟机镜像就勾 ext4（可写根分区，配合下面“根分区大小”）；要 squashfs 那条路就勾 squashfs。\n' +
  '`rootfs.tar.gz`（targz）不算底盘，它没有块设备文件。'

/** 范围错：field/code/message 与后端 `spec.rs::check()` 一字不差（同本文件开头那条约定） */
export function partsizeErrors(f: ImageFormatsSpec): SpecProblem[] {
  const n = f[PARTSIZE.field]
  if (typeof n !== 'number' || (n >= PARTSIZE.min && n <= PARTSIZE.max)) return []
  return [
    {
      field: `image_formats.${PARTSIZE.field}`,
      code: 'rootfs_partsize_range',
      message:
        `启用覆盖时根分区大小必须是 ${PARTSIZE.min}–${PARTSIZE.max} 之间的整数（MiB），默认 ${PARTSIZE.def}：现在填的是 ${n}（清空或非数字按 0 处理）。` +
        '\n填太小：构建期直接 `make_ext4fs … out of space?`（官方默认包集实测 32 MiB 就装不下）；' +
        '\n不拦超大值：构建会成功、但虚拟机里的盘大得不对劲（MBR 分区表 >2 TiB 实际不可用）。' +
        '\n想沿用官方尺寸就把这个选项关掉（不覆盖）',
    },
  ]
}

/** 一句话说明当前尺寸状态（面板摘要 / 提交前概览 / 配方列表都用它） */
export function partsizeSummary(f: ImageFormatsSpec): string {
  if (!partsizeApplicable(f)) return '不适用（本次所选格式不使用）'
  const n = f[PARTSIZE.field]
  return typeof n === 'number' ? `${n} MiB（开覆盖）` : '跟随机型默认'
}

/**
 * 历史页用：那次构建**回读 `.config` 后真正生效**的根分区大小（不是页面上当时填的）。
 * `undefined` = 老构建（功能上线前）没记这个字段 → 显示“没有记录”，不拿默认值冒充。
 * `null` = 本次压根没写这一行（机型 `.config` 没这个符号，且本次勾的格式都不读它）。
 */
export function effectivePartsizeText(f?: ImageFormatsSpec): string {
  const v = (f ? f[PARTSIZE.field] : undefined) as number | null | undefined
  if (v === undefined) return '—（该构建没有记录）'
  if (v === null) return '—（本次没写这一行：机型 `.config` 里没有这个符号，而本次也没有格式读它）'
  return `${v} MiB（回读 .config 的生效值）`
}

/**
 * 两组各自的空组错误，与后端 spec.rs::check() 的 field/code/message 完全一致。
 * 引导组只在**这个机型的 Makefile 真拿它当门**时判（x86 两个、loongarch64 只有 EFI、
 * armsr 与路由器不门控 → 不拦）；不拦的后果写在 `bootGroupMessage` 里。
 */
export function imageFormatErrors(spec: BuildSpec): SpecProblem[] {
  const f = spec.image_formats
  const out: SpecProblem[] = []
  const gating = bootGatingFields(spec.target)
  if (gating.length > 0 && !gating.some((fl) => f[fl])) {
    out.push({
      field: 'image_formats.boot',
      code: 'image_format_group_empty',
      message: bootGroupMessage(spec.target),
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
  // 底盘门：与后端 `spec.rs::check()` 同一条（field 同为 image_formats.rootfs，挂在「镜像格式」分组下）。
  // 空组与底盘门不会同时命中这条常见形态：勾了派生格式就不会触发空组。
  if (needsRootfsBase(f, spec.target)) {
    out.push({
      field: 'image_formats.rootfs',
      code: 'image_format_needs_rootfs',
      message: NEEDS_ROOTFS_MESSAGE,
    })
  }
  // 根分区大小：只在前端“开覆盖”（存的是数字）时校范围；`null` = 不覆盖，永远合法
  out.push(...partsizeErrors(f))
  return out
}

/**
 * 官方 `profiles.json` 里算“根文件系统”的那几档。`initramfs` 不算（那是刷不进闪存的
 * 内核+initramfs），`filesystem` 缺失的 bootloader 条目（`bl31-uboot.fip`、`preloader.bin`…）也不算。
 */
const ROOTFS_NAMES: readonly string[] = ['squashfs', 'ext4', 'targz', 'ubifs', 'jffs2']

/**
 * 这个机型**官方**到底出哪几档根文件系统 —— 数据就是 `/api/device` 里的 `images[]`（与产物对账用的同一份）。
 *
 * 为什么拿它当判据而不是再建一张 target 名单：同一 target 内部也不一样 ——
 * `ipq40xx` 大部分板子只出 squashfs，但 `…-squashfs-emmc.img.gz` 这种存在；
 * `ath79` 里 91 台（25.12.2）官方只列 `…-initramfs-kernel.bin`。
 *
 * 返回 `null` 与 `[]` 故意分开：
 * - `null`：机型详情还没拿到（坐标不齐 / 在加载）——调用方不得按机型断言；
 * - `[]` ：拿到了，但官方清单里确实没有根文件系统条目（不是缺字段）。
 */
export function deviceRootFs(images: OfficialImage[] | undefined | null): string[] | null {
  if (!images) return null
  const s = new Set<string>()
  for (const im of images) {
    const fs = (im.filesystem ?? '').trim()
    if (ROOTFS_NAMES.includes(fs)) s.add(fs)
  }
  return [...s].sort()
}

/** e2e 与面板 `data-device-fs` 用的稳定串：`unknown` / `none` / 排序后的 `squashfs+ext4` */
export function deviceFsAttr(fs: string[] | null): string {
  if (fs === null) return 'unknown'
  return fs.length === 0 ? 'none' : fs.join('+')
}

/**
 * 根分区大小（`CONFIG_TARGET_ROOTFS_PARTSIZE`）到底被谁读 —— 按机型所在 target 的源码判，
 * 不是按 target 名字一刀切。上一版只排了 x86/armsr/loongarch64，于是 Rockchip、树莓派、
 * sunxi、mvebu 会被说成「机型定义里没有这个符号，填了没用」，而它们的 Makefile 真在用它拼分区。
 *
 * 判据来源（2026-12 在 ImmortalWrt 三个分支上各 grep 一遍）：
 *
 * ```sh
 * git grep -l ROOTFS_PARTSIZE <rev> -- target/linux    # 只关心 image 目录下的 Makefile 与 .mk
 * ```
 *
 * - `full`：这个 target 的 `image/Makefile` 就引用。行号举例：`rockchip:39,57`、`bcm27xx:64`、
 *   `sunxi:24`、`mvebu:130,138`、`loongarch64:77,78`、`x86:50,51,137,138`、`armsr:48,74,75`。
 * - `partial`：只有子文件引用（= 这个 target 里一部分板子/子目标用），如
 *   `ipq40xx/image/chromium.mk`、`apm821xx/image/sata.mk`、`at91/image/{sam9x,sama5,sama7}.mk`、
 *   `imx/image/{common,cortexa53,cortexa9}.mk`、`mediatek/image/{filogic,mt7622,mt7623}.mk`、
 *   `microchipsw/image/lan969x.mk`、`mpc85xx/image/p2020.mk`（仅 master）。
 * - 不在表里：三分支里都没找到引用（ath79、ramips、realtek、bcm53xx…）。
 * - 分支差异：`archs38` 只在 24.10；`malta`、`mpc85xx` 只在 master；`microchipsw` 从 25.12 起有。
 *
 * 为什么不用产物名字判（看到 `…-factory.img` 就当整盘）：ath79 / ramips / mediatek / bmips / lantiq
 * 官方也有 `…-squashfs-factory.img`，ipq40xx 有 `…-squashfs-emmc.img.gz` —— 名字带 `.img` 不代表有分区表要 pad。
 */
export const PARTSIZE_TARGETS: Record<string, 'full' | 'partial'> = {
  armsr: 'full',
  bcm27xx: 'full',
  d1: 'full',
  gemini: 'full',
  layerscape: 'full',
  loongarch64: 'full',
  malta: 'full',
  mvebu: 'full',
  mxs: 'full',
  omap: 'full',
  qoriq: 'full',
  rockchip: 'full',
  sifiveu: 'full',
  starfive: 'full',
  stm32: 'full',
  sunxi: 'full',
  tegra: 'full',
  uml: 'full',
  x86: 'full',
  zynq: 'full',
  archs38: 'full', // 只在 24.10
  apm821xx: 'partial',
  at91: 'partial',
  imx: 'partial',
  ipq40xx: 'partial',
  ipq806x: 'partial',
  mediatek: 'partial',
  microchipsw: 'partial',
  mpc85xx: 'partial', // 只在 master
}

export type PartsizeReader = 'full' | 'partial' | 'none'

/** 本次勾的格式里有没有 ext4 或虚拟盘 —— 有则这个参数一定被读（`include/image.mk:312` 的 mkfs/ext4 `-l`） */
export function partsizeForcedByFormats(f: ImageFormatsSpec): boolean {
  return f.target_rootfs_ext4fs || f.qcow2_images || f.vdi_images || f.vmdk_images || f.vhdx_images
}

/** 机型所在 target 读不读这个符号（表里没有按 `none`，文案会说明它来自三分支 grep） */
export function partsizeReader(target: string): PartsizeReader {
  return PARTSIZE_TARGETS[target] ?? 'none'
}

/**
 * 机型相关提示（只有勾了对应项才显示）。文案来自实测的包内规则与官方机型清单：
 * - x86：ISO/qcow2/vdi/vmdk/vhdx 还要经过 `IMAGES-$(CONFIG_GRUB_IMAGES)` /
 *   `IMAGES-$(CONFIG_GRUB_EFI_IMAGES)` 二级门（target/linux/x86/image/Makefile:149-177）；
 * - loongarch64：只有 UEFI 那个引导开关有效（loongarch64/image/Makefile:83,86），BIOS 开关不存在；
 * - armsr：qcow2/vmdk 直接进 IMAGES-y，两个引导开关也不门控（combined-efi 无条件产）；
 * - 引导 / ISO / 虚拟盘这些开关在哪些机型上存在，看 `bootEffect` 与上面的文案；
 * - **根文件系统那一档（squashfs / ext4）不按机型猜，按官方清单说**（`fs` 参数，来源见 [`deviceRootFs`]）。
 *   不这样做会看到：Rockchip / 树莓派上勾 ext4 被告知“用不上”（官方两条并列），
 *   loongarch64 / starfive 这类被告知“没 squashfs 就没固件”（官方清单里压根没 squashfs 条目）。
 *
 * `fs`：`null` = 机型详情还没拿到 → 不发任何按机型断言的句子（免得文案闪、也不猜）；
 * `[]` = 官方清单里没有根文件系统条目（详见下面那条中性文案）。
 */
export function targetHints(target: string, f: ImageFormatsSpec, fs: string[] | null): string[] {
  const out: string[] = []
  const wantsFormat = f.iso_images || f.qcow2_images || f.vdi_images || f.vmdk_images || f.vhdx_images
  const has = (n: string) => fs !== null && fs.includes(n)
  if (target === 'x86' && wantsFormat) {
    if (!f.grub_images && f.grub_efi_images) {
      out.push('x86 上 ISO / 虚拟盘还要经过引导镜像这道二级开关：只勾了 UEFI 引导，所以只会产出带 -efi. 的变体（如 *-efi.qcow2），BIOS 版不会生成。')
    }
    if (f.grub_images && !f.grub_efi_images) {
      out.push('x86 上 ISO / 虚拟盘还要经过引导镜像这道二级开关：只勾了 BIOS 引导，所以只会产出不带 -efi. 的变体，UEFI 版不会生成。')
    }
    if (f.grub_images && f.grub_efi_images) {
      out.push('x86 上 VMDK / qcow2 这类虚拟盘的底盘由 squashfs / ext4 负责，出 `-efi.`（UEFI）还是不带 `-efi.`（BIOS）的变体由上面两个引导开关决定：两个都勾着，两套变体都会产。')
    }
  }
  // 引导开关：按表说，不再把“非 x86/armsr”一律当路由器讲
  for (const fl of BOOT_FIELDS) {
    const e = bootEffect(target, fl)
    if (e === null || e === 'gates') continue
    const def = FORMAT_DEFS.find((d) => d.field === fl)
    out.push(`${def?.label.split(' (')[0] ?? fl}：${bootEffectLabel(e)} —— 已置灰，改它不会改变产物。`)
  }
  if (target === 'loongarch64' && (f.grub_images || !f.grub_efi_images)) {
    out.push('loongarch64 的整盘镜像只有 UEFI 版 *-combined-efi.img(.gz)（官方 25.12.2 该机型只有三个产物文件），它由 UEFI 引导开关决定：那个开关一关，产物里只剩不能引导的裸 rootfs，而 make 会正常跑完不报错。')
  }
  if (target === 'armsr' && (f.qcow2_images || f.vmdk_images)) {
    out.push('armsr 的 qcow2 / vmdk 只受它们自己的开关管，不经过引导开关；整盘镜像 combined-efi 更是无条件产的（机型 Makefile 不读引导开关）—— 引导两项在 armsr 上不改变产物，已置灰。')
  }
  if (target !== 'x86' && target !== 'armsr') {
    if (wantsFormat) {
      out.push('这类机型的机型定义里没有 ISO / 虚拟盘开关：勾了不会报错，但也不会产出对应文件（日志里能看到「已写入但机型不认」）。')
    }
  }

  // 根文件系统这一档：按“这个机型官方到底出不出它”讲（上一轮把引导开关按机型分了作用域，
  // 这一档是同一族残留的错：之前凡是“不是 x86/armsr”就被当路由器讲）。
  if (fs !== null && fs.length === 0) {
    // 官网对该机型只列 initramfs-kernel.bin 这类（25.12.2 的 ath79/ramips 里有一批，实测目录列表确认）
    out.push('官方机型清单里没有这个机型的根文件系统产物（只列了 `…-initramfs-kernel.bin` 这类）。工具照机型默认产文件，产物区会逐个对账；页面不猜哪一档能刷进你这台。')
  } else if (f.target_rootfs_ext4fs && fs !== null) {
    out.push(
      has('ext4')
        ? '本机型官方就出 ext4 产物（`…-ext4-sysupgrade.img.gz` 这类）—— SD/eMMC 起步的板子靠它给可写根分区；这时下面「根分区大小」就是这个分区的大小。'
        : '本机型官方清单里没有 ext4 这一路（只列了 squashfs 这类）：勾上只会多算一份刷不进机器的镜像。那里的可安装空间由 flash 上的 overlay 分区决定，不是这个开关。',
    )
  }
  if (!f.target_rootfs_squashfs && fs !== null && fs.length > 0) {
    if (has('squashfs')) {
      out.push(
        '没勾 squashfs：' +
          (has('ext4')
            ? '本机型官方同时出 squashfs 与 ext4 两条（`…-squashfs-sysupgrade.img.gz` 与 `…-ext4-sysupgrade.img.gz` 并列），只留 ext4 仍有能刷的固件 —— 官网两条并列，刷哪条看你。'
            : '路由器机型的 sysupgrade 就是按 squashfs 拼的 —— 真机实测（ath79）关掉它 make 会正常跑完，但产物目录里一个固件都没有，构建会在产物检查这步报 artifact_missing。ext4 补不了这个缺口：本机型官方也不出 ext4。'),
      )
    } else {
      // loongarch64 / mxs / starfive / stm32 / sifiveu：官方清单里没有 squashfs 条目
      out.push('本机型官方清单里没有 squashfs 产物（它走 ext4 / targz），这个开关关不关都不影响有没有固件。')
    }
  }

  // 根分区大小：两个判据分开 —— ① 本次勾了 ext4 / 虚拟盘 → 一定被读（`include/image.mk:312` 的 mkfs/ext4 `-l`）；
  // ② 只勾 squashfs 这类 → 看机型所在 target 的 Makefile 引不引用。之前只按 target 名单排除，
  // 于是 Rockchip / 树莓派 / sunxi / mvebu 被说成“机型没这个符号、填了没用”，而它们的 Makefile 真在用它。
  if (partsizeApplicable(f) && f[PARTSIZE.field] !== null) {
    if (partsizeForcedByFormats(f)) {
      out.push(
        '根分区大小这次一定会被读：勾了 ext4 或虚拟盘，`include/image.mk:312` 的 `mkfs/ext4 -l $(ROOTFS_PARTSIZE)` 就用这个数（实测 ath79 缺这个符号时 make 直接 `*1024*1024` 算术报错退出码 2）。',
      )
    } else {
      const r = partsizeReader(target)
      if (r === 'full') {
        out.push('本机型所在 target 的 image 规则引用了这个参数（例 `rockchip/image/Makefile:39,57`），填了就改根分区大小。')
      } else if (r === 'partial') {
        out.push('本机型所在 target 里只有一部分板子引用这个参数（如 ipq40xx 的 chromium 镜像、apm821xx 的 sata 子目标）。你这台用不用只有机型 Makefile 知道 —— 构建日志会点名这一行写了什么。')
      } else {
        out.push(
          '按 24.10 / 25.12 / master 三分支源码 grep，这个 target 的 image 规则里没有引用 TARGET_ROOTFS_PARTSIZE：填了不会报错，也不会改变 sysupgrade 的分区大小（那里的可安装空间由 flash 上的 overlay 分区决定）。日志里会点名这一行写了什么。',
        )
      }
    }
  }
  return out
}

/** 引导分组的标题（写错会直接误导：在 ath79 上写“至少选一个”就是假要求） */
export function bootGroupTitle(target: string): string {
  const gating = bootGatingFields(target)
  if (gating.length === 0) return '引导镜像（本机型不门控，已置灰）'
  if (gating.length === 1) {
    const one = FORMAT_DEFS.find((d) => d.field === gating[0])?.label.split(' (')[0] ?? gating[0]
    return `引导镜像（本机型只有「${one}」有效，必选）`
  }
  return '引导镜像（至少选一个）'
}

/**
 * 提交前摘要 / 历史详情用的一句话：启用项的简短中文名列表（去掉括号里的符号名，那是给排错用的）。
 *
 * `target` 传了就给不门控的引导项加「（本机型无效）」：不传会看到的现场是
 * ath79 的摘要里列着“BIOS 引导镜像、UEFI 引导镜像”，用户以为真产了整盘。
 */
export function formatSummaryList(f: ImageFormatsSpec, target?: string): string {
  const on = FORMAT_DEFS.filter((d) => f[d.field]).map((d) => {
    const name = d.label.split(' (')[0]
    const e = target ? bootEffect(target, d.field) : null
    return e && e !== 'gates' ? `${name}（本机型无效）` : name
  })
  return on.length > 0 ? on.join('、') : '（无）'
}
