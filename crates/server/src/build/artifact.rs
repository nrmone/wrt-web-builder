//! 产物阶段：在构建机上找到本次真正做出的文件 → 与**官方 `images[]` 对齐** → 算 sha256 → 回传到本工具 → 入库。
//!
//! 三个关键决定（都有实测依据，见 `内部设计记录 04` §4.3 与 `内部决策记录 05`）：
//!
//! 1. **用 `make image BIN_DIR=<build_dir>/out` 把产物隔离开**。
//!    ImageBuilder 的 Makefile 明确支持这个变量（`make help` 第 52 行）。
//!    不隔离的话产物落在 `<IB>/bin/targets/...`，而 `<IB>` 是按 (版本,target,subtarget) 复用的缓存 ——
//!    上一轮的旧固件会躺在同一个目录里，"文件存在"就不再等于"这次构建成功了"，
//!    用户会把上一次的固件当成新的刷进去。隔离后清理也简单：删掉 `<build_dir>` 就干净了。
//! 2. **产物放开的边界**（第 7 步「镜像格式」之后修订）：
//!    官方 `images[]` 对得上的名字 → 正常可下载；
//!    官方没有、但扩展名属于镜像类白名单（`.img/.iso/.qcow2/...`）的文件 → **也可下载**，
//!    入库带 `note=not_in_official_list`，前端必须标注"官方清单没有此文件，本次按你选的格式生成"。
//!    这样放开是安全的：`BIN_DIR` 是本次构建独占的全新目录，里面的文件必然出自本次 make；
//!    中间产物（`bom.cdx.json`、`.buildinfo`、`sha256sums`）不在白名单，继续不开放。
//!    反过来，官方有、这次因为用户把对应格式关掉而没产出的条目 → `note=disabled_by_choice`，
//!    不再和"真失败（ib_does_not_produce）"混在一句"未产出"里，也不去抓官方原件
//!    （用户明确不要这个格式，抓个官方原件回来只会添乱）。
//! 3. **sha256 自己在构建机上算，不和官方的比**。
//!    我们加了包、改了配置，固件内容必然和官方不同，官方那个 sha256 只用来核对"下载/回传有没有坏"，
//!    拿它当校验依据会把每一次正常构建都判成失败。

use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::params;
use serde_json::{json, Value};

use crate::build::{Level, Progress};
use crate::build::imagefmt;
use crate::config::Config;
use crate::db::Db;
use crate::error::ApiError;
use crate::meta::http::Http;
use crate::runner::{human_bytes, Runner, TransferProgress};
use crate::spec::{sh_quote, ImageFormats};

/// 官方 images[] 里的一项。
#[derive(Debug, Clone)]
pub struct OfficialImage {
    pub name: String,
    /// 官方 `type`：`sysupgrade` / `kernel` / `factory` …
    pub itype: String,
    pub filesystem: String,
    /// 官方发布时的 sha256，仅用于"和官方原件是否一致"的展示，**不作为构建校验依据**
    pub official_sha256: String,
}

/// 本次 BIN_DIR 里的一个实际文件。
#[derive(Debug, Clone)]
pub struct Produced {
    pub name: String,
    pub size: u64,
}

/// 一条要写进 `artifacts` 表的记录。
#[derive(Debug, Clone)]
pub struct Row {
    pub name: String,
    pub kind: String,
    pub filesystem: String,
    pub size: Option<u64>,
    pub sha256: String,
    /// 1 = 可在 `/api/builds/{id}/artifacts/{name}` 下载
    pub present: bool,
    /// 构建机上的绝对路径（回传前的位置，排查用）
    pub path: String,
    /// `build` = 本次 ImageBuilder 做的；`official` = 官方原件（本机没做，只做了校验）
    pub origin: String,
    /// origin=official 时的下载地址（相对 IWRT_DOWNLOAD_BASE），入库便于排查
    pub url: String,
    /// 机器可读的补充标记（进 `artifacts.note`，前端按它出文案，不按中文匹配）：
    /// - `not_in_official_list`：官方清单没有、按用户所选格式生成的镜像类文件（可下载）
    /// - `disabled_by_choice`：官方清单有、但用户把对应格式开关关掉所以没生成（不可下载）
    /// - 空串：正常条目
    pub note: String,
}

/// 官方有、但因为用户把对应格式关掉而没产出：责任开关 + 这道门所在门链的实际状态。
///
/// `symbol` 是 [`responsible_symbol`] 归因到的**第一责任开关**（历史数据与前端按它出简短点名）；
/// `chain` 是 [`gate_chain`] 列出的完整门链 —— 只点名一个开关会出现
/// 「你勾的是 VMDK，看到的却是 EXT4FS」的误导（2026-12-04 线上现场），门链把每一道门的
/// 本次状态一次说全。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disabled {
    pub name: String,
    pub symbol: &'static str,
    /// 门链：`(&'static str 符号, bool 本次是否勾)`，按「根文件系统底盘 → 格式开关 → 引导二级门」排
    pub chain: Vec<(&'static str, bool)>,
}

/// 对齐结果。
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub rows: Vec<Row>,
    /// 官方有、这次没做出来的文件名（`ib_does_not_produce` 告警用）
    pub missing: Vec<String>,
    /// 官方有、但因为用户把对应格式关掉而没产出 —— 不抓官方原件、不算失败，
    /// 前端标"按你的选择未生成"
    pub disabled: Vec<Disabled>,
    /// 做出来了但官方列表里没有的文件（只记日志，不开放下载）
    pub extra: Vec<String>,
    /// extra 里按镜像类扩展名放开下载的那些（note=not_in_official_list）
    pub extra_published: Vec<String>,
    /// 官方列的是未压缩名（`.qcow2` 等），本次 make 落盘的是同名 `.gz` 变体：
    /// （官方名, 实际名）。不算缺产，官方名那行的 note=`compressed_variant`。
    pub compressed: Vec<(String, String)>,
    /// 包清单文件（`<前缀>-<profile>.manifest`），manifest 校验与"装了哪些包"的展示都靠它
    pub manifest: Option<String>,
}

impl Plan {
    /// 可下载的固件文件（不含 manifest）——**只数「与官方清单对齐、且真落盘」的行**。
    ///
    /// 2026-12-04 之前这里只判 `present && kind != manifest`，于是 `kernel.bin` 这种
    /// 官方清单外的文件（走 `not_in_official_list` 放行分支）就能把
    /// 「一台没有任何能刷固件」的构建洗成 `succeeded`（现场 b20261204-102121-a8717d）。
    /// 收紧后这类构建走 `artifact_missing`，报错点名根因。
    /// 注意调用时机：产物闸（`pipeline` 产物步）跑在「官方原件补产」（`fetch_official`，§8.4）**之前**，
    /// 所以补产行（`origin=official`）从来救不了这道闸 —— 这是刻意的：那份原件不含本次的任何包与配置，
    /// 证明不了「本次构建产出了固件」（内部决策记录 05 决定 2）。只列这类条目的机型（ath79 那批只列
    /// `…-initramfs-kernel.bin` 的）因此会判 `artifact_missing`，报错按「ImageBuilder 根本不产这些」说破。
    pub fn firmware(&self) -> Vec<&Row> {
        self.rows
            .iter()
            .filter(|r| r.present && r.kind != "manifest" && r.note.is_empty())
            .collect()
    }
}

pub fn parse_images(images_json: &str) -> Vec<OfficialImage> {
    let v: Value = serde_json::from_str(images_json).unwrap_or_else(|_| json!([]));
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|im| {
                    let name = im.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    if name.is_empty() {
                        return None;
                    }
                    Some(OfficialImage {
                        itype: im.get("type").and_then(Value::as_str).unwrap_or("").to_string(),
                        filesystem: im.get("filesystem").and_then(Value::as_str).unwrap_or("").to_string(),
                        official_sha256: im.get("sha256").and_then(Value::as_str).unwrap_or("").to_string(),
                        name,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 官方 `type` → 我们表里的 `kind`。未知 type 归 `other`，但**不会**因此丢失（name 仍用于对齐）。
pub fn kind_of(itype: &str) -> &'static str {
    match itype {
        "sysupgrade" => "sysupgrade",
        "factory" => "factory",
        "kernel" => "kernel",
        _ => "other",
    }
}

/// 镜像类扩展名：BIN_DIR 里对不上官方清单、但属于这些扩展名的文件也放开下载
/// （见模块头决定 2）。中间产物（`bom.cdx.json`、`.buildinfo`、`sha256sums`）
/// 不在白名单，继续不开放；`.manifest` 走单独分支（核对包列表的凭据）。
/// 后四个是**压缩虚拟盘**：官方清单写的是未压缩名（armsr 25.12.2 官方列 `ext4-combined-efi.qcow2`），
/// 但 IB 对 ext4 底盘的虚拟盘总是 gzip 之后才落进 BIN_DIR（真机实测只有 `.qcow2.gz`/`.vmdk.gz`，
/// 未压缩原名不存在）。缺了这四行，用户会同时看到「qcow2 没产出」和「多了个来路不明的 .gz」。
pub const IMAGE_EXTS: [&str; 15] = [
    ".img", ".img.gz", ".img.xz", ".bin", ".iso", ".qcow2", ".vdi", ".vmdk", ".vhdx", ".tar.gz", ".cpio.gz",
    ".qcow2.gz", ".vdi.gz", ".vmdk.gz", ".vhdx.gz",
];

/// 虚拟盘原始扩展名 → IB 实际落盘的压缩名。用于把「官方要 .qcow2、本次产出 .qcow2.gz」
/// 这一对连起来（见 align 里的互认分支）。
pub const COMPRESSED_VARIANTS: [(&str, &str); 4] = [
    (".qcow2", ".qcow2.gz"),
    (".vdi", ".vdi.gz"),
    (".vmdk", ".vmdk.gz"),
    (".vhdx", ".vhdx.gz"),
];

/// 官方条目缺产时，找它的压缩变体。返回 BIN_DIR 里实际存在的那个名字。
pub fn compressed_variant_of<'a>(off_name: &str, produced_names: &[&'a str]) -> Option<&'a str> {
    let actual = COMPRESSED_VARIANTS
        .iter()
        .find_map(|(raw, gz)| off_name.strip_suffix(raw).map(|stem| format!("{stem}{gz}")))?;
    produced_names.iter().find(|n| **n == actual.as_str()).copied()
}

pub fn is_image_like(name: &str) -> bool {
    IMAGE_EXTS.iter().any(|e| name.ends_with(e))
}

/// 官方条目没产出时，判断是不是「某个格式开关被用户关掉」导致的必然结果。
/// 判断依据是实测的官方 `images[]` 字段（armsr/x86 的真实条目）：
/// `filesystem` 段（squashfs/ext4/targz）、文件名后缀（.iso/.qcow2/…）、
/// 以及 x86 的二级门（`IMAGES-$(CONFIG_GRUB_IMAGES)` / `…GRUB_EFI…`，条目里以
/// `combined` / `combined-efi` 命名）。匹配上就不再走 `ib_does_not_produce`，
/// 也不去抓官方原件 —— 用户明确不要这个格式，抓回来只会添乱。
/// 映射刻意保守：认不出的一律按原路（真失败）处理。
pub fn responsible_symbol(off: &OfficialImage, fmts: &ImageFormats) -> Option<&'static str> {
    let name = off.name.as_str();
    match off.filesystem.as_str() {
        "squashfs" if !imagefmt::flag(fmts, "target_rootfs_squashfs") => return Some("CONFIG_TARGET_ROOTFS_SQUASHFS"),
        "ext4" if !imagefmt::flag(fmts, "target_rootfs_ext4fs") => return Some("CONFIG_TARGET_ROOTFS_EXT4FS"),
        "targz" if !imagefmt::flag(fmts, "target_rootfs_targz") => return Some("CONFIG_TARGET_ROOTFS_TARGZ"),
        _ => {}
    }
    if name.ends_with("-rootfs.tar.gz") && !imagefmt::flag(fmts, "target_rootfs_targz") {
        return Some("CONFIG_TARGET_ROOTFS_TARGZ");
    }
    for (ext, field, sym) in [
        (".qcow2", "qcow2_images", "CONFIG_QCOW2_IMAGES"),
        (".vdi", "vdi_images", "CONFIG_VDI_IMAGES"),
        (".vmdk", "vmdk_images", "CONFIG_VMDK_IMAGES"),
        (".vhdx", "vhdx_images", "CONFIG_VHDX_IMAGES"),
    ] {
        if name.ends_with(ext) && !imagefmt::flag(fmts, field) {
            return Some(sym);
        }
    }
    if name.ends_with(".iso") && !imagefmt::flag(fmts, "iso_images") {
        return Some("CONFIG_ISO_IMAGES");
    }
    // 引导二级门（`IMAGES-$(CONFIG_GRUB_IMAGES)` / `…GRUB_EFI…`，条目里以 `combined` /
    // `combined-efi` 命名）：x86 两个都用、loongarch64 只用 EFI（loongarch64/image/Makefile:83,86）。
    // **armsr 是假门控**：它的 `combined-efi.img(.gz)` 走 `IMAGES-y` 无条件（armsr/image/Makefile:74-77），
    // 所以引导开关怎么关它都照常产出 → 根本走不到这个分支（不会误标 `disabled_by_choice`）。
    // 若这条映射在别的机型上偏保守（其实还产），后果只是条目被标成「按选择未生成」，
    // 文件本身照常作为额外产物出现 —— 不会吞文件。开关在各机型上的作用表见 `imagefmt::boot_effect`。
    let efi = name.contains("combined-efi") || name.ends_with("image-efi.iso");
    if efi && !imagefmt::flag(fmts, "grub_efi_images") {
        return Some("CONFIG_GRUB_EFI_IMAGES");
    }
    if !efi && (name.contains("combined") || name.ends_with("image.iso")) && !imagefmt::flag(fmts, "grub_images") {
        return Some("CONFIG_GRUB_IMAGES");
    }
    None
}

/// 一个官方条目在生产线上要过的**全部门**，按「根文件系统底盘 → 格式开关 → 引导二级门」排，
/// 每道门带本次的实际状态（勾 / 没勾）。
///
/// 归因优先级不动（内部决策记录 05 锁过：先 `filesystem` 段 → 再文件名后缀 → 最后 x86 二级门），
/// 这个函数只负责把话说全：`ext4-combined-efi.vmdk` 只点名「`CONFIG_TARGET_ROOTFS_EXT4FS` 没勾」，
/// 用户勾的却是 VMDK → 以为选择被忽略了。门链会说清「EXT4FS 没勾 / VMDK_IMAGES 勾了 / GRUB_EFI_IMAGES 勾了」。
/// 认不出的段就跳过（与 [`responsible_symbol`] 同样的保守策略），不会凭空造门。
pub fn gate_chain(off: &OfficialImage, fmts: &ImageFormats) -> Vec<(&'static str, bool)> {
    let name = off.name.as_str();
    let mut v: Vec<(&'static str, bool)> = Vec::new();
    // ① 根文件系统底盘 / 归档（filesystem 段）
    let (fs_sym, field) = match off.filesystem.as_str() {
        "squashfs" => ("CONFIG_TARGET_ROOTFS_SQUASHFS", "target_rootfs_squashfs"),
        "ext4" => ("CONFIG_TARGET_ROOTFS_EXT4FS", "target_rootfs_ext4fs"),
        "targz" => ("CONFIG_TARGET_ROOTFS_TARGZ", "target_rootfs_targz"),
        _ => ("", ""),
    };
    if !fs_sym.is_empty() {
        v.push((fs_sym, imagefmt::flag(fmts, field)));
    }
    // ② 虚拟盘 / ISO 这类派生格式自己的开关（后缀认，与 responsible_symbol 同一套映射）
    for (ext, field, sym) in [
        (".qcow2", "qcow2_images", "CONFIG_QCOW2_IMAGES"),
        (".vdi", "vdi_images", "CONFIG_VDI_IMAGES"),
        (".vmdk", "vmdk_images", "CONFIG_VMDK_IMAGES"),
        (".vhdx", "vhdx_images", "CONFIG_VHDX_IMAGES"),
    ] {
        if name.ends_with(ext) {
            v.push((sym, imagefmt::flag(fmts, field)));
            break;
        }
    }
    if name.ends_with(".iso") {
        v.push(("CONFIG_ISO_IMAGES", imagefmt::flag(fmts, "iso_images")));
    }
    // ③ 引导二级门（x86 / loongarch64 的 `IMAGES-$(CONFIG_GRUB_*)`；armsr 是假门控走不到这）
    let efi = name.contains("combined-efi") || name.ends_with("image-efi.iso");
    if efi {
        v.push(("CONFIG_GRUB_EFI_IMAGES", imagefmt::flag(fmts, "grub_efi_images")));
    } else if name.contains("combined") || name.ends_with("image.iso") {
        v.push(("CONFIG_GRUB_IMAGES", imagefmt::flag(fmts, "grub_images")));
    }
    v
}

/// 把"官方期望"和"实际产出"对齐。
///
/// 规则见模块头决定 2：官方条目精确匹配 → 可下载；对不上但是镜像类扩展名 → 也可下载（带 note）；
/// 官方条目缺产且对应开关被用户关掉 → `disabled`（带 note，不可下载、不抓官方原件）；
/// `*.manifest` 单独归 `kind=manifest`（官方发布时会剥掉 manifest，但 ImageBuilder 会生成，
/// 是我们验证包是否真装进去的唯一凭据）。
pub fn align(official: &[OfficialImage], produced: &[Produced], out_dir: &str, fmts: &ImageFormats) -> Plan {
    let mut plan = Plan::default();
    let mut seen: Vec<&str> = produced.iter().map(|p| p.name.as_str()).collect();

    for off in official {
        match produced.iter().find(|p| p.name == off.name) {
            Some(p) => {
                plan.rows.push(Row {
                    name: off.name.clone(),
                    kind: kind_of(&off.itype).to_string(),
                    filesystem: off.filesystem.clone(),
                    size: Some(p.size),
                    sha256: String::new(),
                    present: true,
                    path: format!("{out_dir}/{}", off.name),
                    origin: "build".into(),
                    url: String::new(),
                    note: String::new(),
                });
                if let Some(pos) = seen.iter().position(|n| *n == off.name.as_str()) {
                    seen.swap_remove(pos);
                }
            }
            None => match responsible_symbol(off, fmts) {
                Some(sym) => {
                    plan.disabled.push(Disabled { name: off.name.clone(), symbol: sym, chain: gate_chain(off, fmts) });
                    // seed 行的 note 由这条 upsert 更新上来：present 保持 0，
                    // 前端据此标「按你的选择未生成」，而不是「IB 没产出」。
                    plan.rows.push(Row {
                        name: off.name.clone(),
                        kind: kind_of(&off.itype).to_string(),
                        filesystem: off.filesystem.clone(),
                        size: None,
                        sha256: String::new(),
                        present: false,
                        path: format!("{out_dir}/{}", off.name),
                        origin: "build".into(),
                        url: String::new(),
                        note: "disabled_by_choice".into(),
                    });
                }
                None => {
                    // 名字互认：官方要 `.qcow2`，本次落盘的是同名 `.qcow2.gz`（armsr 真机实测）。
                    // 不互认的话会同时出现「官方 qcow2 没产出（ib_does_not_produce）」和
                    // 「多了个来路不明的 .gz」，两条都是误导。
                    match compressed_variant_of(&off.name, &seen) {
                        Some(gz) => {
                            plan.compressed.push((off.name.clone(), gz.to_string()));
                            plan.rows.push(Row {
                                name: off.name.clone(),
                                kind: kind_of(&off.itype).to_string(),
                                filesystem: off.filesystem.clone(),
                                size: None,
                                sha256: String::new(),
                                present: false,
                                path: format!("{out_dir}/{gz}"),
                                origin: "build".into(),
                                url: String::new(),
                                note: "compressed_variant".into(),
                            });
                        }
                        None => plan.missing.push(off.name.clone()),
                    }
                }
            },
        }
    }
    for extra in seen {
        if extra.ends_with(".manifest") {
            plan.manifest = Some(extra.to_string());
            plan.rows.push(Row {
                name: extra.to_string(),
                kind: "manifest".to_string(),
                filesystem: String::new(),
                size: produced.iter().find(|p| p.name == extra).map(|p| p.size),
                sha256: String::new(),
                present: true, // 文本清单，给用户核对包列表用，不涉及"刷哪个"
                path: format!("{out_dir}/{extra}"),
                origin: "build".into(),
                url: String::new(),
                note: String::new(),
            });
        } else {
            // 对不上官方列表。镜像类扩展名放开下载（BIN_DIR 是本次独占的新目录，
            // 里面的文件必然出自本次 make）；中间产物继续不开放。
            plan.extra.push(extra.to_string());
            let open = is_image_like(extra);
            if open {
                plan.extra_published.push(extra.to_string());
            }
            plan.rows.push(Row {
                name: extra.to_string(),
                kind: "other".to_string(),
                filesystem: String::new(),
                size: produced.iter().find(|p| p.name == extra).map(|p| p.size),
                sha256: String::new(),
                present: open,
                path: format!("{out_dir}/{extra}"),
                origin: "build".into(),
                url: String::new(),
                note: if open { "not_in_official_list".into() } else { String::new() },
            });
        }
    }
    plan
}

pub async fn out_dir_exists(runner: &dyn Runner, dir: &str) -> Result<bool, ArtifactError> {
    Ok(runner.remote_exists(dir).await?)
}

/// 列出 BIN_DIR 里的普通文件（名字 + 字节数）。
pub async fn list_dir(runner: &dyn Runner, dir: &str) -> Result<Vec<Produced>, ArtifactError> {
    // -printf '%s\t%p\0'：用 NUL 分隔，文件名里有空格也不会拆错
    let cmd = format!(
        "find {} -maxdepth 1 -type f -printf '%s\\t%p\\0' 2>/dev/null",
        sh_quote(dir)
    );
    let out = runner.exec(&cmd).await.map_err(|e| ArtifactError::List {
        dir: dir.to_string(),
        detail: e.to_string(),
    })?;
    if !out.ok() {
        return Err(ArtifactError::List {
            dir: dir.to_string(),
            detail: format!("退出码 {}：{}", out.code, out.first_problem_line()),
        });
    }
    let mut files = Vec::new();
    for item in out.stdout.split('\0').filter(|s| !s.trim().is_empty()) {
        let Some((size, path)) = item.split_once('\t') else { continue };
        let name = path.trim().rsplit('/').next().unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }
        files.push(Produced { name, size: size.trim().parse().unwrap_or(0) });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

/// 在构建机上算 sha256（大文件不回传前算，省一次往返）。
pub async fn sha256(runner: &dyn Runner, path: &str) -> Result<String, ArtifactError> {
    let out = runner
        .exec(&format!("sha256sum {}", sh_quote(path)))
        .await
        .map_err(|e| ArtifactError::Sha {
            file: path.to_string(),
            detail: e.to_string(),
        })?;
    if !out.ok() {
        return Err(ArtifactError::Sha {
            file: path.to_string(),
            detail: format!("退出码 {}：{}", out.code, out.first_problem_line()),
        });
    }
    let sha = out.stdout.split_whitespace().next().unwrap_or("").to_string();
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ArtifactError::Sha {
            file: path.to_string(),
            detail: format!("sha256sum 输出不像哈希：{}", out.stdout.trim()),
        });
    }
    Ok(sha)
}

/// 产物名的白名单校验（下载接口拼路径之前必过）。
///
/// 名字全部来自我们自己写的 `artifacts.name`，但 URL 是用户填的：
/// 放过 `..%2f` 就等于把 `data/builds/../..` 开放出去读了。
pub fn base_name_safe(name: &str) -> Option<&str> {
    let n = name.trim();
    if n.is_empty()
        || n.len() > 200
        || n == ".."
        || n.starts_with('.')
        || n.contains('/')
        || n.contains('\'')
        || !n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return None;
    }
    Some(n)
}

pub fn local_dir(cfg: &Config, build_id: &str) -> PathBuf {
    cfg.data_dir.join("builds").join(build_id)
}

pub fn local_path(cfg: &Config, build_id: &str, name: &str) -> PathBuf {
    local_dir(cfg, build_id).join(name)
}

/// 把 present 的产物拉到本地 `data/builds/<id>/`，每个文件一条进度（MB / 百分比）。
///
/// 已存在且 sha256 对得上的文件跳过：SSE 断线后重新发起同一构建（或者人工重试回传）
/// 不该把几十 MB 再拉一遍。
pub async fn fetch(
    cfg: &Config,
    runner: &dyn Runner,
    build_id: &str,
    rows: &mut [Row],
    // Arc 而不是 &dyn：进度要边下边推，得把 sink 交给一个并发任务（tokio::spawn 要求 'static）
    sink: &Arc<dyn Progress>,
) -> Result<(), ArtifactError> {
    let dir = local_dir(cfg, build_id);
    std::fs::create_dir_all(&dir).map_err(|e| ArtifactError::LocalIo {
        path: dir.display().to_string(),
        detail: e.to_string(),
    })?;
    for row in rows.iter_mut().filter(|r| r.present) {
        let dst = local_path(cfg, build_id, &row.name);
        if dst.exists() && !row.sha256.is_empty() {
            if let Ok(local) = tokio::fs::read(&dst).await {
                if sha256_hex(&local) == row.sha256 {
                    sink.line(Level::Info, &format!("{} 已在本地且 sha256 一致，跳过回传", row.name));
                    continue;
                }
            }
        }
        sink.line(Level::Info, &format!("回传 {}（{}）", row.name, human_bytes(row.size.unwrap_or(0))));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TransferProgress>();
        let what = format!("回传 {}", row.name);
        let pump_sink = sink.clone();
        let pump = tokio::spawn(async move {
            while let Some(p) = rx.recv().await {
                pump_sink.progress(p.done, p.total, p.bytes_per_sec, &what);
            }
        });
        let r = runner.download(&row.path, &dst, Some(&tx)).await;
        drop(tx);
        let _ = pump.await;
        r.map_err(|e| ArtifactError::Fetch {
            file: row.name.clone(),
            reason: e.to_string(),
        })?;
        // 回传后本地再算一次：SFTP 中间出任何岔子（截断、改名、覆盖）都必须在这里发现，
        // 而不是等用户下载完 sha256sum -c 才发现
        let local = tokio::fs::read(&dst).await.map_err(|e| ArtifactError::LocalIo {
            path: dst.display().to_string(),
            detail: e.to_string(),
        })?;
        let got = sha256_hex(&local);
        if !row.sha256.is_empty() && got != row.sha256 {
            return Err(ArtifactError::Fetch {
                file: row.name.clone(),
                reason: format!("回传后本地 sha256 与产物记录不一致（记录 {expected}，本地 {got}）", expected = row.sha256),
            });
        }
        row.sha256 = got;
        row.size = Some(local.len() as u64);
    }
    Ok(())
}

/// 官方列了、ImageBuilder 没做出来的镜像：抓官方原件当补充产物的候选。
#[derive(Debug, Clone)]
pub struct OfficialRef {
    pub name: String,
    pub kind: &'static str,
    pub filesystem: String,
    /// 相对 `IWRT_DOWNLOAD_BASE` 的路径（交给 [`Http`] 拼，不要把域名写死在这里）
    pub path: String,
    /// 官方 sha256；**没有它就不该抓** —— 无法证明拿到的文件没坏
    pub sha256: String,
}

/// 官方发布目录：`releases/<版本>/targets/<target>/<subtarget>`。
/// snapshots 不在 `releases/` 下（实测 `releases/snapshots/...` 404），规则和 `meta::versions` 一致。
pub fn release_dir(version: &str, target: &str, subtarget: &str) -> String {
    let root = if version == "snapshots" { "snapshots".to_string() } else { format!("releases/{version}") };
    format!("{root}/targets/{target}/{subtarget}")
}

/// 从"没产出的名字"里挑出**有官方 sha256** 的（对齐结果里的 missing），生成抓取候选。
pub fn official_references(official: &[OfficialImage], missing: &[String], dir: &str) -> Vec<OfficialRef> {
    missing
        .iter()
        .filter_map(|m| official.iter().find(|o| &o.name == m))
        .filter(|o| o.official_sha256.len() == 64)
        .map(|o| OfficialRef {
            name: o.name.clone(),
            kind: kind_of(&o.itype),
            filesystem: o.filesystem.clone(),
            path: format!("{dir}/{}", o.name),
            sha256: o.official_sha256.clone(),
        })
        .collect()
}

/// 抓官方原件入库为补充产物（`origin='official'`）。
///
/// 两条刻意的设计：
///
/// 1. **失败不报错、不把构建判失败**。本次固件已经做好了，救砖用的官方文件抓不到只是少一个附件，
///    返回的行 present=0，下载接口自然给 409，日志里能看到原因。
/// 2. **sha256 与官方不一致就丢弃**。官方值在这里是"文件没坏"的唯一凭据；
///    存一个半坏的固件比不给更糟 —— 用户刷进去变砖，查不到任何异常。
pub async fn fetch_official(
    cfg: &Config,
    http: &Http,
    build_id: &str,
    refs: &[OfficialRef],
    sink: &(dyn Progress + Send + Sync),
) -> Vec<Row> {
    let mut rows = Vec::new();
    let dir = local_dir(cfg, build_id);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        sink.line(Level::Warn, &format!("官方原件放不进 {}：{e}", dir.display()));
        return rows;
    }
    for rf in refs {
        let dst = local_path(cfg, build_id, &rf.name);
        let mut row = Row {
            name: rf.name.clone(),
            kind: rf.kind.to_string(),
            filesystem: rf.filesystem.clone(),
            size: None,
            sha256: String::new(),
            present: false,
            path: String::new(),
            origin: "official".into(),
            url: http.url(&rf.path),
            note: String::new(),
        };
        // 本地已有且哈希对得上就复用（SSE 断线重连、人工重试回传不该重下 8 MB）
        if let Ok(bytes) = std::fs::read(&dst) {
            if sha256_hex(&bytes) == rf.sha256 {
                sink.line(Level::Info, &format!("{}：官方原件已在本地，sha256 一致", rf.name));
                row.size = Some(bytes.len() as u64);
                row.sha256 = rf.sha256.clone();
                row.present = true;
                rows.push(row);
                continue;
            }
        }
        sink.line(Level::Info, &format!("{}：ImageBuilder 不产出，改抓官方原件 {}", rf.name, http.url(&rf.path)));
        match http.bytes(&rf.path).await {
            Ok(b) => {
                let got = sha256_hex(&b);
                if got != rf.sha256 {
                    sink.line(
                        Level::Warn,
                        &format!("{}：官方原件 sha256 与官方记录不一致（官方 {}…，实际 {got}…），已丢弃", rf.name, &rf.sha256[..12]),
                    );
                    let _ = std::fs::remove_file(&dst);
                } else if let Err(e) = std::fs::write(&dst, &b) {
                    sink.line(Level::Warn, &format!("{}：官方原件写不进 {}：{e}", rf.name, dst.display()));
                } else {
                    sink.progress(b.len() as u64, Some(b.len() as u64), 0, &format!("官方原件 {}", rf.name));
                    sink.line(
                        Level::Info,
                        &format!("{}：官方原件 {} 抓取完成，sha256 与官方一致（注意：里面没有本次加的包和配置）", rf.name, human_bytes(b.len() as u64)),
                    );
                    row.size = Some(b.len() as u64);
                    row.sha256 = got;
                    row.present = true;
                }
            }
            Err(e) => sink.line(Level::Warn, &format!("{}：抓官方原件失败：{e}", rf.name)),
        }
        rows.push(row);
    }
    rows
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut s = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// 构建一开始就按官方列表建行（`present=0`）。
/// 这样"构建失败"时用户也能看到"官方应该有哪两个文件"，而不是一个空列表。
pub async fn seed(db: &Db, build_id: &str, official: &[OfficialImage], out_dir: &str) -> Result<(), ApiError> {
    let g = db.lock().await;
    for off in official {
        g.execute(
            "INSERT OR IGNORE INTO artifacts (build_id, name, kind, filesystem, size, sha256, path, present, origin)
             VALUES (?1,?2,?3,?4,NULL,'',?5,0,'build')",
            params![build_id, off.name, kind_of(&off.itype), off.filesystem, format!("{out_dir}/{}", off.name)],
        )
        .map_err(|e| ApiError::internal(format!("写入产物清单失败：{e}")))?;
    }
    Ok(())
}

/// 把对齐后的结果写回库（存在则更新，不存在则插入）。
pub async fn record(db: &Db, build_id: &str, rows: &[Row]) -> Result<(), ApiError> {
    let g = db.lock().await;
    for r in rows {
        g.execute(
            "INSERT INTO artifacts (build_id, name, kind, filesystem, size, sha256, path, present, origin, url, note)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(build_id, name) DO UPDATE SET
               kind=excluded.kind, filesystem=excluded.filesystem, size=excluded.size,
               sha256=excluded.sha256, path=excluded.path, present=excluded.present,
               origin=excluded.origin, url=excluded.url, note=excluded.note",
            params![build_id, r.name, r.kind, r.filesystem, r.size.map(|s| s as i64), r.sha256, r.path,
                    r.present as i64, r.origin, r.url, r.note],
        )
        .map_err(|e| ApiError::internal(format!("写入产物记录失败：{e}")))?;
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error("产物目录读不了：{dir}：{detail}")]
    List { dir: String, detail: String },
    #[error("算 sha256 失败：{file}：{detail}")]
    Sha { file: String, detail: String },
    #[error("回传失败：{file}：{reason}")]
    Fetch { file: String, reason: String },
    #[error("本地产物目录写不了：{path}：{detail}")]
    LocalIo { path: String, detail: String },
    #[error(transparent)]
    Runner(#[from] crate::runner::RunError),
}

/// 产物清单（给 API 直接用）。
pub async fn list(db: &Db, build_id: &str) -> Result<Vec<Value>, ApiError> {
    let g = db.lock().await;
    let mut stmt = g
        .prepare(
            "SELECT name, kind, filesystem, size, sha256, present, origin, note FROM artifacts \
             WHERE build_id=?1 ORDER BY present DESC, kind, name",
        )
        .map_err(|e| ApiError::internal(format!("读取产物清单失败：{e}")))?;
    let rows = stmt
        .query_map(params![build_id], |r| {
            let present: i64 = r.get(5)?;
            let name: String = r.get(0)?;
            Ok(json!({
                "name": name,
                "kind": r.get::<_, String>(1)?,
                "filesystem": r.get::<_, String>(2)?,
                "size": r.get::<_, Option<i64>>(3)?,
                "sha256": r.get::<_, String>(4)?,
                "present": present != 0,
                // 前端直接用这个地址下载，不必自己拼（名字里带特殊字符时拼错就是 404）。
                // 产物名由 base_name_safe 把关，全是 [A-Za-z0-9._-]，无需转义
                "url": format!("/api/builds/{build_id}/artifacts/{name}"),
                // origin=official 的文件里没有用户的包和配置，前端必须显示"官方原件"，
                // 否则用户会以为自己加的 curl 在这份固件里
                "origin": r.get::<_, String>(6)?,
                "built_here": r.get::<_, String>(6)? != "official",
                // 机器可读标记（not_in_official_list / disabled_by_choice / 空串）。
                // 产物区按它出文案：区分「按你选的格式生成的额外文件」与「按你的选择未生成」，
                // 不许前端去匹配中文句子。
                "note": r.get::<_, String>(7)?,
            }))
        })
        .map_err(|e| ApiError::internal(format!("读取产物清单失败：{e}")))?;
    rows.map(|x| x.map_err(|e| ApiError::internal(format!("读取产物清单失败：{e}"))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真机 profiles.json 里 8dev_carambola2 的两项（24.10.7，实测抓的）
    const CARAMBOLA2: &str = r#"[
      {"filesystem":"initramfs","name":"immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin","sha256":"b736","type":"kernel"},
      {"filesystem":"squashfs","name":"immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin","sha256":"7e00","type":"sysupgrade"}
    ]"#;

    fn produced(names: &[(&str, u64)]) -> Vec<Produced> {
        names.iter().map(|(n, s)| Produced { name: n.to_string(), size: *s }).collect()
    }

    #[test]
    fn parses_official_images_array() {
        let v = parse_images(CARAMBOLA2);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].kind_hint(), "sysupgrade");
        assert_eq!(v[0].filesystem, "initramfs");
        assert_eq!(parse_images("不是 JSON").len(), 0, "坏 JSON 不该 panic，空列表即可");
        assert_eq!(parse_images(r#"[{"type":"kernel"}]"#).len(), 0, "没有 name 的项不要收");
    }

    impl OfficialImage {
        fn kind_hint(&self) -> &'static str {
            kind_of(&self.itype)
        }
    }

    /// 契约点名的对齐（第 7 步之后）：官方对得上 → 可下载；
    /// 官方没有但扩展名是镜像类 → 可下载 + note；中间产物 → 不开放。
    #[test]
    fn official_matches_publishable_image_like_extras_publishable_with_note() {
        let off = parse_images(CARAMBOLA2);
        let got = produced(&[
            ("immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin", 8_388_608),
            ("immortalwrt-24.10.7-ath79-generic-8dev_carambola2.manifest", 4_096),
            // 第 7 步勾了 targz/ext4 才会出现的两类"官方清单里没有"的文件
            ("immortalwrt-24.10.7-ath79-generic-8dev_carambola2-rootfs.tar.gz", 1_000),
            ("immortalwrt-24.10.7-ath79-generic-8dev_carambola2-ext4-sysupgrade.bin", 999),
            // 中间产物：白名单外，继续不开放
            ("immortalwrt-24.10.7-ath79-generic-8dev_carambola2.bom.cdx.json", 10),
            ("immortalwrt-24.10.7-ath79-generic-8dev_carambola2.buildinfo", 20),
        ]);
        let p = align(&off, &got, "/opt/wrtbuilder/builds/b1/out", &ImageFormats::default());

        let sys = p.rows.iter().find(|r| r.kind == "sysupgrade").unwrap();
        assert!(sys.present);
        assert_eq!(sys.size, Some(8_388_608));
        assert_eq!(sys.path, "/opt/wrtbuilder/builds/b1/out/immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin");

        // 官方有、IB 没产出 → 记进 missing（实测 IB 不产 initramfs-kernel.bin）
        assert_eq!(p.missing, vec!["immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin"]);
        // firmware() 只数「官方清单上、且真落盘」的行：新语义下只剩官方对齐的 sysupgrade 这一条。
        // 放开的 tar.gz / ext4 bin（not_in_official_list）依然可下载（rows/extra_published 里都在），
        // 但不再把「官方清单一个没对齐」的构建算成有固件 —— 这正是把
        // b20261204-102121-a8717d（只有 kernel.bin）洗成成功的漏洞，见 Plan::firmware 注释。
        assert_eq!(p.firmware().len(), 1);

        // 放开的两个必须带 not_in_official_list，前端据此标注"官方清单没有此文件"
        for r in p.rows.iter().filter(|r| r.kind == "other" && r.present) {
            assert_eq!(r.note, "not_in_official_list", "{} 放开下载必须带标记", r.name);
        }
        assert_eq!(
            p.extra_published,
            vec![
                "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-rootfs.tar.gz",
                "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-ext4-sysupgrade.bin",
            ]
        );
        // manifest 可下载（用户要核对包列表）；中间产物不开放、不带 note
        let m = p.rows.iter().find(|r| r.kind == "manifest").unwrap();
        assert!(m.present);
        assert_eq!(p.manifest.as_deref(), Some("immortalwrt-24.10.7-ath79-generic-8dev_carambola2.manifest"));
        let unpublished: Vec<&str> = p.rows.iter().filter(|r| r.kind == "other" && !r.present).map(|r| r.name.as_str()).collect();
        assert_eq!(unpublished.len(), 2, "bom/buildinfo 不该开放下载：{unpublished:?}");
        assert!(unpublished.iter().all(|n| n.contains("bom") || n.contains("buildinfo")));
        assert_eq!(p.extra.len(), 4, "{:?}", p.extra);
    }

    #[test]
    fn image_like_whitelist_covers_image_exts_not_intermediates() {
        for n in [
            "x.img", "x.img.gz", "x.img.xz", "x-sysupgrade.bin", "image.iso",
            "x-combined.qcow2", "x-combined.vdi", "x-combined.vmdk", "x-combined.vhdx",
            "x-rootfs.tar.gz", "x-rootfs.cpio.gz",
        ] {
            assert!(is_image_like(n), "{n} 应在镜像类白名单里");
        }
        for n in ["x.manifest", "x.bom.cdx.json", "x.buildinfo", "sha256sums", "x.control"] {
            assert!(!is_image_like(n), "{n} 不该在镜像类白名单里");
        }
    }

    #[test]
    fn empty_output_means_nothing_is_publishable() {
        let off = parse_images(CARAMBOLA2);
        let p = align(&off, &[], "/x", &ImageFormats::default());
        // squashfs 是开着的（默认勾），它的缺产是真失败走 missing；initramfs 不归开关管也走 missing
        assert!(p.rows.is_empty(), "没有任何产出就不该有行（disabled 行只有对应开关被关掉时才写）");
        assert_eq!(p.missing.len(), 2, "官方两个都缺且与开关无关，要报两条 ib_does_not_produce");
        assert!(p.firmware().is_empty());
    }

    /// x86 形态官方清单（条目形态取自实测 25.12.2 的 images[]）：
    /// 用户只勾 squashfs + 两个引导项时，ext4/targz/iso/vmdk 的缺产**不是失败**，
    /// 要按 artifact_disabled_by_choice 标注，且不去抓官方原件补产。
    #[test]
    fn entries_disabled_by_choice_split_from_real_failures() {
        const X86_IMAGES: &str = r#"[
          {"filesystem":"squashfs","name":"immortalwrt-25.12.2-x86-64-generic-squashfs-combined.img.gz","type":"combined"},
          {"filesystem":"ext4","name":"immortalwrt-25.12.2-x86-64-generic-ext4-combined.img.gz","type":"combined"},
          {"filesystem":"targz","name":"immortalwrt-25.12.2-x86-64-generic-targz-rootfs.tar.gz","type":"rootfs"},
          {"filesystem":"squashfs","name":"immortalwrt-25.12.2-x86-64-generic-squashfs-combined.vmdk","type":"combined"},
          {"name":"immortalwrt-25.12.2-x86-64-generic-image.iso","type":"image.iso"},
          {"filesystem":"squashfs","name":"immortalwrt-25.12.2-x86-64-generic-squashfs-combined-efi.vmdk","type":"combined-efi"}
        ]"#;
        let off = parse_images(X86_IMAGES);
        let got = produced(&[("immortalwrt-25.12.2-x86-64-generic-squashfs-combined.img.gz", 7_000_000)]);
        let p = align(&off, &got, "/x", &ImageFormats::default());

        assert!(p.missing.is_empty(), "缺的每一项都能归因到没勾的开关：{:?}", p.missing);
        let mut d: Vec<(&str, &str)> = p.disabled.iter().map(|x| (x.name.as_str(), x.symbol)).collect();
        d.sort();
        assert_eq!(
            d,
            vec![
                ("immortalwrt-25.12.2-x86-64-generic-ext4-combined.img.gz", "CONFIG_TARGET_ROOTFS_EXT4FS"),
                ("immortalwrt-25.12.2-x86-64-generic-image.iso", "CONFIG_ISO_IMAGES"),
                ("immortalwrt-25.12.2-x86-64-generic-squashfs-combined-efi.vmdk", "CONFIG_VMDK_IMAGES"),
                ("immortalwrt-25.12.2-x86-64-generic-squashfs-combined.vmdk", "CONFIG_VMDK_IMAGES"),
                ("immortalwrt-25.12.2-x86-64-generic-targz-rootfs.tar.gz", "CONFIG_TARGET_ROOTFS_TARGZ"),
            ]
        );
        // disabled 条目要落行（present=0 + note），产物区才能显示「按你的选择未生成」
        for x in &p.disabled {
            let row = p.rows.iter().find(|r| r.name == x.name).expect("disabled 必须有行");
            assert!(!row.present);
            assert_eq!(row.note, "disabled_by_choice");
        }
    }

    /// x86 二级门：GRUB（BIOS）关掉时 combined.*（非 efi）全家缺产归 GRUB；
    /// 引导项开着时 combined 缺产就是真失败。
    #[test]
    fn grub_second_gate_attribution_only_when_switch_off() {
        let off = parse_images(
            r#"[{"filesystem":"squashfs","name":"immortalwrt-25.12.2-x86-64-generic-squashfs-combined.img.gz","type":"combined"}]"#,
        );
        let f = ImageFormats { grub_images: false, ..Default::default() };
        let p = align(&off, &[], "/x", &f);
        assert_eq!(
            p.disabled.iter().map(|x| (x.name.as_str(), x.symbol)).collect::<Vec<_>>(),
            vec![("immortalwrt-25.12.2-x86-64-generic-squashfs-combined.img.gz", "CONFIG_GRUB_IMAGES")],
        );
        // 门链要把整条生产线说全：底盘（squashfs 勾了）+ BIOS 二级门（没勾）——
        // 只点名 GRUB 而看不到「底盘其实是好的」，用户就没法核对这次的选择。
        assert_eq!(
            p.disabled[0].chain,
            vec![("CONFIG_TARGET_ROOTFS_SQUASHFS", true), ("CONFIG_GRUB_IMAGES", false)]
        );
        let p2 = align(&off, &[], "/x", &ImageFormats::default());
        assert_eq!(p2.missing.len(), 1, "开关开着却缺产 = 真失败，不许甩锅给用户的选择");
    }

    /// 2026-12-04 线上现场（构建 b20261204-102121-a8717d）的产物层复刻：
    /// x86/64/generic 只勾 `grub_efi` + `vmdk`，squashfs / ext4 都没勾 ——
    /// 官方条目**全部**按选择归 `disabled_by_choice`（含 VMDK 自己：`GRUB_EFI_IMAGES`
    /// 上游还 `depends on TARGET_ROOTFS_EXT4FS || …`，没有底盘它也是空操作），
    /// BIN_DIR 里只剩 `kernel.bin` + manifest + bom + sha256sums。
    /// 新语义下 `firmware()` 必须为空（`kernel.bin` 走 not_in_official_list，不算固件），
    /// 构建由此落 `artifact_missing`；门链要能看到「VMDK_IMAGES 其实勾了」，
    /// 否则用户只看到「EXT4FS 没勾」，以为自己勾的 VMDK 被忽略了。
    #[test]
    fn x86_incident_all_official_disabled_and_extra_kernel_is_not_firmware() {
        // 官方 25.12.2 x86-64 的 images[] 形态（26 条里截有代表性的 6 条，机制相同）
        const X86_25_12_2: &str = r#"[
          {"filesystem":"squashfs","name":"immortalwrt-25.12.2-x86-64-generic-squashfs-combined.img.gz","type":"combined"},
          {"filesystem":"ext4","name":"immortalwrt-25.12.2-x86-64-generic-ext4-combined.img.gz","type":"combined"},
          {"filesystem":"squashfs","name":"immortalwrt-25.12.2-x86-64-generic-squashfs-combined-efi.img.gz","type":"combined-efi"},
          {"filesystem":"ext4","name":"immortalwrt-25.12.2-x86-64-generic-ext4-combined-efi.img.gz","type":"combined-efi"},
          {"filesystem":"ext4","name":"immortalwrt-25.12.2-x86-64-generic-ext4-combined-efi.vmdk","type":"combined-efi"},
          {"name":"immortalwrt-25.12.2-x86-64-generic-image.iso","type":"image.iso"}
        ]"#;
        let off = parse_images(X86_25_12_2);
        // 本次实际产出（官方清单上没有一个名字对得上）
        let got = produced(&[
            ("immortalwrt-25.12.2-x86-64-generic-kernel.bin", 7_733_145),
            ("immortalwrt-25.12.2-x86-64-generic.manifest", 8_585),
            ("immortalwrt-25.12.2-x86-64-generic.bom.cdx.json", 250_000),
            ("sha256sums", 1_000),
        ]);
        // 现场选择：只勾 grub_efi + vmdk（默认 squashfs 关掉）
        let f = ImageFormats {
            grub_images: false,
            grub_efi_images: true,
            vmdk_images: true,
            target_rootfs_squashfs: false,
            target_rootfs_partsizes: Some(512),
            ..Default::default()
        };
        let p = align(&off, &got, "/x", &f);
        assert!(p.missing.is_empty(), "每一条都有被关掉的开关可归因：{:?}", p.missing);
        assert_eq!(p.disabled.len(), 6, "官方 6 条全部按选择未生成：{:?}", p.disabled);
        assert!(p.firmware().is_empty(), "kernel.bin / manifest 都不算固件，这次没有任何能刷的东西");

        // 门链：ext4-combined-efi.vmdk 要能看到 EXT4FS 没勾、VMDK/EFI 都勾了
        let vmdk = p.disabled.iter().find(|x| x.name.ends_with(".vmdk")).unwrap();
        assert_eq!(vmdk.symbol, "CONFIG_TARGET_ROOTFS_EXT4FS", "第一责任仍是底盘（归因优先级不动）");
        assert!(vmdk.chain.contains(&("CONFIG_VMDK_IMAGES", true)), "门链要承认用户勾了 VMDK：{:?}", vmdk.chain);
        assert!(vmdk.chain.contains(&("CONFIG_GRUB_EFI_IMAGES", true)), "门链要承认用户勾了 UEFI 引导：{:?}", vmdk.chain);
        // image.iso 那条走 BIOS 二级门：ISO 开关没勾 + GRUB(BIOS) 没勾
        let iso = p.disabled.iter().find(|x| x.name.ends_with(".iso")).unwrap();
        assert_eq!(
            iso.chain,
            vec![("CONFIG_ISO_IMAGES", false), ("CONFIG_GRUB_IMAGES", false)]
        );
    }

    /// armsr 25.12.2 真机实测形态：官方清单列 `ext4-combined-efi.qcow2`/`.vmdk`（未压缩名），
    /// IB 对 ext4 底盘虚拟盘实际落盘的是同名 `.gz`。名字互认：官方行不算缺产
    /// （note=compressed_variant），`.gz` 行照常可下载（not_in_official_list），missing 必须为空 ——
    /// 否则用户会看到「qcow2 没产出」和「多了个来路不明的 .gz」两条互相矛盾的提示。
    #[test]
    fn compressed_variant_pairs_official_name_with_gz_output() {
        let off = parse_images(
            r#"[{"filesystem":"ext4","name":"immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.qcow2","type":"combined-efi"},
                {"filesystem":"ext4","name":"immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.vmdk","type":"combined-efi"}]"#,
        );
        let got = produced(&[
            ("immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.qcow2.gz", 21_511_213),
            ("immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.vmdk.gz", 21_510_462),
        ]);
        // 与真机 B 场景同构：ext4 + qcow2 + vmdk 都勾着（ext4 不勾的话条目先归 EXT4FS 门，轮不到互认）
        let f = ImageFormats { qcow2_images: true, vmdk_images: true, target_rootfs_ext4fs: true, ..Default::default() };
        let p = align(&off, &got, "/x", &f);
        assert!(p.missing.is_empty(), "落盘了压缩变体就不是缺产：{:?}", p.missing);
        assert!(p.disabled.is_empty(), "用户勾了 qcow2/vmdk，绝不能判成「按选择未生成」");
        assert_eq!(
            p.compressed,
            vec![
                (
                    "immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.qcow2".to_string(),
                    "immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.qcow2.gz".to_string()
                ),
                (
                    "immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.vmdk".to_string(),
                    "immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.vmdk.gz".to_string()
                ),
            ]
        );
        let q = p.rows.iter().find(|r| r.name.ends_with(".qcow2")).unwrap();
        assert!(!q.present, "未压缩名没有文件，行本身不可下载");
        assert_eq!(q.note, "compressed_variant");
        assert!(q.path.ends_with(".qcow2.gz"), "行要指向实际存在的文件");
        let gz = p.rows.iter().find(|r| r.name.ends_with(".qcow2.gz")).unwrap();
        assert!(gz.present && gz.note == "not_in_official_list");
        // 开关关了就不该走互认（disabled 优先）：关掉 qcow2，同一份 produced 应判 disabled
        let f_off = ImageFormats { qcow2_images: false, vmdk_images: false, target_rootfs_ext4fs: true, ..Default::default() };
        let p3 = align(&off, &got, "/x", &f_off);
        assert_eq!(
            p3.disabled.iter().map(|x| (x.name.as_str(), x.symbol)).collect::<Vec<_>>(),
            vec![
                ("immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.qcow2", "CONFIG_QCOW2_IMAGES"),
                ("immortalwrt-25.12.2-armsr-armv8-generic-ext4-combined-efi.vmdk", "CONFIG_VMDK_IMAGES"),
            ],
            "关了 qcow2/vmdk 就该按选择未生成，不该再走压缩互认"
        );
        assert!(p3.compressed.is_empty());
    }

    #[test]
    fn sha256_hex_matches_sha256sum_for_known_vector() {
        // `printf abc | sha256sum` 的标准结果
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    // ────────── 官方原件补产（task-2.9）──────────

    /// 只回固定内容的一次性 HTTP 服务：测抓取与校验时不依赖外网。
    fn tiny_server(body: &'static [u8]) -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                if s.write_all(head.as_bytes()).is_ok() {
                    let _ = s.write_all(body);
                }
                let _ = s.flush();
            }
        });
        format!("http://{addr}")
    }

    fn cfg_in(dir: &std::path::Path) -> Config {
        Config {
            listen: "127.0.0.1:0".into(),
            data_dir: dir.to_path_buf(),
            download_base: "https://downloads.immortalwrt.org".into(),
            openwrt_download_base: "https://downloads.openwrt.org".into(),
            auto_refresh: false,
            refresh_interval_hours: 24,
            snapshots_ttl_hours: 6,
            keep_build_artifacts: 10,
            ib_max_gb: 20,
            repo_cache_max_gb: 2,
            builder_mode: crate::config::BuilderMode::Ssh,
            workdir: "/tmp/nobody".into(),
            ib_cache_dir: "/tmp/nobody/ib".into(),
            build_jobs: None,
            iwrt_common_packages: String::new(),
            openwrt_common_packages: String::new(),
            ssh: crate::config::SshConfig {
                host: "127.0.0.1".into(),
                port: 22,
                user: "nobody".into(),
                password: String::new(),
                connect_timeout_secs: 5,
            },
        }
    }

    #[test]
    fn release_dir_matches_official_layout() {
        // 实测：snapshots 不在 releases/ 下（拼成 releases/snapshots/... 就是 404）
        assert_eq!(
            release_dir("24.10.7", "ath79", "generic"),
            "releases/24.10.7/targets/ath79/generic"
        );
        assert_eq!(release_dir("snapshots", "ath79", "generic"), "snapshots/targets/ath79/generic");
    }

    fn official2(sha: &str) -> Vec<OfficialImage> {
        vec![
            OfficialImage {
                name: "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin".into(),
                itype: "kernel".into(),
                filesystem: "initramfs".into(),
                official_sha256: sha.into(),
            },
            OfficialImage {
                name: "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin".into(),
                itype: "sysupgrade".into(),
                filesystem: "squashfs".into(),
                official_sha256: sha.into(),
            },
        ]
    }

    #[test]
    fn only_missing_images_with_full_official_sha_become_references() {
        let full = "b7365aca3b779369a45a497166e2073c8b0cea9b7fc3b4337df69989ffa75fef"; // 真机 sha256sums 里的值
        let missing = vec![
            "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin".to_string(),
            "某个官方没列的名字.bin".to_string(),
        ];
        let refs = official_references(&official2(full), &missing, &release_dir("24.10.7", "ath79", "generic"));
        assert_eq!(refs.len(), 1, "官方没列的名字不该去抓：{refs:?}");
        assert_eq!(refs[0].kind, "kernel");
        assert_eq!(
            refs[0].path,
            "releases/24.10.7/targets/ath79/generic/immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin"
        );

        // sha256 缺失/被截断 → 一条都不生成：证明文件没坏的凭据没了，宁可不给
        let none = official_references(&official2(""), &missing, "releases/24.10.7/targets/ath79/generic");
        assert!(none.is_empty(), "{none:?}");
        assert!(official_references(&official2("b736"), &missing, "d").is_empty(), "4 位的样例哈希不该当候选");
    }

    #[tokio::test]
    async fn official_reference_fetch_verifies_sha256() {
        static BODY: &[u8] = b"fake-official-firmware-bytes";
        let want = sha256_hex(BODY);
        let name = "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-initramfs-kernel.bin";
        let refs = vec![OfficialRef {
            name: name.into(),
            kind: "kernel",
            filesystem: "initramfs".into(),
            path: format!("d/{name}"),
            sha256: want.clone(),
        }];
        let tmp = std::env::temp_dir().join(format!("iwrt-official-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let cfg = cfg_in(&tmp);
        let base = tiny_server(BODY);
        let http = Http::new(&base);

        let sink = Arc::new(crate::build::CollectProgress::default());
        let rows = fetch_official(&cfg, &http, "b1", &refs, &*sink).await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].present, "哈希对得上就该收下：{}", sink.joined());
        assert_eq!(rows[0].origin, "official");
        assert_eq!(rows[0].url, format!("{base}/d/{name}"), "入库的地址要能直接核对");
        assert_eq!(std::fs::read(local_path(&cfg, "b1", name)).unwrap(), BODY);
        assert!(sink.progress_events().iter().any(|p| p.1 == Some(BODY.len() as u64)), "抓取也要给百分比");

        // 第二次不用再下：本地已有且哈希一致
        let sink2 = Arc::new(crate::build::CollectProgress::default());
        let rows2 = fetch_official(&cfg, &http, "b1", &refs, &*sink2).await;
        assert!(rows2[0].present && sink2.joined().contains("已在本地"), "{}", sink2.joined());

        // 期望哈希换成别的（下载内容与官方记录不一致）→ 丢弃、不入库、不留坏文件
        let mut bad = refs.clone();
        bad[0].sha256 = sha256_hex("另一个内容".as_bytes());
        let sink3 = Arc::new(crate::build::CollectProgress::default());
        let rows3 = fetch_official(&cfg, &http, "b2", &bad, &*sink3).await;
        assert!(!rows3[0].present, "哈希对不上绝不能标成可下载");
        assert!(!local_path(&cfg, "b2", name).exists(), "坏文件要删掉");
        assert!(sink3.joined().contains("sha256 与官方记录不一致"), "{}", sink3.joined());

        // 服务停了（官方站抖一下）→ 也只是 present=0 + 一行告警，不 panic、不抛错
        let dead = Http::new("http://127.0.0.1:1");
        let sink4 = Arc::new(crate::build::CollectProgress::default());
        let rows4 = fetch_official(&cfg, &dead, "b3", &refs, &*sink4).await;
        assert!(!rows4[0].present && sink4.joined().contains("抓官方原件失败"), "{}", sink4.joined());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
