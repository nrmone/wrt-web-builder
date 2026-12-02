//! 第 6 步「镜像格式」：把用户选的 10 个格式开关**真正写进构建**。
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

use serde_json::{Map, Value};

use crate::build::events::EventBus;
use crate::runner::Runner;
use crate::spec::{sh_quote, ImageFormats};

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

/// 写进 `.config` 末尾的规范块（10 行开关 + 两行标记）。
///
/// `outside_block` 是去掉旧块之后的原文：ext4 勾了、而机型自己的 `.config` 里
/// **没有** `CONFIG_TARGET_ROOTFS_PARTSIZE=` 行时，块内要补 `=256`。
/// 为什么必须补（真机踩出来的）：`Image/mkfs/ext4`（include/image.mk:301-307）拼
/// `-l $(ROOTFS_PARTSIZE)`，而 `ROOTFS_PARTSIZE` 来自
/// `$(( $(CONFIG_TARGET_ROOTFS_PARTSIZE) * 1024 * 1024 ))` —— ath79 这类机型的
/// `.config` 压根没这个符号，空值参与 bash 算术，make image 直接以
/// `bash: *1024*1024: syntax error` 退出码 2 死在 mkfs 那一步（实测 24.10.7 ath79）。
/// 已有这一行的机型（x86 常见是 256/1024）**保留原值不覆盖**，免得把官方镜像尺寸改小。
pub fn canonical_block(outside_block: &str, fmts: &ImageFormats) -> String {
    let mut s = String::new();
    s.push_str(MARK_BEGIN);
    s.push_str(" (由 ImmortalWrt-web-builder 每次构建整块写入；手改这段会在下次构建被覆盖)\n");
    for f in FORMATS {
        if flag(fmts, f.field) {
            s.push_str(&format!("{}=y\n", f.symbol));
        } else {
            s.push_str(&format!("# {} is not set\n", f.symbol));
        }
    }
    if partsize_to_add(outside_block, fmts) {
        s.push_str(&format!(
            "{PARTSIZE_SYMBOL}={PARTSIZE_DEFAULT_MB} # 机型原值缺失，为 ext4 补的（Image/mkfs/ext4 的 -l 参数）\n"
        ));
    }
    s.push_str(MARK_END);
    s.push('\n');
    s
}

/// ext4 的分区大小符号与兜底值（MB）。
pub const PARTSIZE_SYMBOL: &str = "CONFIG_TARGET_ROOTFS_PARTSIZE";
pub const PARTSIZE_DEFAULT_MB: u32 = 256;

/// 要不要在块内补 PARTSIZE：ext4 开着，且**块外**的原文没有该符号的赋值行。
/// 判断必须用去块后的文本 —— 我们上一轮写在块内的行也在原文里，
/// 不先删块就会把"自己上次补的"当成"机型自带的"，下一轮就自己把自己抹了。
pub fn partsize_to_add(outside_block: &str, fmts: &ImageFormats) -> bool {
    flag(fmts, "target_rootfs_ext4fs")
        && !outside_block.lines().any(|l| l.trim_end().starts_with(&format!("{PARTSIZE_SYMBOL}=")))
}

/// 整文件重写：删旧标记块 → 删 10 个符号的既有行（两种形式都锚定）→ 追加新块。
///
/// 锚定很关键：删 `CONFIG_GRUB_IMAGES=` 前缀时**不能**误删 `CONFIG_GRUB_EFI_IMAGES=y`
/// （真实 `.config` 里这两行就相邻，见测试用的 x86 片段）。
pub fn rewrite(text: &str, fmts: &ImageFormats) -> String {
    // 1) 删掉上次写的标记块。没有 END 行的「半块」只能来自手改或被截断的文件，
    //    从 BEGIN 删到文件尾是唯一安全语义（残半个块反而会让 grep 回读看不出真相）。
    let stripped = strip_marker_block(text);
    let mut kept: Vec<&str> = stripped.lines().collect();
    // 2) 删这 10 个符号的既有行：`CONFIG_X=任何值` 与 `# CONFIG_X is not set`。
    //    前缀锚定到 `CONFIG_X=`，所以 GRUB_IMAGES 不会伤到 GRUB_EFI_IMAGES。
    kept.retain(|line| {
        let t = line.trim_end();
        !FORMATS.iter().any(|f| t.starts_with(&format!("{}=", f.symbol)) || t == format!("# {} is not set", f.symbol))
    });
    // 3) 追加新块（先去尾部空行，块本身以换行结尾）
    while kept.last().map(|l| l.trim().is_empty()) == Some(true) {
        kept.pop();
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&canonical_block(&kept.join("\n"), fmts));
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

/// 回读用的 grep -E 模式：10 个符号的两种行形态，全部行首锚定。
/// 符号名只含 [A-Z0-9_]，直接拼进 ERE 安全。
fn readback_pattern() -> String {
    let mut alts: Vec<String> = Vec::with_capacity(FORMATS.len() * 2);
    for f in FORMATS {
        alts.push(format!("^{}=", f.symbol));
        alts.push(format!("^# {} is not set$", f.symbol));
    }
    alts.join("|")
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

/// 在构建机上完成「工具预检 → 改写 `<IB>/.config` → 回读打日志」。
///
/// 放在工具链阶段之后、`make image` 之前调用：`.config` 属于复用的 `ib/` 缓存，
/// 队列串行 + 每次整块重写，保证不会残留上一次的选择。
pub async fn apply(runner: &dyn Runner, ib_root: &str, fmts: &ImageFormats, bus: &EventBus, stage: &'static str) -> Result<Effective, ApplyError> {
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

    // ── 2. 读 `<IB>/.config`（整文件走 SFTP，不用 exec cat：
    //     exec 会按字符截断超长行，改写完再传回去就把 .config 弄坏了）─────
    let path = format!("{ib_root}/.config");
    if !runner.remote_exists(&path).await.map_err(|e| fail(format!("检查 {path} 是否存在失败：{e}")))? {
        return Err(fail(format!(
            "ImageBuilder 根目录里没有 {path} —— 工具链解压不完整，镜像格式没处写。\n修法：删掉 ib/ 缓存里这个组合的目录，重新构建（会自动重下载）"
        )));
    }
    let tmp = std::env::temp_dir().join(format!("iwrt-ibconfig-{}", uuid::Uuid::new_v4()));
    let text = async {
        runner.download(&path, &tmp, None).await.map_err(|e| fail(format!("下载 {path} 失败：{e}")))?;
        let r = std::fs::read_to_string(&tmp).map_err(|e| fail(format!("读 {path} 失败：{e}")));
        let _ = std::fs::remove_file(&tmp);
        r
    }
    .await?;

    // ── 3. 整块重写并原样传回（0644，和包内原文件一致）─────────────
    let new_text = rewrite(&text, fmts);
    // 自检：我们生成的内容必须三态干净（Y/not set 两形），否则上传了也是错的
    let own = parse_back(&new_text);
    if let Some((sym, st)) = own.iter().find(|(_, s)| matches!(s, State::Undefined | State::Unexpected(_))) {
        return Err(fail(format!(
            "生成的 .config 内容自检失败：{sym} 回读成 {}（内部 bug，请报这条日志）",
            st.label()
        )));
    }
    runner.write_public(&path, &new_text).await.map_err(|e| fail(format!("写回 {path} 失败：{e}")))?;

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
    }
    // ext4 的分区大小是补的而不是机型自带的 → 日志要说破：排查「ext4 镜像怎么才 256 MB」
    // 时，这一行就是答案（不写日志的人会去翻机型定义，翻不到）。
    if partsize_to_add(&strip_marker_block(&text), fmts) {
        bus.info(
            stage,
            format!(
                "ext4 需要分区大小：这个机型的 .config 原本没有 {PARTSIZE_SYMBOL}，块内补了 {PARTSIZE_DEFAULT_MB} MB（缺它 make 会在 mkfs.ext4 前算术报错退出，ath79 实测）"
            ),
        );
    }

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
        assert_eq!(block.lines().count(), 12, "两行标记 + 10 行开关：{block}");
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

    /// ext4 的分区大小补值（24.10.7 ath79 真机踩出来的坑）：
    /// 机型 .config 没有 PARTSIZE 行时勾 ext4，`Image/mkfs/ext4` 的 `-l $(ROOTFS_PARTSIZE)`
    /// 会因空值算术报错，make image 直接退出码 2 死在 root.ext4。
    /// 补值的三条规矩：缺了才补、有就不碰、补在块里下次还删得掉。
    #[test]
    fn ext4_without_existing_partsize_gets_default_and_stays_idempotent() {
        let ath79 = "CONFIG_HAVE_DOT_CONFIG=y\nCONFIG_TARGET_ROOTFS_SQUASHFS=y\n";
        let f = ImageFormats { target_rootfs_ext4fs: true, ..Default::default() };
        let once = rewrite(ath79, &f);
        assert!(once.contains("CONFIG_TARGET_ROOTFS_PARTSIZE=256"), "缺原值必须补：{once}");
        let twice = rewrite(&once, &f);
        assert_eq!(line_count(&twice, PARTSIZE_SYMBOL), 1, "第二遍不得叠补值");
        assert_eq!(once, twice, "补值在块内 → 重写必须完全幂等");
    }

    #[test]
    fn existing_partsize_is_never_overwritten() {
        // x86 实测（25.12.2 解包 .config:273）是 `CONFIG_TARGET_ROOTFS_PARTSIZE=300`：
        // 把它改成 256 会把官方尺寸的 ext4 镜像改小 —— 机型自带的原值永远优先。
        let x86ish = "CONFIG_TARGET_ROOTFS_EXT4FS=y\nCONFIG_TARGET_ROOTFS_PARTSIZE=300\n";
        let f = ImageFormats { target_rootfs_ext4fs: true, ..Default::default() };
        let out = rewrite(x86ish, &f);
        assert!(out.contains("CONFIG_TARGET_ROOTFS_PARTSIZE=300"));
        assert!(!out.contains(&format!("{PARTSIZE_SYMBOL}={PARTSIZE_DEFAULT_MB}")));
    }

    #[test]
    fn ext4_off_never_writes_partsize() {
        let out = rewrite("CONFIG_HAVE_DOT_CONFIG=y\n", &ImageFormats::default());
        assert!(!out.contains(PARTSIZE_SYMBOL), "没勾 ext4 不该出现分区大小");
        assert_eq!(line_count(&out, PARTSIZE_SYMBOL), 0);
        assert!(out.contains("CONFIG_GRUB_EFI_IMAGES=y"), "默认引导组全选");
        assert!(out.contains("CONFIG_TARGET_ROOTFS_SQUASHFS=y"), "ext4 关着，squashfs 默认仍开");
        assert!(out.contains("CONFIG_HAVE_DOT_CONFIG=y"), "HAVE_DOT_CONFIG 不许被动");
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
        assert_eq!(p.split('|').count(), FORMATS.len() * 2);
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
