//! 第 7 步「镜像格式」：把用户选的 10 个格式开关**真正写进构建**。
//!
//! 机制（为什么只能改 `.config`，实测依据见 `内部设计记录 04` 的「改写 ImageBuilder .config」一节）：
//!
//! - ImageBuilder 的 `make image` 会先 `-include .config`（`rules.mk:10`），这 10 个开关
//!   全是 Kconfig 符号，产出哪些格式由它们决定；
//! - 走 **make 命令行传开关是不行的**：`Makefile` 的 `image:` 目标里
//!   `unset PROFILE FILES PACKAGES MAKEFLAGS` 会把命令行变量抹掉（实测两层 make 复现过），
//!   只有被显式转发的 `ROOTFS_PARTSIZE` 那几个口子进得去。所以唯一可靠做法是改写
//!   `<IB 根目录>/.config` 本身；
//! - `.config` 不会被重新生成：文件里有 `CONFIG_HAVE_DOT_CONFIG=y`，`toplevel.mk` 的
//!   `.config` 生成规则因此空转（我们在回读时还会再验一次这一点）。
//!
//! **三态语义（写与读都按这一条）**：
//! - `CONFIG_X=y` = 启用；
//! - `# CONFIG_X is not set` 或 `CONFIG_X=`（空值）= 禁用；
//! - 任何其它非空值（含手写的 `=n`）**按启用处理并记一行警告** —— 这不是洁癖：
//!   `include/image.mk` 里 `ifdef CONFIG_TARGET_ROOTFS_TARGZ` 只判「定义且非空」，
//!   实测 `CONFIG_TARGET_ROOTFS_TARGZ=n` 会让 targz 反而被生成。
//!   所以我们写配置时永远只写 `y` 或注释形式，**绝不写 `=n`**。
//!
//! 写法是「删旧标记块 + 删这 10 个符号的既有行 + 追加整块 + 回读打日志」，
//! 每次从头写整块而不是改差量 —— `.config` 属于按 (版本,target,subtarget) 复用的
//! `ib/` 共享缓存，差量写法会让上一次中断/别的构建的选择残留下来
//! （现象是「我没勾 vdi 却产出了 vdi」，最难查）。
//!
//! **基线是官方原件，不是当前那份 `.config`**（`ib/<key>/.iwrt-ib-config.orig`，由工具链阶段在解压当场钉下）。
//! 为什么要多这一层：`CONFIG_TARGET_ROOTFS_PARTSIZE` 这类“沿随机型”的符号必须能看到**官方自带的那一行**，
//! 而上一次“开覆盖”的构建会把那一行删掉（删了在这份缓存里就没回头路）。
//! 不这样做会看到：同一台 x86，第一次默认（开覆盖 300）建好，第二次把滑块关掉且没勾 ext4，
//! 这份缓存里就**彻底没有**这一行 → 官方 `include/image.mk:217` 算出空的 `ROOTFS_PARTSIZE`，
//! x86 的 `pad-to $(ROOTFS_PARTSIZE)` 变成 `dd bs=`（`dd: invalid number`），
//! `gen_image_generic.sh` 少一个参数（参数塔缩后恰好还是 5 个，挂在 `ptgen`），
//! 报错完全看不出来自“根分区大小”。以官方原件为基线后，“机型自带多少”永远是官方值；
//! ath79 这类本来没这一行的机型仍然不写（不往它不认的符号集里多塞东西）。
//! 同时写一份 `ib/<key>/.iwrt-ib-config.last`（本次写回的内容）：下次开头当前文件与它不一致
//! 就是被外部改过 → 发 `image_config_restored` 告警并说破“改动已丢弃”，而不是默默没了。
//!
//! 块里还可能有第十一样：`CONFIG_TARGET_ROOTFS_PARTSIZE`（第 7 步的「根分区大小」，
//! 单位 MiB）。它是三态的，由 [`PartsizeAction`] 说清（前端那个启用/禁用滑块就是它）：
//!   - 开覆盖 → 删掉机型自带那一行，块内写用户填的值；
//!   - 关覆盖 → 一行都不动（沿用官方 `.config` 里的尺寸）；
//!   - 关覆盖但机型压根没这一行而勾了 ext4 → 块内补默认值（见上面那条真机坑）；
//!   - 所选格式不用这个参数（只勾 ISO / targz）→ 一行都不动，存着数字也忽略。
//!
//! 哪些格式会用它见 [`PARTSIZE_CONSUMERS`]（ISO 与 targz 不参与，是读源码确认的，不是遗漏）。

use serde_json::{Map, Value};

use crate::build::events::EventBus;
use crate::build::toolchain;
use crate::runner::Runner;
use crate::spec::{sh_quote, ImageFormats, ROOTFS_PARTSIZE_DEFAULT, ROOTFS_PARTSIZE_MAX, ROOTFS_PARTSIZE_MIN};

/// 标记块起止。写整块、下次先整块删掉，保证幂等。
pub const MARK_BEGIN: &str = "# BEGIN IWRT-IMAGE-FORMATS";
pub const MARK_END: &str = "# END IWRT-IMAGE-FORMATS";

/// 分组：引导镜像（组 A）与镜像格式（组 B）。与 `BuildSpec::check()` 的两条
/// 「至少选一个」一一对应，与前端 `lib/imageformats.ts` 的分组一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Boot,
    Rootfs,
}

/// 一条格式：**字段名 = `ImageFormats` 里的字段名，符号名 = `CONFIG_` + 字段名大写**。
/// 三处（spec 字段、`.config` 符号、前端 key）共用这一份表，防止「前端叫 ext4、
/// 后端叫 TARGET_ROOTFS_EXT4FS、写进 .config 又是第三个名字」的漂移。
/// 下面的测试会钉死「符号名 == CONFIG_ + 字段名大写」这条机械映射。
#[derive(Debug, Clone, Copy)]
pub struct FormatDef {
    pub field: &'static str,
    pub symbol: &'static str,
    pub group: Group,
}

pub const FORMATS: [FormatDef; 10] = [
    FormatDef { field: "grub_images", symbol: "CONFIG_GRUB_IMAGES", group: Group::Boot },
    FormatDef { field: "grub_efi_images", symbol: "CONFIG_GRUB_EFI_IMAGES", group: Group::Boot },
    FormatDef { field: "iso_images", symbol: "CONFIG_ISO_IMAGES", group: Group::Rootfs },
    FormatDef { field: "qcow2_images", symbol: "CONFIG_QCOW2_IMAGES", group: Group::Rootfs },
    FormatDef { field: "vdi_images", symbol: "CONFIG_VDI_IMAGES", group: Group::Rootfs },
    FormatDef { field: "vmdk_images", symbol: "CONFIG_VMDK_IMAGES", group: Group::Rootfs },
    FormatDef { field: "vhdx_images", symbol: "CONFIG_VHDX_IMAGES", group: Group::Rootfs },
    FormatDef { field: "target_rootfs_squashfs", symbol: "CONFIG_TARGET_ROOTFS_SQUASHFS", group: Group::Rootfs },
    FormatDef { field: "target_rootfs_ext4fs", symbol: "CONFIG_TARGET_ROOTFS_EXT4FS", group: Group::Rootfs },
    FormatDef { field: "target_rootfs_targz", symbol: "CONFIG_TARGET_ROOTFS_TARGZ", group: Group::Rootfs },
];

/// 取某个字段当前是选中还是没选。走 serde 而不是手写 match：
/// JSON 字段名就是结构体字段名，表与结构体一旦对不上，下面的测试会直接炸，
/// 而不是静默按 false 处理（静默 false 的现象是「用户勾了但没生效」）。
pub fn flag(fmts: &ImageFormats, field: &str) -> bool {
    serde_json::to_value(fmts)
        .ok()
        .and_then(|v| v.get(field).and_then(Value::as_bool))
        .unwrap_or_else(|| panic!("ImageFormats 没有字段 `{field}`：与 build/imagefmt.rs 的 FORMATS 表不同步"))
}

/// 引导开关在某个 target 上的**真实作用**。
///
/// 不是分类癖：同一个事实同时决定三件事——校验拦不拦（[`boot_gating_fields`]）、界面置不置灰
/// （前端 `lib/imageformats.ts::BOOT_EFFECTS` 存同构表）、日志怎么说（[`apply`] 的回读那一段）。
/// 以前这三处各写各的 `target !== "x86"`，就会出现「前端说无效、后端按 x86 拦」这种对不上。
///
/// 源码依据（ImmortalWrt `openwrt-24.10` / `openwrt-25.12` / `master` 三分支一致）：
/// - Kconfig `config/Config-images.in`（24.10 `:198-210`，25.12/master `:232-244`）：
///   `GRUB_IMAGES depends on TARGET_x86`；
///   `GRUB_EFI_IMAGES depends on TARGET_x86 || TARGET_armsr || TARGET_loongarch64`；
/// - 全仓只有两个 Makefile 拿它们当门：`target/linux/x86/image/Makefile:149-177`（两个都用）、
///   `target/linux/loongarch64/image/Makefile:83,86`（只用 EFI，BIOS 符号在那个文件里出现 0 次）；
///   `armsr/image/Makefile:74-77` 的 `combined-efi.img(.gz)` 走 `IMAGES-y`，**不看这个符号**。
///
/// 真机侧对应关系（25.12.2 实测，见 内部设计记录 04 §9.8）：loongarch64 关掉 EFI → 官方条目
/// `…-ext4-combined-efi.img.gz` 不产而 make 退出码 0；armsr 两个引导全关 → `combined-efi` 照产。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootEffect {
    /// 门控产物：关掉真的少文件（x86 的两个、loongarch64 的 UEFI）
    Gates,
    /// 这个 target 的 Kconfig 里有这个符号，但没有任何 Makefile 拿它当门：改它不改变产物
    ExistsNoGate,
    /// 这个 target 的 Kconfig 里根本没有这个符号 → 写进 `.config` 是空操作（路由器机型就是这样）
    NotInKconfig,
}

impl BootEffect {
    /// 关掉这个开关会不会真的少产物文件（校验只认这个）。
    pub fn gates_artifacts(self) -> bool {
        matches!(self, BootEffect::Gates)
    }
    /// 日志/界面用的一句话。
    pub fn label(self) -> &'static str {
        match self {
            BootEffect::Gates => "本机型有效：关掉就不产对应镜像",
            BootEffect::ExistsNoGate => "开关存在，但机型 Makefile 不拿它当门（空操作）",
            BootEffect::NotInKconfig => "Kconfig 里没有这个开关（写进 .config 是空操作）",
        }
    }
}

/// 某个**引导**字段（`FORMATS` 里 `group == Group::Boot` 那两个）在这个 target 上的作用；
/// 非引导字段回 `None`，表示「这张表不管它」而不是「无效」——调用方不要拿 `None` 去灰一个开关。
pub fn boot_effect(target: &str, field: &str) -> Option<BootEffect> {
    use BootEffect::*;
    let (bios, efi) = match target {
        "x86" => (Gates, Gates),
        "loongarch64" => (NotInKconfig, Gates),
        "armsr" => (NotInKconfig, ExistsNoGate),
        _ => (NotInKconfig, NotInKconfig),
    };
    match field {
        "grub_images" => Some(bios),
        "grub_efi_images" => Some(efi),
        _ => None,
    }
}

/// 这个 target 上「关掉真的会少产物」的引导字段。校验用它：
/// 集合非空而一个都没勾 → 报错；集合为空（armsr、所有路由器）→ 这一组不校验，
/// 因为那种情况下怎么勾都不改变产物，拦下来只会挡住一个本来能出固件的配置。
pub fn boot_gating_fields(target: &str) -> Vec<&'static str> {
    FORMATS
        .iter()
        .filter(|f| f.group == Group::Boot)
        .map(|f| f.field)
        .filter(|f| boot_effect(target, f).is_some_and(|e| e.gates_artifacts()))
        .collect()
}

/// ── 「根文件系统底盘」门 ─────────────────────────────────────────
/// 上游硬约束（Kconfig 行号见 内部设计记录 04 §9.8）：`GRUB_IMAGES` / `GRUB_EFI_IMAGES`
/// 除了 `depends on TARGET_x86` 之外，还 `depends on TARGET_ROOTFS_EXT4FS || JFFS2
/// || SQUASHFS (|| EROFS)`。
///
/// 机制：先按 squashfs / ext4 编出 `$(KDIR)/root.<fs>` 这个整盘底盘（块设备文件），
/// 再由它拼 `combined` / `combined-efi`，再 `qemu-img convert` 成 qcow2/vdi/vmdk/vhdx，
/// `mkisofs` 也从同一个底盘取引导内容。**这些都不是独立产物**：两档底盘都不勾时，
/// 引导开关和虚拟盘开关都开着也一个文件都落不下来，而 `make image` 照常退出码 0
/// （25.12.2 x86-64/generic 真机实测，构建 b20261204-102121-a8717d：产物只剩
/// `kernel.bin` / `.manifest` / `.bom.cdx.json` / `sha256sums`）。
///
/// 能当底盘的两档根文件系统（有 `root.<fs>` 块设备文件）。
pub const ROOTFS_BASE_FIELDS: [&str; 2] = ["target_rootfs_squashfs", "target_rootfs_ext4fs"];

/// 派生格式：全部从 `root.squashfs` / `root.ext4` 派生，本身不产底盘。
/// `target_rootfs_targz` **不在这里也不是底盘**（不是遗漏）：`Image/mkfs/targz` 只有
/// `tar | gzip`（include/image.mk:333-337），产的是 `…-targz-rootfs.tar.gz`，没有块设备文件；
/// 单独勾它依然合法（loongarch64 官方就有这一档），由产物兜底闸去说破它不是固件。
pub const DERIVED_FIELDS: [&str; 5] = ["iso_images", "qcow2_images", "vdi_images", "vmdk_images", "vhdx_images"];

/// 至少勾了一档底盘（squashfs 或 ext4）？
pub fn has_rootfs_base(fmts: &ImageFormats) -> bool {
    ROOTFS_BASE_FIELDS.iter().any(|f| flag(fmts, f))
}

/// 本次是否「勾了派生格式或本机型的整盘引导，但一档底盘都没勾」= 必然零产物。
///
/// 引导那一路复用 [`boot_gating_fields`]：只数**在本机型真门控产物**的引导开关，
/// 所以 armsr / 路由器上那两个空操作开关不会单独触发这条规则（拦下来的代价是
/// 挡住一个本来能出固件的配置）。派生那一路**不按机型放宽**：路由器上 ISO / 虚拟盘
/// 的勾本来就不产任何文件（`boot_effect` 的 `NotInKconfig`），拦下不会误伤。
pub fn needs_rootfs_base(fmts: &ImageFormats, target: &str) -> bool {
    if has_rootfs_base(fmts) {
        return false;
    }
    DERIVED_FIELDS.iter().any(|f| flag(fmts, f))
        || boot_gating_fields(target).iter().any(|f| flag(fmts, f))
}

/// 「底盘」错误的固定文案。`spec::check()`（闸 1）与 `pipeline::stages()`（闸 2）共用这一份，
/// 前端 `lib/imageformats.ts::NEEDS_ROOTFS_MESSAGE` 存一字不差的镜像（与空组文案同一约定）。
pub const NEEDS_ROOTFS_MESSAGE: &str = "勾了 ISO / qcow2 / vdi / vmdk / vhdx 或整盘引导镜像，就必须至少勾一档根文件系统（squashfs 或 ext4）当底盘：\
这些文件不是独立产物 —— ImageBuilder 先按 squashfs / ext4 编出 `root.squashfs` / `root.ext4`，再拼 `combined` / `combined-efi` 整盘，\
再 `qemu-img convert` 成 vmdk / qcow2 / vdi / vhdx。两档都不勾就没有底盘：`make image` 会正常退出 0，\
但产物目录里只剩 `kernel.bin` 和 manifest，一个能刷、能开的镜像都没有（25.12.2 x86-64/generic 真机实测，见构建 b20261204-102121-a8717d）。\n\
要 VMware / VirtualBox 虚拟机镜像就勾 ext4（可写根分区，配合下面“根分区大小”）；要 squashfs 那条路就勾 squashfs。\n\
`rootfs.tar.gz`（targz）不算底盘，它没有块设备文件。";

/// 回读日志里对**引导开关**要补的那句「这个开关在本机型上到底管不管事」。
///
/// 为什么必须补（实测 A 的真实现场）：日志里一句 `CONFIG_GRUB_EFI_IMAGES: 未启用` 在
/// loongarch64 上意味着“唯一的可引导整盘没了”，而在 ath79 上意味着“什么都没发生”。
/// 同一段日志两种含义，不补这一句就只能拿 target 去猜。
///
/// `enabled` 是回读到的生效值。只有关着不门控时才发 warn：勾了一个不门控的开关不会伤到产物，
/// 但会让人以为自己在管镜像格式（不拦、只说破 —— 拦下来的代价是 armsr 这类机型两个都关时被挡住）。
/// 非引导字段、以及本机型真的门控产物的字段，回 `None`（不插废话）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootNoopNote {
    /// `Some(code)` = 要发一条 warn；`None` = 只补一行 info 说明
    pub warn_code: Option<&'static str>,
    pub text: String,
}

pub fn boot_noop_note(target: &str, field: &str, enabled: bool) -> Option<BootNoopNote> {
    let eff = boot_effect(target, field)?;
    if eff.gates_artifacts() {
        return None;
    }
    // 日志里用 `.config` 符号名（与上面那行「本次生效」同一口径），不是 spec 字段名
    let symbol = FORMATS
        .iter()
        .find(|d| d.field == field)
        .map(|d| d.symbol)
        .unwrap_or(field);
    let label = eff.label();
    let text = if enabled {
        format!(
            "{symbol} 已勾选，在 {target} 上的作用：{label} —— 不会因为它多产任何文件。\
             各机型作用表见 内部设计记录 04 §9.8"
        )
    } else {
        format!("{symbol} 未勾选，在 {target} 上的作用：{label} —— 这一行对本次产物没影响")
    };
    Some(BootNoopNote {
        warn_code: enabled.then_some("image_format_boot_noop_on_target"),
        text,
    })
}

/// 写进 `.config` 末尾的规范块（10 行开关 + 可能一行分区大小 + 两行标记）。
///
/// `outside_block` 是去掉旧块之后的原文，用来判「机型自带那一行在不在」（见 [`partsize_action`]）。
/// 为什么缺这一行时必须写个数（真机踩出来的）：`Image/mkfs/ext4`（include/image.mk:301-307）拼
/// `-l $(ROOTFS_PARTSIZE)`，而 `ROOTFS_PARTSIZE` 来自
/// `$(( $(CONFIG_TARGET_ROOTFS_PARTSIZE) * 1024 * 1024 ))` —— ath79 这类机型的
/// `.config` 压根没这个符号，空值参与 bash 算术，make image 直接以
/// `bash: *1024*1024: syntax error` 退出码 2 死在 mkfs 那一步（实测 24.10.7 ath79）。
pub fn canonical_block(outside_block: &str, fmts: &ImageFormats) -> String {
    canonical_block_with(fmts, partsize_action(fmts, outside_block))
}

/// 块体本身。分区大小那一行写不写、写多少，全由调用方定好的 [`PartsizeAction`] 决定
/// （`rewrite` 必须在删行**之前**定好，所以这里不再自己算）。
fn canonical_block_with(fmts: &ImageFormats, action: PartsizeAction) -> String {
    let mut s = String::new();
    s.push_str(MARK_BEGIN);
    s.push_str(" (由 wrt-web-builder 每次构建整块写入；手改这段会在下次构建被覆盖)\n");
    for f in FORMATS {
        if flag(fmts, f.field) {
            s.push_str(&format!("{}=y\n", f.symbol));
        } else {
            s.push_str(&format!("# {} is not set\n", f.symbol));
        }
    }
    match action {
        PartsizeAction::Override(n) => s.push_str(&format!(
            "{PARTSIZE_SYMBOL}={n} # 第 7 步「根分区大小」开覆盖：机型自带的原值已删掉\n"
        )),
        PartsizeAction::Fallback => s.push_str(&format!(
            "{PARTSIZE_SYMBOL}={ROOTFS_PARTSIZE_DEFAULT} # 机型原值缺失，为 ext4 补的（Image/mkfs/ext4 的 -l 参数）\n"
        )),
        PartsizeAction::Inherit | PartsizeAction::NotApplicable | PartsizeAction::Invalid => {}
    }
    s.push_str(MARK_END);
    s.push('\n');
    s
}

/// 根分区大小的 Kconfig 符号（默认值与范围在 `spec::ROOTFS_PARTSIZE_*`）。
pub const PARTSIZE_SYMBOL: &str = "CONFIG_TARGET_ROOTFS_PARTSIZE";

/// 它在 `ImageFormats` 里的字段名（本项目用复数，而 Kconfig 符号是**单数** `PARTSIZE`）。
/// 摘要 `image_formats` 的 key、历史页与前端读的都是这个名字；
/// 两个名字都由 `symbols_are_mechanical_uppercase_of_fields` 钉死，不能只改一边。
pub const PARTSIZE_FIELD: &str = "target_rootfs_partsizes";

/// 哪些格式会用到根分区大小（字段名，与 [`FORMATS`] 的 `field` 同一套）。
///
/// ISO 与 targz **不在这六个里不是遗漏**，是读源码确认的：
/// - `Build/iso` 只有 `mkisofs -R -b …`，整段没有任何分区/尺寸参数（`target/linux/x86/image/Makefile:82-99`）；
/// - `Image/mkfs/targz` 是 `tar | gzip`，压根没有尺寸概念（`include/image.mk:333-337`）。
///
/// 其余六个都是“带分区表”或“有文件系统实体”的产物：qcow2/vdi/vmdk/vhdx 先按 PARTSIZE 拼 combined 裸盘
/// 再 `qemu-img convert`；squashfs 自身不填充，但 `rootfs.img` 走 `append-rootfs | pad-to $(ROOTFS_PARTSIZE)`，
/// combined 盘里的 root 分区也是这么大；ext4 直接 `make_ext4fs -l $(ROOTFS_PARTSIZE)`。
/// 证据与实测尺寸见 `plans/research-kernel-rootfs-partsize.md` §1。
pub const PARTSIZE_CONSUMERS: [&str; 6] = [
    "qcow2_images",
    "vdi_images",
    "vmdk_images",
    "vhdx_images",
    "target_rootfs_squashfs",
    "target_rootfs_ext4fs",
];

/// 本次所选格式里有没有会用到根分区大小的（= 界面上滑块与尺寸框能不能编辑）。
pub fn partsize_applicable(fmts: &ImageFormats) -> bool {
    PARTSIZE_CONSUMERS.iter().any(|f| flag(fmts, f))
}

/// 本次对 `CONFIG_TARGET_ROOTFS_PARTSIZE` 这一行做什么（与前端那个启用/禁用滑块一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartsizeAction {
    /// 滑块开、填了合法值：删掉机型自带那一行，块内写 `=n`
    Override(u32),
    /// 滑块关、但机型没有这一行而勾了 ext4：块内补默认值（不让 make 在算术那一步炸）
    Fallback,
    /// 滑块关而机型自带这一行（或所选格式压根不碰它）：一行都不动，沿用官方值
    Inherit,
    /// 所选格式（ISO / targz）不使用该参数：一行都不动，spec 里存着数字也忽略
    NotApplicable,
    /// 填的值不在合法范围内（提交时 `check()` 应当已经拦下）：按不覆盖处理，日志里说破
    Invalid,
}

/// 判据是「删掉任何行**之前**的原文」里有没有那一行，所以调用方（`rewrite`）要先判再删。
/// 只勾 ISO / targz 时即使 spec 里存着数字也返回 [`PartsizeAction::NotApplicable`]：
/// 前端会置灰，但绕过前端直接 POST 必须是同样结果。
pub fn partsize_action(fmts: &ImageFormats, outside_block: &str) -> PartsizeAction {
    if !partsize_applicable(fmts) {
        return PartsizeAction::NotApplicable;
    }
    match fmts.target_rootfs_partsizes {
        Some(n) if (ROOTFS_PARTSIZE_MIN..=ROOTFS_PARTSIZE_MAX).contains(&n) => PartsizeAction::Override(n),
        Some(_) => PartsizeAction::Invalid,
        None => {
            if has_partsize_line(outside_block) {
                PartsizeAction::Inherit
            } else if flag(fmts, "target_rootfs_ext4fs") {
                PartsizeAction::Fallback
            } else {
                // 机型没这一行，而所选格式不引用 `$(ROOTFS_PARTSIZE)`：补了也是多余的行
                PartsizeAction::Inherit
            }
        }
    }
}

/// 原文里有没有该符号的行（两种行形态都算）。
fn has_partsize_line(text: &str) -> bool {
    text.lines().any(is_partsize_line)
}

fn is_partsize_line(line: &str) -> bool {
    let t = line.trim_end();
    t.starts_with(&format!("{PARTSIZE_SYMBOL}=")) || t == format!("# {PARTSIZE_SYMBOL} is not set")
}

/// 整文件重写：删旧标记块 → 删 10 个符号的既有行（两种形式都锚定）→ 追加新块。
///
/// 锚定很关键：删 `CONFIG_GRUB_IMAGES=` 前缀时**不能**误删 `CONFIG_GRUB_EFI_IMAGES=y`
/// （真实 `.config` 里这两行就相邻，见测试用的 x86 片段）。
pub fn rewrite(text: &str, fmts: &ImageFormats) -> String {
    // 1) 删掉上次写的标记块。没有 END 行的「半块」只能来自手改或被截断的文件，
    //    从 BEGIN 删到文件尾是唯一安全语义（残半个块反而会让 grep 回读看不出真相）。
    let stripped = strip_marker_block(text);
    // 2) 先定本次对分区大小这一行做什么：必须在删行之前判（“机型原文里有没有那一行”就是判据）
    let action = partsize_action(fmts, &stripped);
    let mut kept: Vec<&str> = stripped.lines().collect();
    // 3) 删这 10 个符号的既有行：`CONFIG_X=任何值` 与 `# CONFIG_X is not set`。
    //    前缀锚定到 `CONFIG_X=`，所以 GRUB_IMAGES 不会伤到 GRUB_EFI_IMAGES。
    kept.retain(|line| {
        let t = line.trim_end();
        !FORMATS.iter().any(|f| t.starts_with(&format!("{}=", f.symbol)) || t == format!("# {} is not set", f.symbol))
    });
    // 4) 只有“开覆盖”才删机型自带的分区大小行：留着会有两行，make 虽然按后写的赢，
    //    但 grep 回读和下次“机型原值到底是多少”的判断都会失真。
    //    “沿随机型”/“不适用”时必须一行不少 —— 那就是“不覆盖确实没碰文件”的证据。
    if matches!(action, PartsizeAction::Override(_)) {
        kept.retain(|line| !is_partsize_line(line));
    }
    // 5) 追加新块（先去尾部空行，块本身以换行结尾）
    while kept.last().map(|l| l.trim().is_empty()) == Some(true) {
        kept.pop();
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&canonical_block_with(fmts, action));
    out
}

/// 删掉标记块本身（不删 10 个符号的散行）：`partsize_to_add` 判断
/// 「机型原值有没有」时必须用它，否则会把我们上次写在块内的补值当成原值。
pub fn strip_marker_block(text: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        if in_block {
            if line.starts_with(MARK_END) {
                in_block = false;
            }
            continue;
        }
        if line.starts_with(MARK_BEGIN) {
            in_block = true;
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// 回读到的生效状态（三态语义 + 「压根没有这一行」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Enabled,
    Disabled,
    /// 非空但不是 `y`（含 `=n`）。make 的 ifdef 类判断只认「定义且非空」→ 按启用对待，
    /// 同时必须让日志里看得见（多半是有人手改过 ib/ 缓存里的 .config）。
    Unexpected(String),
    /// grep 里根本没出现这一行：写完回读还这样，说明上传没落地或文件被别的东西重写。
    Undefined,
}

impl State {
    pub fn enabled(&self) -> bool {
        matches!(self, State::Enabled | State::Unexpected(_))
    }

    pub fn label(&self) -> String {
        match self {
            State::Enabled => "启用".to_string(),
            State::Disabled => "未启用".to_string(),
            State::Undefined => "未定义".to_string(),
            State::Unexpected(v) => format!(
                "启用（值 {v:?} 不是 y：make 只认「定义且非空」，见 include/image.mk 的 ifdef 陷阱）"
            ),
        }
    }
}

/// 对文本（通常是 grep 回读的输出）按三态语义读每个符号的**最后一条**赋值行
/// （make 的 include 语义就是后写的赢）。
pub fn parse_back(text: &str) -> Vec<(&'static str, State)> {
    FORMATS.iter().map(|f| (f.symbol, state_of(text, f.symbol))).collect()
}

fn state_of(text: &str, symbol: &str) -> State {
    let mut st = State::Undefined;
    let assign = format!("{symbol}=");
    let not_set = format!("# {symbol} is not set");
    for line in text.lines() {
        let t = line.trim_end();
        if t == not_set {
            st = State::Disabled;
        } else if let Some(rest) = t.strip_prefix(&assign) {
            st = if rest.is_empty() {
                State::Disabled
            } else if rest == "y" {
                State::Enabled
            } else {
                State::Unexpected(rest.to_string())
            };
        }
    }
    st
}

/// 回读用的 grep -E 模式：10 个符号的两种行形态 + 分区大小那一行，全部行首锚定。
/// 符号名只含 [A-Z0-9_]，直接拼进 ERE 安全。
fn readback_pattern() -> String {
    let mut alts: Vec<String> = Vec::with_capacity(FORMATS.len() * 2 + 1);
    for f in FORMATS {
        alts.push(format!("^{}=", f.symbol));
        alts.push(format!("^# {} is not set$", f.symbol));
    }
    // 分区大小只有赋值形（int 符号不会写 `is not set`），但也把注释形带上：
    // 手改过的 `.config` 里出现过这种行，回读时得看得见而不是默默看不见。
    alts.push(format!("^{PARTSIZE_SYMBOL}="));
    alts.push(format!("^# {PARTSIZE_SYMBOL} is not set$"));
    alts.join("|")
}

/// 回读到的分区大小（同一符号多条赋值行时，**后写的赢**，与 make 的 include 语义一致）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartsizeBack {
    Value(u32),
    /// 有这一行但不是非负整数（多半是有人手改了 `ib/` 缓存里的 `.config`）
    Unparsable(String),
    /// grep 里压根没有这一行
    Missing,
}

impl PartsizeBack {
    pub fn value(&self) -> Option<u32> {
        match self {
            PartsizeBack::Value(n) => Some(*n),
            _ => None,
        }
    }
}

pub fn partsize_back(text: &str) -> PartsizeBack {
    let mut last: Option<&str> = None;
    let mut not_set = false;
    let assign = format!("{PARTSIZE_SYMBOL}=");
    for line in text.lines() {
        let t = line.trim_end();
        if t == format!("# {PARTSIZE_SYMBOL} is not set") {
            not_set = true;
            last = None;
        } else if let Some(rest) = t.strip_prefix(&assign) {
            // 行尾可能跟了我们写的注释（或人手写的注释），取第一个空白前的那段
            last = Some(rest.split_whitespace().next().unwrap_or(""));
        }
    }
    match last {
        None if not_set => PartsizeBack::Unparsable("该行被写成注释形式（is not set）".to_string()),
        None => PartsizeBack::Missing,
        Some(raw) => match raw.parse::<u32>() {
            Ok(n) => PartsizeBack::Value(n),
            Err(_) => PartsizeBack::Unparsable(raw.to_string()),
        },
    }
}

/// 本次选择需要构建机提供哪些外部工具。
///
/// - qcow2/vdi/vmdk/vhdx → `qemu-img`：IB 包内**不带**（实测 25.12.2 x86 的
///   `staging_dir/host/bin/` 没有），走 PATH；缺了要等到 make 最后一步才报
///   `WARNING: Install qemu-img to create VDI/VMDK images` + 退出码 1；
///   探测要按 make 当时的 PATH（`Makefile:17` 把 host/bin 挂最前），不能只探系统 PATH。
/// - ISO → `mkisofs|genisoimage|xorrisofs`：x86 IB 的 `staging_dir/host/bin/mkisofs` 只是
///   **指向系统 `/usr/bin/genisoimage` 的软链**（25.12.2 解包实测；ath79 连这个软链都没有）。
///   机器上没装 genisoimage/xorriso 时它是悬空链接，`command -v` 返回假 —— 这正是真相：
///   make 那时也跑不了 mkisofs。所以「包里有这个文件」≠「能出 ISO」，按 PATH 可执行才算。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolNeed {
    /// 探测输出的标签，也是缺工具报错里的主语
    pub label: &'static str,
    /// 给谁的（错误文案里「用来出 XX」那一段）
    pub what: &'static str,
    /// 任一候选在 PATH 里出现即算有（与 IB 包内 prereq.mk 的 SetupHostCommand 同一组候选）
    pub candidates: &'static [&'static str],
    /// 可直接执行的修法
    pub install: &'static str,
}

pub fn tools_required(fmts: &ImageFormats) -> Vec<ToolNeed> {
    let mut v = Vec::new();
    let qemu_needed = ["qcow2_images", "vdi_images", "vmdk_images", "vhdx_images"]
        .iter()
        .any(|f| flag(fmts, f));
    if qemu_needed {
        v.push(ToolNeed {
            label: "qemu-img",
            what: "qcow2 / vdi / vmdk / vhdx 虚拟盘",
            candidates: &["qemu-img"],
            install: "sudo apt-get install -y qemu-utils（SSH 模式在构建机上装；本机模式容器镜像已含）",
        });
    }
    if flag(fmts, "iso_images") {
        v.push(ToolNeed {
            label: "mkisofs",
            what: "ISO 镜像",
            candidates: &["mkisofs", "genisoimage", "xorrisofs"],
            install: "sudo apt-get install -y genisoimage（或 mkisofs / xorriso；IB 包里那个 mkisofs 只是指向系统 genisoimage 的软链，机器上必须真装一个）",
        });
    }
    v
}

/// 缺工具探测命令：按 **make 实际用的 PATH**（IB 包会把 `staging_dir/host/bin` 挂最前）
/// 逐个 need 检查候选，缺的输出一行 `MISS <label>`。本次不需要外部工具时返回 None。
pub fn tools_probe_cmd(fmts: &ImageFormats, ib_root: &str) -> Option<String> {
    let needs = tools_required(fmts);
    if needs.is_empty() {
        return None;
    }
    let hostbin = sh_quote(&format!("{ib_root}/staging_dir/host/bin"));
    let mut parts = vec![format!("PATH={hostbin}:$PATH")];
    for n in needs {
        parts.push(format!(
            "found=; for t in {}; do command -v $t >/dev/null 2>&1 && {{ found=1; break; }}; done; [ -n \"$found\" ] || echo \"MISS {}\"",
            n.candidates.join(" "),
            n.label
        ));
    }
    Some(parts.join("; "))
}

/// 改写阶段的失败：code 进 `builds.err_code`，text 按「哪一步 / 干了什么 / 后果」三段式。
pub struct ApplyError {
    pub code: &'static str,
    pub text: String,
}

/// 改写结果，给 build_summary：字段名 → 本次真正生效的开关（按回读，不按提交值 ——
/// 两者不一致本身就是必须暴露的问题）。
pub type Effective = Map<String, Value>;

/// 在构建机上完成「工具预检 → 以官方原件为基线重写 `<IB>/.config` → 回读打日志」。
///
/// 放在工具链阶段之后、`make image` 之前调用：`.config` 属于复用的 `ib/` 缓存，
/// 队列串行 + 每次整块重写 + 基线固定是官方原件，保证既不残留上一次的选择，
/// 也不会把“机型自带值”越改越失真。
///
/// `ib_dir` 是 `<ib_cache_dir>/<key>`（官方原件与快照在那儿），`ib_root` 是解压出来的 IB 根目录。
pub async fn apply(
    runner: &dyn Runner,
    ib_dir: &str,
    ib_root: &str,
    target: &str,
    fmts: &ImageFormats,
    bus: &EventBus,
    stage: &'static str,
) -> Result<Effective, ApplyError> {
    // `target` 只为日志服务：同一个开关在不同机型上含义不同（见 [`boot_noop_note`]），
    // 写 `.config` 本身与 target 无关（永远整块重写 10 个符号，幂等且对不存在的符号无害）。
    let fail = |text: String| ApplyError { code: "image_format_config_write_failed", text };

    // ── 1. 工具预检：缺了就在装包之前拦下 ─────────────────────────
    if let Some(cmd) = tools_probe_cmd(fmts, ib_root) {
        let out = runner.exec(&cmd).await.map_err(|e| ApplyError {
            code: "image_format_tool_missing",
            text: format!("镜像格式工具探测没跑成：{e}"),
        })?;
        let missing: Vec<&str> = out.stdout.lines().filter_map(|l| l.strip_prefix("MISS ").map(str::trim)).collect();
        if !missing.is_empty() {
            let needs = tools_required(fmts);
            let mut text = String::from("镜像格式预检：构建机上缺了所选格式需要的工具，已在下载与装包之前拦下。\n");
            for m in &missing {
                if let Some(n) = needs.iter().find(|n| n.label == *m) {
                    text.push_str(&format!("缺 {}（用来出 {}）。修法：{}\n", n.label, n.what, n.install));
                }
            }
            text.push_str(
                "不拦的后果：make image 先下载包索引、装包（实测 4 分钟上下），最后才挂在组镜像那一步，\n\
                 报 `WARNING: Install qemu-img to create VDI/VMDK images`（或 `Please install mkisofs.`）+ 退出码 1 —— 现象像包出了问题，实际是缺工具。",
            );
            return Err(ApplyError { code: "image_format_tool_missing", text });
        }
    }

    // ── 2. 读官方原件（基线）与当前 `<IB>/.config`（只为识别外部改动）─────
    // 整文件走 SFTP，不用 exec cat：exec 会按字符截断超长行，`.config` 里有长行，
    // 钳过的内容传回去就把缓存文件弄坏了。
    let path = format!("{ib_root}/.config");
    let orig_path = toolchain::config_orig_path(ib_dir);
    let last_path = toolchain::config_last_path(ib_dir);
    if !runner.remote_exists(&path).await.map_err(|e| fail(format!("检查 {path} 是否存在失败：{e}")))? {
        return Err(fail(format!(
            "ImageBuilder 根目录里没有 {path} —— 工具链解压不完整，镜像格式没处写。\n修法：删掉 ib/ 缓存里这个组合的目录，重新构建（会自动重下载）"
        )));
    }
    if !runner.remote_exists(&orig_path).await.map_err(|e| fail(format!("检查 {orig_path} 是否存在失败：{e}")))? {
        return Err(fail(format!(
            "ib/ 缓存里没有官方 `.config` 原件（{orig_path}）—— 这份缓存没钉住官方状态，重写时不知道“机型自带值”是多少。\n\
             现象会是：根分区大小“沿随机型”沿到一个空的值，x86 上 make 挂在 `dd: invalid number` / `ptgen`。\n\
             修法：删掉 ib/ 缓存里这个组合的目录，重新构建（会自动重下载并重新解压）"
        )));
    }
    let baseline = pull_text(runner, &orig_path).await?;
    let current = pull_text(runner, &path).await?;
    let last = if runner.remote_exists(&last_path).await.map_err(|e| fail(format!("检查 {last_path} 失败：{e}")))? {
        Some(pull_text(runner, &last_path).await?)
    } else {
        None
    };

    // ── 2b. 下面就要把 `<IB>/.config` 按官方原件重写，先把“被谁改过”说清楚 ────
    // 现有文档还让人去查 `ib/` 里的 `.config`，所以“手改会被还原”必须显式讲，不能静默。
    if let Some(last) = &last {
        if !same_text(last, &current) {
            bus.warn_line(
                stage,
                "image_config_restored",
                format!(
                    "{path} 与本工具上次写回的内容不一致（有人手改过这份缓存，或被其它工具动过）：\
                     本次已按官方原件（{orig_path}）恢复，并重新注入你在第 7 步选的配置，那份改动已丢弃。\
                     这个工具把 ib/ 当官方缓存管：要长期保留手改请用自己的副本。"
                ),
            );
        }
    } else if !same_text(&baseline, &current) {
        // 旧缓存（本机制上线前建的）没有快照：分不清是我们自己上次注入的还是人改的，只说明不告警
        bus.info(
            stage,
            format!(
                "{path} 不是官方原样（多半是旧版本本工具注入过），本次按官方原件重写；\
                 从这次起会留快照 {last_path}，下次能认出外部改动"
            ),
        );
    }

    // ── 3. 以官方原件为基线整块重写，写回 `<IB>/.config`（0644，和包内原文件一致）──
    let new_text = rewrite(&baseline, fmts);
    // 自检：我们生成的内容必须三态干净（Y/not set 两形），否则上传了也是错的
    let own = parse_back(&new_text);
    if let Some((sym, st)) = own.iter().find(|(_, s)| matches!(s, State::Undefined | State::Unexpected(_))) {
        return Err(fail(format!(
            "生成的 .config 内容自检失败：{sym} 回读成 {}（内部 bug，请报这条日志）",
            st.label()
        )));
    }
    // 同上：说好了要写分区大小，自己生成的文本里就得读得回来且只有一个值
    let action = partsize_action(fmts, &strip_marker_block(&baseline));
    if let Some(want) = partsize_written(action) {
        match partsize_back(&new_text) {
            PartsizeBack::Value(n) if n == want => {}
            other => {
                return Err(fail(format!(
                    "生成的 .config 里 {PARTSIZE_SYMBOL} 自检失败：本该是 {want}，回读成 {other:?}（内部 bug，请报这条日志）"
                )))
            }
        }
    }
    runner.write_public(&path, &new_text).await.map_err(|e| fail(format!("写回 {path} 失败：{e}")))?;
    // 快照本次写回的内容：下次开头才能分清“上次我们写的”与“有人手改的”
    runner
        .write_text(&last_path, &new_text)
        .await
        .map_err(|e| fail(format!("写快照 {last_path} 失败：{e}")))?;

    // ── 4. 回读：日志里必须能看到「这次到底是什么配置」─────────────
    let grep = format!("grep -E {} {}", sh_quote(&readback_pattern()), sh_quote(&path));
    let out = runner.exec(&grep).await.map_err(|e| fail(format!("回读 {path} 失败：{e}")))?;
    // grep：0 = 有匹配；1 = 没匹配（我们的块没落地，必须失败）；>=2 = grep 自己出错
    if out.code >= 2 {
        return Err(cmd_fail("回读", &grep, &out.first_problem_line(), out.code));
    }
    if out.code == 1 || out.stdout.trim().is_empty() {
        return Err(fail(format!(
            "写回后回读 {path}，10 个格式开关一行都没找到 —— 写入没落地（或文件被别的过程改回去了）。\n执行的命令：{grep}"
        )));
    }
    let states = parse_back(&out.stdout);
    let mut effective = Effective::new();
    for f in FORMATS {
        let st = states.iter().find(|(s, _)| *s == f.symbol).map(|(_, s)| s).expect("parse_back 必含全部符号");
        bus.info(stage, format!("镜像格式（本次生效）{}: {}", f.symbol, st.label()));
        if matches!(st, State::Unexpected(_)) {
            bus.warn_line(
                stage,
                "image_format_unexpected_value",
                format!("{} 的值不是 y（见上一行），按启用对待；这通常说明 ib/ 缓存里的 .config 被手改过", f.symbol),
            );
        }
        if matches!(st, State::Undefined) {
            bus.warn_line(
                stage,
                "image_format_config_write_failed",
                format!("写回后回读 {path} 里没有 {} 这一行，本次这个开关的结果不可信", f.symbol),
            );
        }
        effective.insert(f.field.to_string(), Value::Bool(st.enabled()));
        // 引导开关补一句“在本机型上管不管事”（不补的话，`未启用` 在 loongarch64 上是
        // “唯一的可引导盘没了”，在 ath79 上是“什么都没发生”——同一段日志两种含义）
        if let Some(note) = boot_noop_note(target, f.field, st.enabled()) {
            match note.warn_code {
                Some(code) => bus.warn_line(stage, code, note.text),
                None => bus.info(stage, note.text),
            }
        }
    }
    // 分区大小（第 7 步那个启用/禁用滑块）：日志与摘要都得说清「这次到底是多少、谁定的」。
    // `machine` 从**官方原件**里读（删旧块之后的原文）—— 它就是“不覆盖时会用哪个数”，
    // 不会因为上一次开过覆盖而被丢掉。
    let outside = strip_marker_block(&baseline);
    let machine = partsize_back(&outside);
    let got = partsize_back(&out.stdout);
    record_partsize(bus, stage, action, &machine, &got, &mut effective, uses_ext4_or_virtual(fmts));

    // ── 5. 保险：HAVE_DOT_CONFIG 必须还是 y ────────────────────────
    // 它若是 n/缺失，`toplevel.mk` 的 `.config` 规则会重新生成整个文件，
    // 我们刚写的块会被静默抹掉 —— 现象是「勾了 ext4 但没产出」，查都查不到。
    let hd = runner
        .exec(&format!("grep -m1 '^CONFIG_HAVE_DOT_CONFIG=' {}", sh_quote(&path)))
        .await
        .map_err(|e| fail(format!("检查 HAVE_DOT_CONFIG 失败：{e}")))?;
    if !hd.stdout.lines().any(|l| l.trim_end() == "CONFIG_HAVE_DOT_CONFIG=y") {
        return Err(fail(format!(
            "{path} 里没有 CONFIG_HAVE_DOT_CONFIG=y：这样 make 会重新生成 .config，把本次写入的格式开关全部抹掉（现象是勾了却没产出）。\n这份 ImageBuilder 包本身就不完整，删掉 ib/ 缓存里该组合重下"
        )));
    }

    Ok(effective)
}

/// 本次真的会写进块里的分区大小值（`None` = 不写这一行）。
fn partsize_written(action: PartsizeAction) -> Option<u32> {
    match action {
        PartsizeAction::Override(n) => Some(n),
        PartsizeAction::Fallback => Some(ROOTFS_PARTSIZE_DEFAULT),
        _ => None,
    }
}

/** 本次勾的格式里有没有真的读这个参数的（ext4 / 虚拟盘走 `include/image.mk` 的 `mkfs/ext4 -l $(ROOTFS_PARTSIZE)`） */
fn uses_ext4_or_virtual(fmts: &ImageFormats) -> bool {
    flag(fmts, "target_rootfs_ext4fs")
        || flag(fmts, "qcow2_images")
        || flag(fmts, "vdi_images")
        || flag(fmts, "vmdk_images")
        || flag(fmts, "vhdx_images")
}

/// 分区大小的日志 + 摘要字段。
///
/// 为什么日志要分四种口径写：上一代只有一句「补了 256 MB」，排查「ext4 镜像怎么才这么大」的人
/// 根本不知道该去页面哪个开关。现在四种情况各自点名“谁决定的、机型原值多少、本次生效多少”。
///
/// `uses_ext4_or_virtual`：机型 `.config` 里没有这一行时，这句话得知道本次有没有格式真的读它。
/// 不能一律说“这个机型不认该符号、写了也没用”：`include/image.mk:312` 的 `mkfs/ext4 -l` 对所有 target
/// 都吃这个值（ath79 实测：缺符号又勾 ext4 → `*1024*1024` 算术报错退出码 2，见 内部设计记录 04 §9.3）。
fn record_partsize(
    bus: &EventBus,
    stage: &'static str,
    action: PartsizeAction,
    machine: &PartsizeBack,
    got: &PartsizeBack,
    effective: &mut Effective,
    uses_ext4: bool,
) {
    match action {
        PartsizeAction::Override(n) => match machine.value() {
            Some(m) if m != n => bus.info(
                stage,
                format!(
                    "镜像几何 {PARTSIZE_SYMBOL}: {n} MiB（机型原值 {m} → 本次 {n}，已按第 7 步「根分区大小」覆盖）"
                ),
            ),
            Some(m) => bus.info(
                stage,
                format!("镜像几何 {PARTSIZE_SYMBOL}: {n} MiB（与机型原值 {m} 相同，开不开覆盖结果一样）"),
            ),
            None => bus.info(
                stage,
                format!(
                    "镜像几何 {PARTSIZE_SYMBOL}: {n} MiB（官方 ImageBuilder 的 `.config` 里没有这一行）。{}",
                    if uses_ext4 {
                        "但本次勾了 ext4 / 虚拟盘：`include/image.mk` 的 `mkfs/ext4 -l $(ROOTFS_PARTSIZE)` 会吃这个值，所以这一行照写（机型自带的没有，写了就是本次这个数）"
                    } else {
                        "本次勾的格式里没有读它的（机型 Makefile 不引用，也没勾 ext4 / 虚拟盘）：写了不改变产物，这里留一行说明写了什么"
                    }
                ),
            ),
        },
        PartsizeAction::Fallback => bus.info(
            stage,
            format!(
                "根分区大小：没开覆盖，但官方 `.config` 里没有 {PARTSIZE_SYMBOL} 这一行而 ext4 需要它：块内补 {ROOTFS_PARTSIZE_DEFAULT} MiB（不补 make 会在 mkfs.ext4 前算术报错退出码 2，ath79 实测）"
            ),
        ),
        PartsizeAction::Inherit => match machine.value() {
            Some(m) => bus.info(
                stage,
                format!("根分区大小：未开覆盖，沿随机型 `.config`（本次生效 {m} MiB，这一行没被动过）"),
            ),
            None => bus.info(
                stage,
                format!(
                    "根分区大小：未开覆盖，官方 ImageBuilder 的 `.config` 里也没有 {PARTSIZE_SYMBOL} 这一行（这个机型不引用 `$(ROOTFS_PARTSIZE)`，不补是故意的）"
                ),
            ),
        },
        PartsizeAction::NotApplicable => bus.info(
            stage,
            "根分区大小：本次所选格式（ISO / rootfs.tar.gz）不使用该参数，已忽略填写值（机型自带的分区几何一行没动）",
        ),
        PartsizeAction::Invalid => bus.warn_line(
            stage,
            "rootfs_partsize_invalid",
            format!(
                "第 7 步填的根分区大小不在 {ROOTFS_PARTSIZE_MIN}–{ROOTFS_PARTSIZE_MAX} MiB 之间（提交时本该被 `rootfs_partsize_range` 拦下），本次按不覆盖处理"
            ),
        ),
    }

    // 写坏了要说破：说好了写 N，grep 回来却不是 N，意味着 `ib/` 缓存里的 `.config` 被别的东西改回去了
    if let Some(want) = partsize_written(action) {
        match got {
            PartsizeBack::Value(n) if *n == want => {}
            other => bus.warn_line(
                stage,
                "rootfs_partsize_readback_mismatch",
                format!(
                    "{PARTSIZE_SYMBOL} 写回后回读不是本次该生效的值（期望 {want} MiB，读到 {other:?}）：本次镜像尺寸可能与页面上填的不一致"
                ),
            ),
        }
    }
    if let PartsizeBack::Unparsable(raw) = machine {
        bus.warn_line(
            stage,
            "rootfs_partsize_invalid",
            format!("机型 `.config` 里原来的 {PARTSIZE_SYMBOL} 读不出整数（{raw}）：排查时别把那个值当参考"),
        );
    }

    // 摘要里记**回读到的生效值**，不是提交值 —— 与 10 个开关同一口径：
    // 历史页要能回答“那次构建出来的盘到底是多大”，两者不一致本身就是必须暴露的问题。
    effective.insert(PARTSIZE_FIELD.to_string(), got.value().map_or(Value::Null, Value::from));
}

/// 把构建机上的一个文本文件读进内存（走 SFTP：`exec cat` 会钳超长行，见 [`apply`]）。
async fn pull_text(runner: &dyn Runner, path: &str) -> Result<String, ApplyError> {
    let tmp = std::env::temp_dir().join(format!("iwrt-ibconfig-{}", uuid::Uuid::new_v4()));
    let r = async {
        runner
            .download(path, &tmp, None)
            .await
            .map_err(|e| ApplyError { code: "image_format_config_write_failed", text: format!("下载 {path} 失败：{e}") })?;
        std::fs::read_to_string(&tmp)
            .map_err(|e| ApplyError { code: "image_format_config_write_failed", text: format!("读 {path} 失败：{e}") })
    }
    .await;
    let _ = std::fs::remove_file(&tmp);
    r
}

/// 两份 `.config` 算不算“同一份内容”：只容忍末尾换行差异（写回与 SFTP 往返不会改其它字节）。
fn same_text(a: &str, b: &str) -> bool {
    a.trim_end() == b.trim_end()
}

/// 三段式命令失败（与 pipeline::Fail::command 同格式：哪一步 / 命令 / 第一条报错）。
fn cmd_fail(step: &str, cmd: &str, first: &str, code: i32) -> ApplyError {
    ApplyError {
        code: "image_format_config_write_failed",
        text: format!("{step} 失败（退出码 {code}）\n执行的命令：{cmd}\n第一条报错：{first}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 引导开关的作用域表必须照住上游源码事实（行号见 [`BootEffect`] 的注释）。
    /// 这张表同时决定三件事：校验拦不拦、界面置不置灰、日志怎么说 —— 改它得拿源码行号说话，
    /// 不能凭“看着像路由器”改。不锁住会看到：某次“顺手优化”把 armsr 改成 Gates，
    /// 于是 armsr 用户两个引导开关都关就被拦住，而那个配置本来能正常出 `combined-efi.img.gz`。
    #[test]
    fn boot_effect_table_matches_upstream() {
        use BootEffect::*;
        for (t, bios, efi) in [
            ("x86", Gates, Gates),
            ("loongarch64", NotInKconfig, Gates),
            ("armsr", NotInKconfig, ExistsNoGate),
            ("ath79", NotInKconfig, NotInKconfig),
            ("mediatek", NotInKconfig, NotInKconfig),
        ] {
            assert_eq!(boot_effect(t, "grub_images"), Some(bios), "{t} 的 BIOS 开关");
            assert_eq!(boot_effect(t, "grub_efi_images"), Some(efi), "{t} 的 UEFI 开关");
        }
        // 非引导字段不在这张表里（回 None），不能被前端拿去当“无效”而置灰
        assert_eq!(boot_effect("x86", "target_rootfs_ext4fs"), None);
        assert_eq!(boot_effect("x86", "iso_images"), None);
        // 校验只认 Gates：x86 两个都在，loongarch64 只有 EFI，armsr/路由器集合为空
        assert_eq!(boot_gating_fields("x86"), vec!["grub_images", "grub_efi_images"]);
        assert_eq!(boot_gating_fields("loongarch64"), vec!["grub_efi_images"]);
        assert!(boot_gating_fields("armsr").is_empty(), "armsr 的 combined-efi 是无条件的");
        assert!(boot_gating_fields("ath79").is_empty());
    }

    /// 机型 `.config` 缺 `PARTSIZE` 那一行时，日志得区分“本次有没有格式真的读它”。
    /// 一律写成“机型不认、写了没用”会说谎：`include/image.mk:312` 的 `mkfs/ext4 -l` 对所有 target 都吃这个值
    /// （ath79 实测：缺符号又勾 ext4 → `*1024*1024` 算术报错退出码 2）。
    #[test]
    fn ext4_or_virtual_decides_whether_partsize_is_read() {
        let d = ImageFormats::default();
        assert!(d.target_rootfs_squashfs, "默认勾 squashfs");
        assert!(!uses_ext4_or_virtual(&d), "只勾 squashfs 时没人读这个参数（ath79 那种情况）");

        let e = ImageFormats {
            target_rootfs_ext4fs: true,
            ..Default::default()
        };
        assert!(uses_ext4_or_virtual(&e), "勾了 ext4 就一定被 mkfs/ext4 读");

        let q = ImageFormats {
            qcow2_images: true,
            ..Default::default()
        };
        assert!(uses_ext4_or_virtual(&q), "虚拟盘走同一个 ext4/squashfs 底盘");

        // 不能把 squashfs 自己算进去：它在不引用 PARTSIZE 的机型上真的不读
        let s = ImageFormats {
            target_rootfs_squashfs: true,
            target_rootfs_ext4fs: false,
            ..Default::default()
        };
        assert!(!uses_ext4_or_virtual(&s));
    }

    /// 回读日志里那句“本机型管不管事”只在**不门控**时补，且只有“勾了却空操作”才发 warn。
    /// 不补会看到的现场：ath79 和 loongarch64 的日志都写 `CONFIG_GRUB_EFI_IMAGES: 未启用`，
    /// 前者什么都没少，后者唯一的可引导盘没了 —— 同一段日志两种含义。
    #[test]
    fn boot_noop_note_only_for_ineffective_boot_switches() {
        // ath79：两个都不存在 → 都补一句；勾着的那条才 warn
        let n = boot_noop_note("ath79", "grub_images", true).expect("ath79 的 BIOS 要补话");
        assert_eq!(n.warn_code, Some("image_format_boot_noop_on_target"));
        assert!(n.text.contains("CONFIG_GRUB_IMAGES"), "要说符号名：{}", n.text);
        assert!(n.text.contains("Kconfig 里没有这个开关"), "{}", n.text);
        let n2 = boot_noop_note("ath79", "grub_efi_images", false).expect("没勾也要说明");
        assert_eq!(n2.warn_code, None, "没勾一个空开关不该 warn");

        // armsr：EFI 符号存在但不门控
        let n3 = boot_noop_note("armsr", "grub_efi_images", true).expect("armsr 的 EFI 要补话");
        assert_eq!(n3.warn_code, Some("image_format_boot_noop_on_target"));
        assert!(n3.text.contains("不拿它当门"), "{}", n3.text);

        // loongarch64：EFI 是真门控 → 不补；BIOS 不存在 → 补
        assert!(boot_noop_note("loongarch64", "grub_efi_images", false).is_none());
        assert!(boot_noop_note("loongarch64", "grub_efi_images", true).is_none());
        assert!(boot_noop_note("loongarch64", "grub_images", true).is_some());

        // x86：两个都门控 → 不插废话
        assert!(boot_noop_note("x86", "grub_images", true).is_none());
        assert!(boot_noop_note("x86", "grub_efi_images", false).is_none());

        // 非引导字段不在这张表里（ext4/ISO 勾不勾与这张表无关，不该被说成“空操作”）
        assert!(boot_noop_note("ath79", "target_rootfs_ext4fs", true).is_none());
        assert!(boot_noop_note("x86", "iso_images", true).is_none());
    }

    /// 真实素材：25.12.2 x86/64 官方 IB 包 `.config` 的相关段（解压实测截的），
    /// 含两行相邻的 GRUB_IMAGES / GRUB_EFI_IMAGES 与 `# ... is not set` 形态。
    const X86: &str = "\
CONFIG_HAVE_DOT_CONFIG=y
#
# Root filesystem archives
#
# CONFIG_TARGET_ROOTFS_CPIOGZ is not set
CONFIG_TARGET_ROOTFS_TARGZ=y

#
# Root filesystem images
#
# CONFIG_TARGET_ROOTFS_EROFS is not set
CONFIG_TARGET_ROOTFS_EXT4FS=y
CONFIG_TARGET_EXT4_RESERVED_PCT=0
CONFIG_TARGET_EXT4_BLOCKSIZE_4K=y
CONFIG_TARGET_EXT4_BLOCKSIZE=4096
CONFIG_TARGET_ROOTFS_SQUASHFS=y
CONFIG_TARGET_SQUASHFS_BLOCK_SIZE=256
CONFIG_GRUB_IMAGES=y
CONFIG_GRUB_EFI_IMAGES=y
CONFIG_GRUB_CONSOLE=y
CONFIG_GRUB_TITLE=\"ImmortalWrt\"
CONFIG_ISO_IMAGES=y
CONFIG_QCOW2_IMAGES=y
CONFIG_VDI_IMAGES=y
CONFIG_VMDK_IMAGES=y
CONFIG_VHDX_IMAGES=y
CONFIG_TARGET_IMAGES_GZIP=y
";

    /// ath79 形态：GRUB/ISO/QCOW2/VDI/VMDK/VHDX 六行根本不存在，
    /// TARGZ/EXT4FS 是 `# ... is not set`（实测官方 ath79/generic 24.10.7）。
    const ATH79: &str = "\
CONFIG_HAVE_DOT_CONFIG=y
# CONFIG_TARGET_ROOTFS_TARGZ is not set
# CONFIG_TARGET_ROOTFS_EXT4FS is not set
CONFIG_TARGET_ROOTFS_SQUASHFS=y
";

    fn line_count(text: &str, symbol: &str) -> usize {
        text.lines()
            .filter(|l| {
                let t = l.trim_end();
                t.starts_with(&format!("{symbol}=")) || t == format!("# {symbol} is not set")
            })
            .count()
    }

    #[test]
    fn symbols_are_mechanical_uppercase_of_fields() {
        // 符号名必须能由字段名机械推出，两处手写不一致就是漂移的开始
        for f in FORMATS {
            assert_eq!(f.symbol.to_lowercase(), format!("config_{}", f.field), "{f:?}");
        }
        assert_eq!(FORMATS.iter().filter(|f| f.group == Group::Boot).count(), 2, "引导组就两个");
        // 分区大小不走 FORMATS 表（它是 int 不是开关），但名字同样钉死：
        // 注意 Kconfig 里这个符号是**单数** `PARTSIZE`，而字段名按本项目口径用复数，
        // 所以这里不是机械映射，而是两个名字各自写死 + 下面的 serde 对照防它们偏移。
        assert_eq!(PARTSIZE_SYMBOL, "CONFIG_TARGET_ROOTFS_PARTSIZE", "上游符号名写错了就是静默无效");
        let json = serde_json::to_value(ImageFormats::default()).unwrap();
        assert!(
            json.get(PARTSIZE_FIELD).is_some(),
            "{PARTSIZE_FIELD} 必须是 ImageFormats 里真实存在的字段名（历史页与前端都读这个 key）"
        );
        for field in PARTSIZE_CONSUMERS {
            assert!(FORMATS.iter().any(|f| f.field == field), "{field} 得先在 FORMATS 里");
        }
    }

    #[test]
    fn defaults_block_is_two_groups_with_plan_values() {
        let block = canonical_block("", &ImageFormats::default());
        assert!(block.starts_with(MARK_BEGIN) && block.trim_end().ends_with(MARK_END));
        assert!(block.contains("CONFIG_GRUB_IMAGES=y"));
        assert!(block.contains("CONFIG_GRUB_EFI_IMAGES=y"));
        assert!(block.contains("CONFIG_TARGET_ROOTFS_SQUASHFS=y"));
        assert!(block.contains("# CONFIG_TARGET_ROOTFS_EXT4FS is not set"));
        assert!(block.contains("# CONFIG_VDI_IMAGES is not set"));
        assert_eq!(
            block.lines().count(),
            13,
            "两行标记 + 10 行开关 + 默认开覆盖时的分区大小一行：{block}"
        );
        // 默认是「开覆盖 + 300」：块里必须带上分区大小（前端默认值与实际写入必须一致）
        assert!(block.contains(&format!("{PARTSIZE_SYMBOL}={ROOTFS_PARTSIZE_DEFAULT}")), "{block}");
    }

    /// 真实 x86 全 y 的文件写成默认（只 squashfs + 两引导）：
    /// 10 个符号各剩一行，别的行（EXT4 的伴生项、GRUB_TITLE、CPIOGZ）一行不少。
    #[test]
    fn rewrite_x86_all_y_to_defaults_keeps_neighbours_intact() {
        let out = rewrite(X86, &ImageFormats::default());
        for f in FORMATS {
            assert_eq!(line_count(&out, f.symbol), 1, "{} 应只剩一行", f.symbol);
        }
        assert!(out.contains("CONFIG_GRUB_IMAGES=y"), "默认引导是全选，不该是 not set");
        // 引导组默认全选、格式组只 squashfs：
        assert_eq!(line_count(&out, "CONFIG_GRUB_EFI_IMAGES"), 1);
        assert!(out.contains("CONFIG_GRUB_EFI_IMAGES=y"));
        // 没选中的：原文件里的 =y 必须被删干净，只剩块里的 not set 一行
        assert!(out.contains("# CONFIG_VDI_IMAGES is not set"));
        // 邻居不许被误伤
        assert!(out.contains("CONFIG_TARGET_EXT4_BLOCKSIZE=4096"));
        assert!(out.contains("CONFIG_GRUB_CONSOLE=y"));
        assert!(out.contains("CONFIG_GRUB_TITLE=\"ImmortalWrt\""));
        assert!(out.contains("# CONFIG_TARGET_ROOTFS_CPIOGZ is not set"), "CPIOGZ 不在 10 项里，原行保持原样");
        assert!(out.contains("CONFIG_HAVE_DOT_CONFIG=y"), "HAVE_DOT_CONFIG 不许被动");
    }

    /// 安全网（24.10.7 ath79 真机踩出来的坑）：**关了覆盖**、机型 `.config` 又没有 PARTSIZE 行、
    /// 却勾了 ext4 时，`Image/mkfs/ext4` 的 `-l $(ROOTFS_PARTSIZE)` 会因空值算术报错，
    /// make image 直接退出码 2 死在 root.ext4 —— 所以这种组合必须补默认值。
    /// 补值的三条规矩：缺了才补、块内补的下次还删得掉（幂等）。
    #[test]
    fn inherit_on_machine_without_the_symbol_still_gets_default_for_ext4() {
        let ath79 = "CONFIG_HAVE_DOT_CONFIG=y\nCONFIG_TARGET_ROOTFS_SQUASHFS=y\n";
        let f = ImageFormats {
            target_rootfs_ext4fs: true,
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let once = rewrite(ath79, &f);
        assert!(
            once.contains(&format!("{PARTSIZE_SYMBOL}={ROOTFS_PARTSIZE_DEFAULT}")),
            "缺原值必须补：{once}"
        );
        let twice = rewrite(&once, &f);
        assert_eq!(line_count(&twice, PARTSIZE_SYMBOL), 1, "第二遍不得叠补值");
        assert_eq!(once, twice, "补值在块内 → 重写必须完全幂等");
    }

    /// 开覆盖：机型自带的 300（x86 实测 25.12.2 `.config:273`）必须被删掉，只剩块内那一行。
    /// 不删就会出现两行：make 虽然按后写的赢，但 grep 回读与下次「机型原值是多少」都会失真。
    #[test]
    fn override_replaces_the_machine_value() {
        let x86ish = "CONFIG_TARGET_ROOTFS_EXT4FS=y\nCONFIG_TARGET_ROOTFS_PARTSIZE=300\n";
        let f = ImageFormats {
            target_rootfs_ext4fs: true,
            target_rootfs_partsizes: Some(512),
            ..Default::default()
        };
        let out = rewrite(x86ish, &f);
        assert!(out.contains(&format!("{PARTSIZE_SYMBOL}=512")), "必须写用户填的值：{out}");
        assert!(!out.contains("=300"), "机型原行必须删干净：{out}");
        assert_eq!(line_count(&out, PARTSIZE_SYMBOL), 1, "全文件只许剩一行：{out}");
        assert_eq!(partsize_back(&out).value(), Some(512));
        // 幂等：第二遍不会把「自己上次写的 512」当机型原值，也不会叠行
        assert_eq!(rewrite(&out, &f), out, "开覆盖也必须幂等");
    }

    /// 关覆盖（滑块关掉）：必须**一行都不动** —— 这就是“不覆盖真的没碰文件”的证据。
    /// 反过来若我们把原行删了，用户会看到页面上写着“跟随机型默认”但产物尺寸变了。
    #[test]
    fn inherit_keeps_the_machine_line_verbatim() {
        let x86ish = "CONFIG_TARGET_ROOTFS_EXT4FS=y\nCONFIG_TARGET_ROOTFS_PARTSIZE=1024\n";
        let f = ImageFormats {
            target_rootfs_ext4fs: true,
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let out = rewrite(x86ish, &f);
        assert!(out.contains("CONFIG_TARGET_ROOTFS_PARTSIZE=1024\n"), "原行必须原样在：{out}");
        assert_eq!(line_count(&out, PARTSIZE_SYMBOL), 1, "块内不该多写一行：{out}");
        assert_eq!(partsize_back(&out).value(), Some(1024), "生效值就是机型原值");
        assert_eq!(partsize_action(&f, x86ish), PartsizeAction::Inherit);
    }

    /// 官方 25.12.2 x86/64 `.config` 的「Image Options」段（解压实测截的，见 `.config:269-276`）：
    /// 机型自带 `CONFIG_TARGET_ROOTFS_PARTSIZE=300` —— 这一行就是本次回归的关键素材。
    const X86_IMAGE_OPTIONS: &str = "\
#
# Image Options
#
CONFIG_TARGET_KERNEL_PARTSIZE=32
CONFIG_TARGET_ROOTFS_PARTSIZE=300
CONFIG_TARGET_ROOTFS_PARTNAME=\"\"
# CONFIG_TARGET_ROOTFS_PERSIST_VAR is not set
# end of Target Images
";

    /// 官方 24.10.7 ath79/generic `.config` 的同一段（解压实测截的）：整个文件里
    /// 根本没有 PARTSIZE 这一行（`grep -c` = 0），它的 Kconfig 就没这个符号。
    const ATH79_IMAGE_OPTIONS: &str = "\
CONFIG_TARGET_UBIFS_JOURNAL_SIZE=\"\"

#
# Image Options
#
# CONFIG_TARGET_ROOTFS_PERSIST_VAR is not set
# end of Target Images
";

    /// 本次线上回归的正向版本：默认（开覆盖 300）建一次，再把滑块关掉、不勾 ext4，
    /// 机型自带的 300 必须还在，回读仍是 300（`apply()` 每次以官方原件为基线才做得到）。
    ///
    /// 不这样做会看到：这份缓存里**彻底没有**这一行，`include/image.mk:217` 算出空的
    /// `ROOTFS_PARTSIZE` → x86 的 `pad-to` 变成 `dd bs=`（`dd: invalid number`）、
    /// `gen_image_generic.sh` 参数塔缩挂在 `ptgen`，报错完全看不出是根分区大小。
    #[test]
    fn x86_override_then_inherit_keeps_the_machine_line() {
        let base = format!("{X86}{X86_IMAGE_OPTIONS}");

        // 第一轮：页面默认（squashfs + 根分区大小开覆盖 300）
        let first = ImageFormats::default();
        let r1 = rewrite(&base, &first);
        assert_eq!(
            partsize_action(&first, &strip_marker_block(&r1)),
            PartsizeAction::Override(300)
        );
        assert_eq!(partsize_back(&r1).value(), Some(300));
        assert_eq!(line_count(&r1, PARTSIZE_SYMBOL), 1, "开覆盖只许剩块内那一行：{r1}");
        // 机型自带那行在这一轮**确实被删掉了** —— 这就是“基线必须回到官方原件”的原因
        assert_eq!(
            partsize_back(&strip_marker_block(&r1)).value(),
            None,
            "块外已经没有机型行了：{r1}"
        );

        // 第二轮：关掉滑块、不勾 ext4（就是本次出问题那次提交）。
        // 基线仍是官方原件（`ib/<key>/.iwrt-ib-config.orig`），不是上一轮写回的那份。
        let second = ImageFormats {
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let r2 = rewrite(&base, &second);
        assert_eq!(
            partsize_action(&second, &strip_marker_block(&r2)),
            PartsizeAction::Inherit,
            "基线里有机型行 → Inherit；拿到 Fallback/Override 都说明基线不对"
        );
        assert_eq!(
            partsize_back(&r2).value(),
            Some(300),
            "关掉覆盖必须沿回机型自带的 300，不能变成空"
        );
        assert_eq!(line_count(&r2, PARTSIZE_SYMBOL), 1, "只剩机型自带那一行");
        assert_eq!(
            partsize_back(&strip_marker_block(&r2)).value(),
            Some(300),
            "读到的 300 必须来自块外那行机型自带的，不是上一轮残留的"
        );
    }

    /// ath79 这类机型的官方 `.config` 本来就没这一行：「沿随机型」就是什么都不写。
    /// 不能因为要修 x86 就多塑一行：该机型不引用 `$(ROOTFS_PARTSIZE)`，写了不会改变
    /// sysupgrade 的分区布局，只会把「哪些符号被本工具动过」这个集合弄浑。
    #[test]
    fn ath79_inherit_still_writes_no_partsize_line() {
        let f = ImageFormats {
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let r = rewrite(ATH79_IMAGE_OPTIONS, &f);
        assert_eq!(
            partsize_action(&f, &strip_marker_block(&r)),
            PartsizeAction::Inherit
        );
        assert_eq!(partsize_back(&r).value(), None);
        assert!(
            !r.contains(PARTSIZE_SYMBOL),
            "这个机型不认该符号，一个字符都不该多写：\n{r}"
        );
        assert!(r.contains("CONFIG_TARGET_UBIFS_JOURNAL_SIZE=\"\""));
        assert!(r.contains("# CONFIG_TARGET_ROOTFS_PERSIST_VAR is not set"));
    }

    /// ath79 勾了 ext4 但仍没开覆盖：官方 `.config` 里没这一行而 `make_ext4fs -l` 需要它，
    /// 只能在块里补默认 300（不补会在 mkfs.ext4 前算术报错退出码 2）。
    #[test]
    fn ath79_ext4_without_override_falls_back_to_default() {
        let f = ImageFormats {
            target_rootfs_ext4fs: true,
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let r = rewrite(ATH79_IMAGE_OPTIONS, &f);
        assert_eq!(
            partsize_action(&f, &strip_marker_block(&r)),
            PartsizeAction::Fallback
        );
        assert_eq!(partsize_back(&r).value(), Some(ROOTFS_PARTSIZE_DEFAULT));
        assert_eq!(
            partsize_back(&strip_marker_block(&r)).value(),
            None,
            "补的值只应在块内（块外仍是官方那份没这一行的）：{r}"
        );
        assert_eq!(line_count(&r, PARTSIZE_SYMBOL), 1, "补的就该这一行：{r}");
    }

    /// 反面教材（钉住“基线为什么必须是官方原件”）：拿**上一轮写回的 `.config`** 当基线，
    /// 开过覆盖的那一轮已经把机型自带行删掉了，下一轮“沿随机型”只能沿到空。
    /// 这正是本次线上现象，所以这个测试期望的是「拿不到值」，不是「拿到 300」。
    #[test]
    fn chaining_the_previous_rounds_config_loses_the_line() {
        let base = format!("{X86}{X86_IMAGE_OPTIONS}");
        let r1 = rewrite(&base, &ImageFormats::default());
        let second = ImageFormats {
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let r2 = rewrite(&r1, &second); // 旧写法：拿上一轮的结果当基线
        assert_eq!(line_count(&r2, PARTSIZE_SYMBOL), 0, "{r2}");
        assert_eq!(
            partsize_back(&r2).value(),
            None,
            "沿到了一个不存在的值：就是本次的 bug（x86 上 make 挂在 dd / ptgen）"
        );
    }

    /// 只勾 ISO / targz：这两个格式根本不读该参数（源码见 `PARTSIZE_CONSUMERS` 注释），
    /// 所以即使 spec 里存着 512（前端会置灰，但绕过前端直接 POST 也得同样结果），
    /// 既不能写进块里，也不能删机型原行。
    #[test]
    fn iso_and_targz_only_never_touches_partsize() {
        let x86ish = "CONFIG_TARGET_ROOTFS_PARTSIZE=300\nCONFIG_TARGET_ROOTFS_TARGZ=y\n";
        let f = ImageFormats {
            target_rootfs_squashfs: false,
            target_rootfs_targz: true,
            iso_images: true,
            target_rootfs_partsizes: Some(512),
            ..Default::default()
        };
        assert!(!partsize_applicable(&f), "ISO/targz 不是消费者");
        let out = rewrite(x86ish, &f);
        assert!(!out.contains("=512"), "不适用时不得写入：{out}");
        assert!(out.contains("CONFIG_TARGET_ROOTFS_PARTSIZE=300\n"), "机型原行不得被动：{out}");
        assert_eq!(line_count(&out, PARTSIZE_SYMBOL), 1);
    }

    /// 六个消费者逐个都要能触发写入；同时 ISO/targz 单独都不触发。
    #[test]
    fn every_partsize_consumer_triggers_the_write() {
        for field in PARTSIZE_CONSUMERS {
            let mut f = ImageFormats {
                grub_images: true,
                grub_efi_images: true,
                target_rootfs_squashfs: false,
                target_rootfs_partsizes: Some(512),
                ..Default::default()
            };
            let mut v = serde_json::to_value(&f).unwrap();
            v[field] = serde_json::Value::Bool(true);
            f = serde_json::from_value(v).unwrap();
            assert!(partsize_applicable(&f), "{field} 应当用到根分区大小");
            let out = rewrite("CONFIG_HAVE_DOT_CONFIG=y\n", &f);
            assert!(out.contains(&format!("{PARTSIZE_SYMBOL}=512")), "{field} 开着必须写：{out}");
        }
        for field in ["iso_images", "target_rootfs_targz"] {
            let mut v = serde_json::to_value(ImageFormats::default()).unwrap();
            v["target_rootfs_squashfs"] = serde_json::Value::Bool(false);
            v[field] = serde_json::Value::Bool(true);
            let f: ImageFormats = serde_json::from_value(v).unwrap();
            assert!(!partsize_applicable(&f), "{field} 不该被算作用到根分区大小");
        }
    }

    /// 关覆盖 + 机型没这一行 + 没勾 ext4（典型 ath79 只勾 squashfs）：不补是故意的，
    /// 所选格式不引用 `$(ROOTFS_PARTSIZE)`，多写一行只会让 `.config` 里出现机型根本不认的符号。
    #[test]
    fn inherit_without_ext4_and_without_machine_line_writes_nothing() {
        let ath79 = "CONFIG_HAVE_DOT_CONFIG=y\n# CONFIG_TARGET_ROOTFS_EXT4FS is not set\n";
        let f = ImageFormats {
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let out = rewrite(ath79, &f);
        assert_eq!(line_count(&out, PARTSIZE_SYMBOL), 0, "不该多出这一行：{out}");
        assert_eq!(partsize_action(&f, ath79), PartsizeAction::Inherit);
    }

    /// 越界值（提交时 `check()` 应当已经拦下）不能写进 `.config`：
    /// 实测填 0 会让 `ptgen` 与 `make_ext4fs` 在构建期报错但不指向“填小了”。
    #[test]
    fn out_of_range_partsize_is_not_written() {
        for bad in [0u32, 159, ROOTFS_PARTSIZE_MAX + 1, u32::MAX] {
            let f = ImageFormats {
                target_rootfs_ext4fs: true,
                target_rootfs_partsizes: Some(bad),
                ..Default::default()
            };
            assert_eq!(partsize_action(&f, ""), PartsizeAction::Invalid, "{bad}");
            let out = rewrite("CONFIG_TARGET_ROOTFS_PARTSIZE=300\n", &f);
            assert!(!out.contains(&format!("={bad}")), "{bad} 不得写进 .config：{out}");
            assert!(out.contains("CONFIG_TARGET_ROOTFS_PARTSIZE=300\n"), "按不覆盖处理：{out}");
        }
    }

    /// 回读分区大小：后写的赢、行尾注释要剥掉、读不出整数与压根没这一行要能分开。
    #[test]
    fn partsize_back_reads_last_assignment() {
        assert_eq!(partsize_back("").value(), None);
        assert_eq!(partsize_back(""), PartsizeBack::Missing);
        assert_eq!(partsize_back("CONFIG_TARGET_ROOTFS_PARTSIZE=300\n").value(), Some(300));
        assert_eq!(
            partsize_back("CONFIG_TARGET_ROOTFS_PARTSIZE=300\nCONFIG_TARGET_ROOTFS_PARTSIZE=512 # 注释\n").value(),
            Some(512),
            "后写的赢（make 的 include 语义）"
        );
        assert_eq!(
            partsize_back("CONFIG_TARGET_ROOTFS_PARTSIZE=abc\n"),
            PartsizeBack::Unparsable("abc".into())
        );
        assert_eq!(partsize_back("# CONFIG_TARGET_ROOTFS_PARTSIZE is not set\n"), PartsizeBack::Unparsable("该行被写成注释形式（is not set）".into()));
    }

    /// GRUB_IMAGES 的删除不许波及 GRUB_EFI_IMAGES（两行真实相邻，锚定的意义就在这）。
    #[test]
    fn anchored_delete_does_not_eat_grub_efi() {
        let f = ImageFormats {
            grub_images: false,
            grub_efi_images: true,
            ..Default::default()
        };
        let out = rewrite(X86, &f);
        assert_eq!(line_count(&out, "CONFIG_GRUB_IMAGES"), 1);
        assert!(out.contains("# CONFIG_GRUB_IMAGES is not set"));
        assert_eq!(line_count(&out, "CONFIG_GRUB_EFI_IMAGES"), 1);
        assert!(out.contains("CONFIG_GRUB_EFI_IMAGES=y"));
    }

    /// 幂等：同选择连跑两次结果一致；换一套选择后，结果 = 直接按第二套跑一次
    /// （残留开关是这里最怕的东西：现象是「我没勾 vdi 却产出了 vdi」）。
    #[test]
    fn rewrite_is_idempotent_and_no_residue_across_runs() {
        let a = ImageFormats::default();
        let once = rewrite(X86, &a);
        assert_eq!(rewrite(&once, &a), once, "同选择重跑必须一模一样");

        let b = ImageFormats {
            target_rootfs_ext4fs: true,
            target_rootfs_targz: true,
            vdi_images: true,
            ..Default::default()
        };
        let twice = rewrite(&once, &b);
        assert_eq!(twice, rewrite(X86, &b), "第二次跑完必须等于按第二套一次写成，不许有第一次的残留");
        // b 关掉了 iso（a 也关），第一次写过 iso not set；第二次块里也只该有一行
        assert_eq!(line_count(&twice, "CONFIG_ISO_IMAGES"), 1);
        assert_eq!(line_count(&twice, "CONFIG_VDI_IMAGES"), 1);
        assert!(twice.contains("CONFIG_VDI_IMAGES=y"));
    }

    /// 半块（BEGIN 无 END，只可能来自手改/截断）：从 BEGIN 删到文件尾，不留半个块。
    #[test]
    fn half_open_block_is_removed_to_eof() {
        let broken = format!("{MARK_BEGIN}\nCONFIG_A=1\nCONFIG_GRUB_IMAGES=y\n(没有 END)");
        let out = rewrite(&broken, &ImageFormats::default());
        assert!(!out.contains("(没有 END)"));
        assert!(!out.contains("CONFIG_A=1"), "BEGIN 之后的内容按半块语义整段删掉");
        assert_eq!(line_count(&out, "CONFIG_GRUB_IMAGES"), 1, "删干净后由新块重写这一行");
    }

    /// ath79 形态：没有六行也照样写全 10 行；not set 形态被替换成块里的规范行。
    #[test]
    fn ath79_style_missing_symbols_get_written_anyway() {
        let f = ImageFormats {
            target_rootfs_ext4fs: true,
            target_rootfs_targz: true,
            ..Default::default()
        };
        let out = rewrite(ATH79, &f);
        for sym in ["CONFIG_GRUB_IMAGES", "CONFIG_ISO_IMAGES", "CONFIG_VDI_IMAGES"] {
            assert_eq!(line_count(&out, sym), 1, "机型不认的开关也写全（静默无效但日志看得见）：{sym}");
        }
        assert!(out.contains("CONFIG_TARGET_ROOTFS_EXT4FS=y"));
        assert!(out.contains("CONFIG_TARGET_ROOTFS_TARGZ=y"));
        assert_eq!(line_count(&out, "CONFIG_TARGET_ROOTFS_TARGZ"), 1, "原来的 not set 行必须被删掉");
    }

    #[test]
    fn parse_back_three_states_and_last_wins() {
        let text = "\
CONFIG_GRUB_IMAGES=y
CONFIG_ISO_IMAGES=
# CONFIG_TARGET_ROOTFS_TARGZ is not set
CONFIG_TARGET_ROOTFS_EXT4FS=n
";
        let s = parse_back(text);
        let get = |sym: &str| s.iter().find(|(x, _)| *x == sym).unwrap().1.clone();
        assert_eq!(get("CONFIG_GRUB_IMAGES"), State::Enabled);
        assert_eq!(get("CONFIG_ISO_IMAGES"), State::Disabled, "空值 = 未启用");
        assert_eq!(get("CONFIG_TARGET_ROOTFS_TARGZ"), State::Disabled);
        // =n 按启用 + 警告：这就是 ifdef 陷阱，绝不能按「用户写了 n」理解
        assert_eq!(get("CONFIG_TARGET_ROOTFS_EXT4FS"), State::Unexpected("n".into()));
        assert!(get("CONFIG_TARGET_ROOTFS_EXT4FS").enabled());
        assert_eq!(get("CONFIG_VDI_IMAGES"), State::Undefined);

        // 后写的赢（make 的 include 语义）
        let dup = "CONFIG_VDI_IMAGES=y\n# CONFIG_VDI_IMAGES is not set\n";
        assert_eq!(state_of(dup, "CONFIG_VDI_IMAGES"), State::Disabled);
        assert_eq!(state_of("# CONFIG_VDI_IMAGES is not set\nCONFIG_VDI_IMAGES=y\n", "CONFIG_VDI_IMAGES"), State::Enabled);
    }

    /// 回读 grep 模式：GRUB_EFI 的行必须被 GRUB 的模式误捕的情况不存在，
    /// 且三种行形态都能被 grep 抓到。
    #[test]
    fn readback_pattern_matches_all_shapes() {
        let p = readback_pattern();
        // 纯 Rust 侧没法跑 grep，但可以钉住模式本身的结构：每个符号两个分支、全部锚定
        for f in FORMATS {
            assert!(p.contains(&format!("^{}=", f.symbol)));
            assert!(p.contains(&format!("^# {} is not set$", f.symbol)));
        }
        // 分区大小也要进回读 grep：日志与摘要里的「本次生效多少 MiB」就来自这一行
        assert!(p.contains(&format!("^{PARTSIZE_SYMBOL}=")), "{p}");
        assert_eq!(p.split('|').count(), FORMATS.len() * 2 + 2);
    }

    #[test]
    fn tools_required_follows_choices() {
        // 默认（只 squashfs + 引导两项）不需要任何外部工具
        assert!(tools_required(&ImageFormats::default()).is_empty());
        assert!(tools_probe_cmd(&ImageFormats::default(), "/ib").is_none());

        let f = ImageFormats { vdi_images: true, ..Default::default() };
        let n = tools_required(&f);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].label, "qemu-img");
        assert!(n[0].install.contains("qemu-utils"));

        let f2 = ImageFormats { iso_images: true, qcow2_images: true, ..Default::default() };
        let n2 = tools_required(&f2);
        assert_eq!(n2.len(), 2);
        assert!(n2.iter().any(|x| x.candidates.contains(&"xorrisofs")), "候选与 IB prereq.mk 的 SetupHostCommand 一致");
    }

    /// 探测命令必须把 IB 的 host/bin 挂进 PATH（mkisofs/mcopy 常由包自带，
    /// 只探系统 PATH 会误杀）。
    /// 底盘表的字段名必须都在 `FORMATS` 里（防「前端叫 ext4、表里写错一个字母」的漂移），
    /// 并且 `targz` **既不在底盘也不在派生**：它是 `tar | gzip`，没有块设备文件（不是底盘），
    /// 但单独勾它合法（loongarch64 官方就有 `…-targz-rootfs.tar.gz`），不能被这条规则拦。
    #[test]
    fn rootfs_base_and_derived_tables_are_inside_formats_and_exclude_targz() {
        for field in ROOTFS_BASE_FIELDS.into_iter().chain(DERIVED_FIELDS) {
            assert!(FORMATS.iter().any(|f| f.field == field), "{field} 得先在 FORMATS 里");
        }
        assert!(!ROOTFS_BASE_FIELDS.contains(&"target_rootfs_targz"));
        assert!(!DERIVED_FIELDS.contains(&"target_rootfs_targz"), "targz 不算底盘也不算派生，单独勾合法");
        // 两表不得重叠：一个字段既当底盘又当派生会让 needs_rootfs_base 永远真
        for b in ROOTFS_BASE_FIELDS {
            assert!(!DERIVED_FIELDS.contains(&b), "{b} 不该同时出现在两张表里");
        }
        // 格式组里除了这两张表的七个，只剩 targz（十个开关里引导组占两个）
        let listed = ROOTFS_BASE_FIELDS.len() + DERIVED_FIELDS.len() + 1;
        assert_eq!(FORMATS.iter().filter(|f| f.group == Group::Rootfs).count(), listed);
    }

    /// 判定矩阵（2026-12-04 线上那次就是第一行）：
    /// 「勾了派生格式 / 本机型真门控的引导，但 squashfs 与 ext4 都没勾」= 必然零产物，必须判真。
    #[test]
    fn needs_rootfs_base_matrix() {
        // 现场复刻：x86 只勾 grub_efi + vmdk（partsize 与本规则无关）
        let broken = ImageFormats {
            grub_images: false,
            target_rootfs_squashfs: false,
            vmdk_images: true,
            ..Default::default()
        };
        assert!(needs_rootfs_base(&broken, "x86"), "本次线上组合必须判真");
        // 补上 ext4 底盘 → 放行（这是给用户的修法）
        let fixed = ImageFormats { target_rootfs_ext4fs: true, ..broken.clone() };
        assert!(!needs_rootfs_base(&fixed, "x86"), "有底盘就该放行");
        // squashfs 当底盘也算（qcow2 走 squashfs 那条路）
        let sq = ImageFormats { grub_images: false, qcow2_images: true, target_rootfs_ext4fs: false, ..Default::default() };
        assert!(!needs_rootfs_base(&sq, "x86"), "squashfs 也是底盘");

        // 派生那一路不按机型放宽：路由器上 ISO / 虚拟盘本来就不产文件，拦下不误伤
        assert!(needs_rootfs_base(&ImageFormats { grub_images: false, grub_efi_images: false, target_rootfs_squashfs: false, iso_images: true, ..Default::default() }, "ath79"));
        assert!(needs_rootfs_base(&ImageFormats { grub_images: false, grub_efi_images: false, target_rootfs_squashfs: false, vdi_images: true, ..Default::default() }, "armsr"));

        // 引导那一路只数真门控的开关：armsr / 路由器上两个引导开关是空操作，不单独触发
        let router_boot_only = ImageFormats { target_rootfs_squashfs: false, target_rootfs_targz: true, ..Default::default() };
        assert!(!needs_rootfs_base(&router_boot_only, "ath79"), "ath79 只勾 targz + 空操作引导：不该被这条规则拦（交给产物闸兜）");
        assert!(!needs_rootfs_base(&router_boot_only, "armsr"), "armsr 的 combined-efi 是无条件的，引导开关不门控");
        // x86 / loongarch64：引导开关真门控，两档底盘都没勾时同样判真
        assert!(needs_rootfs_base(&router_boot_only, "x86"), "x86 上 EFI/BIOS 真门控 combined/ISO/虚拟盘");
        assert!(needs_rootfs_base(&router_boot_only, "loongarch64"), "loongarch64 的整盘只有 EFI 那条路");

        // 默认选择（squashfs 底盘）永远不触发
        assert!(!needs_rootfs_base(&ImageFormats::default(), "x86"));
        assert!(!needs_rootfs_base(&ImageFormats::default(), "ath79"));
    }

    #[test]
    fn tools_probe_cmd_mirrors_make_path() {
        let f = ImageFormats { iso_images: true, vhdx_images: true, ..Default::default() };
        let cmd = tools_probe_cmd(&f, "/opt/ib/x86-64").unwrap();
        assert!(cmd.contains("PATH='/opt/ib/x86-64/staging_dir/host/bin':$PATH"), "{cmd}");
        assert!(cmd.contains("for t in mkisofs genisoimage xorrisofs"), "{cmd}");
        assert!(cmd.contains("for t in qemu-img"), "{cmd}");
        assert!(cmd.contains("MISS mkisofs") && cmd.contains("MISS qemu-img"));
        // 带空格的路径也要安全（sh_quote）
        let cmd2 = tools_probe_cmd(&f, "/opt/my ib/x").unwrap();
        assert!(cmd2.contains("'/opt/my ib/x/staging_dir/host/bin'"), "{cmd2}");
    }
}
