//! 构建流水线：把 2.1~2.6 各阶段串成一次真实构建，并保证**失败也收拾干净**。
//!
//! 阶段顺序（前端进度条与 `builds.stage` 就是这几个词）：
//!
//! ```text
//! 体检 → 工具链 → 配置注入 → 第三方包 → make image → 产物 → 回传 → 清理
//! ```
//!
//! 四条贯穿全文件的原则：
//!
//! 1. **口令只从内存拿，绝不进库、绝不进命令行。**
//!    `POST /api/builds` 收到的完整 spec 放在 [`SecretVault`]（进程内），库里只存抹掉口令的 spec
//!    与 root 的 crypt 哈希（`builds.root_pw_hash`）。服务重启后排队中的构建拿不回口令 →
//!    以 `secrets_lost` 失败并说明原因。这比"静默做一个没有密码的固件"好得多。
//! 2. **任何失败路径都要跑清理**（删 IB `packages/` 里上传的第三方包 + 删远端 `<build_dir>`）。
//!    残留的包会被下一次复用同一 IB 缓存的构建烘进它的固件 —— 属于"别人的固件里多了你的包"，最难查。
//! 3. **错误文案必须能行动**：哪一步 / 实际执行的命令 / 第一条真实报错。
//!    "构建失败"四个字对用户没有价值，这三行足够定位。
//! 4. **产物只认官方 `images[]` 对得上的名字**（见 [`artifact`] 模块头）。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use rusqlite::params;
use serde_json::{json, Value};

use crate::build::warn;
use crate::build::{artifact, envcheck, events, index_fresh, queue, retention, Bridge, Tee, Level, Progress};
use crate::build::events::EventBus;
use crate::build::{imagefmt, overlay, repo, toolchain};
use crate::config::{BuilderMode, Config, Source};
use crate::db::Db;
use crate::meta::MetaService;
use crate::runner::{human_bytes, is_known_noise, RunError, Runner};
use crate::settings::{make_runner, Runtime};
use crate::spec::{sh_quote, BuildSpec};

pub const STAGE_ENV: &str = "体检";
pub const STAGE_IB: &str = "工具链";
pub const STAGE_OVERLAY: &str = "配置注入";
pub const STAGE_REPO: &str = "第三方包";
pub const STAGE_IMAGE: &str = "make image";
pub const STAGE_ARTIFACT: &str = "产物";
pub const STAGE_FETCH: &str = "回传";
pub const STAGE_CLEAN: &str = "清理";

/// `make image` 上限。实测冷构建 209~227 s、热构建 49 s；给 60 分钟是防磁盘抖动与网络重试。
const IMAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// manifest 里有没有"这个出厂包"。
///
/// 只比字符串相等会误报：profiles.json 的 `default_packages` 写的是**不带 ABI 后缀的名字**，
/// 而真正装进固件的文件名带后缀。实测 24.10.7 ath79/generic 三个"缺失"全是这个原因：
/// `libgcc` → `libgcc1`、`libustream-openssl` → `libustream-openssl20201210`、`nftables` → `nftables-json`。
///
/// 规则：完全相等；或者 manifest 里的名字以它开头、且**紧跟数字或 `-`**（后缀是版本/变体）。
/// 为什么不允许随便跟字母：`libc` 会被 `libcap` 顶掉，那就成了"看起来在、其实没有"，
/// 比误报更难查。副作用是 `luci` 能被 `luci-base` 顶掉 —— 这是可接受的，
/// `default_packages` 里写 `luci` 的本意就是"得有 Web UI"。
pub fn provides(manifest: &[String], want: &str) -> bool {
    manifest.iter().any(|m| {
        let Some(rest) = m.strip_prefix(want) else {
            return false;
        };
        rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_digit() || c == '-')
    })
}

/// "依赖解不开"的特征（apk 与 opkg 两种写法）。
///
/// 为什么要单独列一类：这类报错**一行没有信息量**。apk 只说 `ERROR: unable to select packages:`，
/// 缺哪个包、谁要它，全在接下来缩进的几行里。实测 snapshots/airoha/an7583 那次（2026-11-30）：
/// 这三行一个老特征都没命中，`first_problem_line` 退化到挑中记账行
/// `make[2]: *** [Makefile:266: package_install] Error 5`，用户看到的就只有 `Error 5`。
const SOLVER_MARKS: &[&str] = &[
    "unable to select packages", // apk 3.x（25.12 / snapshots）实测写法
    "no such package",           // apk 的下一行：`libubox20261103 (no such package):`
    "pkg_hash_check_unresolved", // opkg（24.10）同类写法：`cannot find dependency libubox...`
    "satisfy_dependencies_for",  // opkg：`Cannot satisfy the following dependencies for ...`
    "unable to satisfy",
];

/// 从 `make image` 的输出里挑"第一条真正的报错"。
///
/// 为什么要挑：make 的输出末尾通常是 `make: *** [Makefile:337: image] Error 2` 这种
/// 记账行，看的人只知道"挂了"。真正的根因在它上面几行（比如 opkg 下载失败的具体 URL）。
/// 按出现顺序取第一条命中的，因为越靠前越接近根因。
///
/// 命中 [`SOLVER_MARKS`] 时返回**一整段**（标题行 + 后面的依赖行，最多 8 行）：
/// 只给 `ERROR: unable to select packages:` 等于什么也没说，必须带上"缺哪个包、谁依赖它"。
pub fn first_problem_line(lines: &[String]) -> String {
    // 不含 "Collected errors:"：那是 opkg 的小标题，本身没信息量，它下面那行才有
    const MARKS: &[&str] = &[
        "Failed to download",
        "wget returned",
        "wget: exited with error",
        "Cannot install",
        "opkg_",
        "No space left",
        "Permission denied",
        "Temporary failure in name resolution",
        "Could not resolve host",
        "error:",
        "Error:",
        "ERROR:",
        "*** [",
        "No rule to make target",
        "not found",
        "cannot ",
        "invalid",
        "Invalid",
    ];
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.is_empty() || is_known_noise(t) || t.starts_with("Downloading ") || t.starts_with("Signature check") {
            continue;
        }
        if let Some(block) = solver_block(lines, i) {
            return block;
        }
        if MARKS.iter().any(|m| t.contains(m)) {
            return t.to_string();
        }
    }
    // 一条特征都没命中：退而求其次给最后一行非空输出，并说明这是兜底
    match lines.iter().rev().find(|l| !l.trim().is_empty() && !is_known_noise(l.trim())) {
        Some(l) => format!("（没认出典型报错特征，下面是输出的最后一行）{}", l.trim()),
        None => "make 没有任何输出就退出了（可能是磁盘满、内存不够把进程杀了，或工具链解压失败）".to_string(),
    }
}

/// 依赖解不开的报错块，最多 8 行。段尾判定：碰到 make 记账行或新的 `ERROR:` 就停，
/// 免得把后面无关的记账行也塞进给用户的那段。
fn solver_block(lines: &[String], from: usize) -> Option<String> {
    const MAX_LINES: usize = 8;
    let head = lines.get(from)?.trim();
    if !SOLVER_MARKS.iter().any(|m| head.contains(m)) {
        return None;
    }
    let mut out = vec![head.to_string()];
    for l in lines[from + 1..].iter() {
        let t = l.trim();
        if out.len() >= MAX_LINES {
            break;
        }
        // make 的记账行、`make[1]: Leaving`、空行都不算内容；
        // 第二个 `ERROR:` 说明这段已经结束（apk 会连续报好几类问题）
        if t.is_empty() || t.starts_with("make") || t.starts_with("*** [") || t.contains("ERROR:") {
            break;
        }
        out.push(t.to_string());
    }
    Some(out.join("\n"))
}

/// 这次失败像不像"重跑一次就好"的网络问题。命中就返回那句特征原文（要进日志给用户看）。
pub fn transient_signal(lines: &[String]) -> Option<String> {
    const TRANSIENT: &[&str] = &[
        "wget returned 4", // 网络故障（24.10 的 opkg 写法）
        "wget returned 8", // 服务器内部错误
        "wget: exited with error 4", // 25.12 的 apk 自己拉包的写法（实测：kmod-nft-fullcone 下一半就断了）
        "wget: exited with error 8",
        "unexpected end of file", // 同一个抖动的下一句：文件截断了
        "Failed to download",
        "Temporary failure in name resolution",
        "Could not resolve host",
        "Connection refused",
        "Connection timed out",
        "gnutls_handshake",
        "The SSL connection could not be established",
    ];
    for l in lines {
        if let Some(m) = TRANSIENT.iter().find(|m| l.contains(**m)) {
            return Some(format!("{m} ← {}", l.trim()));
        }
    }
    None
}

/// `make image` 失败怎么归类。四种处置方式完全不同，所以先分类再报错。
#[derive(Debug)]
pub enum ImageFailure {
    /// 依赖解不开：重跑一次结果一模一样，要用户改包名/版本
    Solver(SolverFailure),
    /// 包互斥（典型：一个第三方归档里放了两个都提供同一虚拟包的实现）：重跑必然一样，
    /// 要用户在「包名」里只留一个
    Conflict(ConflictFailure),
    /// 构建机上缺可执行文件（实测缺 `git`）：跟用户填的配置一点关系没有，
    /// 要的是补环境。确定性失败 → **不能**走网络抖动重试
    MissingTool(MissingToolFailure),
    /// 网络抖动：原样重跑一次往往就好
    Transient(String),
    /// 认不出来：把第一条报错原样交给用户
    Plain,
}

/// 判定顺序有实测原因：apk **连官方包索引都没拉到**时（`WARNING: updating and opening …：unexpected end of file`），
/// 输出里同样是一大片 `(no such package)`，看起来像"你加的包不存在"。
/// 先判依赖就会把一次下载抖动报成配置错误，并且不会自动重试（第一轮本机实测就是这条）。
/// 自证一行有多长留多长（URL 本身就可能 100+ 字符），超出就掐掉尾巴加省略号。
fn clip_probe_line(line: &str, max: usize) -> String {
    if line.chars().count() <= max {
        return line.to_string();
    }
    let mut head: String = line.chars().take(max).collect();
    head.push('…');
    head
}

/// wget 读不到 `WGETRC` 时的报错特征。措辞是实测出来的（GNU Wget 1.21.3：
/// `wget: WGETRC points to <路径>, which couldn't be accessed because of error: Permission denied.`），
/// 不是猜的。这条必须单独认，否则它会被几百行 apk 警告埋掉，最后只剩一句"make image 失败（退出码 2）"，
/// 而真正要修的是目录属主/权限。
const WGETRC_SIG: &str = "WGETRC points to";

fn wgetrc_problem(lines: &[String]) -> Option<String> {
    lines.iter().find(|l| l.contains(WGETRC_SIG)).cloned()
}

fn wgetrc_fail(line: &str, code: i32) -> Fail {
    Fail::new(
        STAGE_IMAGE,
        "wgetrc_unreadable",
        format!(
            "make 里调用的 wget 读不到我们写的 WGETRC 配置文件（退出码 {code}）：\n{line}\n\
                这条会连锁：wget 直接失败 → apk 拿不到索引（`unexpected end of file`）→ 所有包显示“不存在” → 看起来像网络问题。\
                实测原因：`make image` 里 apk 的取包助手跑在 ImageBuilder 的 fakeroot 里（自认为是 uid 0），那个状态下的 wget 读不动 0600 的配置文件。\
                本仓库已改成用 0644 写这个文件（`Runner::write_public`）；若仍出现，看日志里 `wgetrc 就位` 那行的权限位与 euid。"
        ),
    )
}

/// 跑 `make image` 之前自己先看一眼 wgetrc：在不在、这个身份读不读得动、执行身份是谁。
/// 多这一次 exec 换到的是"错误当场命名"，而不是等 make 跑完几百行才发现。
fn wgetrc_probe_command(path: &str) -> String {
    format!(
        "ls -l {} 2>&1; test -r {} && echo IWRT_READABLE || echo IWRT_NOT_READABLE; \
         printf 'euid=%s egid=%s' \"$(id -u)\" \"$(id -g)\"",
        sh_quote(path),
        sh_quote(path)
    )
}

/// `IWRT_READABLE` 与 `IWRT_NOT_READABLE` 只差一个 `NOT`，所以判的是完整 token。
fn probe_says_readable(out: &str) -> bool {
    out.split_whitespace().any(|t| t == "IWRT_READABLE")
}

/// 网络抖动重试前等多久。太短（原来的"立刻再跑一次"）等于没等：官方站/CDN 的抖动一般几秒到几十秒。
const RETRY_DELAY_SECS: u64 = 10;
/// 第二次重试等更久一点（第三次已经是"最后一次机会"，等 10 s 不够换一个新边缘节点）。
const RETRY_DELAY_SECS2: u64 = 30;
/// 一次 `make image` 低于这个耗时就算"挂在开头"（拉索引阶段），重试算便宜。
const FAST_FAIL_SECS: u64 = 120;

/// 对 `<IB>/repositories` 里每个地址做一次 curl 自证的命令。
/// `%{http_code} %{size_download} %{time_total}`：000 = 连不上/解析不了，
/// 200 但 size_download 明显偏小 = 中途断，正常 = 地址没问题（那就是 apk 的取法问题）。
fn repos_probe_command(repos_file: &str) -> String {
    format!(
        "while read -r u; do [ -n \"$u\" ] || continue; \
         printf '%s -> %s\\n' \"$u\" \"$(curl -s -o /dev/null -m 25 -w '%{{http_code}} %{{size_download}}B %{{time_total}}s' \"$u\" 2>&1)\"; \
         done < {} 2>&1",
        sh_quote(repos_file)
    )
}

/// 缺可执行文件的结构化结果：命令名 + 命中的那行原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingToolFailure {
    /// 缺的命令名（实测那条是 `git`）
    pub tool: String,
    /// 命中的那行原文，给用户当"第一条报错"
    pub line: String,
}

/// 认出"这台机器上没有某个可执行文件"。只认两种写法：
/// - Python：`FileNotFoundError: [Errno 2] No such file or directory: 'git'`（实测原文，
///   构建 `b20261203-213010-1af733`）。`subprocess.run` 找不到程序时**直接抛异常**，
///   跟 `check=` 无关 —— 上游 snapshots 的 `scripts/json_overview_image_info.py` 只考虑了
///   "不是 git 仓库"（returncode 非 0），没考虑"没有 git 这个程序"。
/// - shell：`bash: git: command not found`（`sh: 1: git: command not found` 同理）。
///
/// 为什么还要卡名字形状：`No such file or directory` 单独出现太常见，缺一个**数据文件**
/// （某个 `.ipk`、某个配置路径）也长这样。PATH 上找不到的东西一定是**裸命令名**，
/// 带 `/` 的是路径 → 那是缺文件，不是缺程序，不能报成"补个命令"。
pub fn missing_build_tool(lines: &[String]) -> Option<MissingToolFailure> {
    const PY_MARK: &str = "FileNotFoundError: [Errno 2] No such file or directory: '";
    const SH_MARK: &str = ": command not found";
    for l in lines {
        if let Some(rest) = l.split_once(PY_MARK).map(|x| x.1) {
            let name = rest.split('\'').next().unwrap_or("");
            if is_bare_command_name(name) {
                return Some(MissingToolFailure { tool: name.to_string(), line: l.trim().to_string() });
            }
        }
        if let Some(head) = l.split_once(SH_MARK).map(|x| x.0) {
            // `bash: git: command not found` → 最后一段冒号之前那个 token 就是命令名
            let name = head.rsplit(':').next().unwrap_or("").trim();
            if is_bare_command_name(name) {
                return Some(MissingToolFailure { tool: name.to_string(), line: l.trim().to_string() });
            }
        }
    }
    None
}

/// 裸命令名：只由命令常见字符组成、不含 `/`。
fn is_bare_command_name(s: &str) -> bool {
    !s.is_empty()
        && !s.contains('/')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+'))
}

/// 缺可执行文件的结论段。为什么单独写：这类失败**跟用户填的配置无关**（机型、选包、网络都对不上号），
/// 只给一段 Python traceback 的话，用户会去改一个本来没错的包名，或者怀疑自己选错机型。
pub fn missing_tool_conclusion(f: &MissingToolFailure, mode: BuilderMode) -> String {
    let tool = &f.tool;
    let pkg = envcheck::apt_pkg_for(tool);
    let fix = if mode == BuilderMode::Local {
        format!(
            "这个镜像里没带 `{tool}`：改 Dockerfile 运行层的 apt 清单（加 {pkg}）并重建镜像 —— \
             那一层末尾有一圈 `command -v` 自检，下次打镜像就会因为漏装直接失败。别在跑着的容器里现补：\
             这个容器没有 sudo，而且补上的东西一重建就没了"
        )
    } else {
        format!("在这台构建机上执行：sudo apt-get update && sudo apt-get install -y {pkg}")
    };
    // 体检清单里现在只有 `git` 这一条会在 make 里被脚本调起的命令；别的命令缺了就是新情况，
    // 不能假称"体检已经会拦"，那样用户会以为体检不可信。
    let probe_note = if tool == "git" {
        "体检（构建前那一步）已经把 `git` 当必需工具，缺它会在下载工具链之前就以 `missing_tool` 停住；\
         这次却走到了 make，说明用的镜像/构建机跟体检时不是同一台（最常见是镜像还没重建）。\n"
            .to_string()
    } else {
        format!(
            "体检的探测清单里现在没有 `{tool}`，所以只能在 make 的输出里认出来。\
             如果这条反复出现，就该把它加进体检清单（`build/envcheck.rs` 的 TOOLS_PROBE）。\n"
        )
    };
    format!(
        "这是**构建环境缺可执行文件**，不是你填的配置问题：与机型、选包、网络设置都无关，\
         改「包名」框或换机型都不会有用。\n\
         缺的命令：{tool}\n\
         为什么会挂在这里：这个命令是被 ImageBuilder 自己的脚本调起的（snapshots 上是写 profiles.json 的 \
         `scripts/json_overview_image_info.py` 调 `git rev-parse HEAD`）。Python 找不到可执行文件时直接抛 \
         `FileNotFoundError`，脚本崩 → 那个 make 目标失败 → 整条 `make image` 退出码非 0。\
         看到这段时镜像往往已经组完了，只是元数据那一步没走完，所以产物不可信、也没有跑 checksum。\n\
         补法：{fix}\n\
         {probe_note}补好环境后原样重跑即可，工具链缓存还在，不会再解压一次。"
    )
}

/// 判定顺序：缺可执行文件放在**网络抖动之前**。缺程序是确定性的，
/// 按"先判抖动再重跑"的老顺序会白跑约 3.5 分钟才得到同一个错（实测那次就是 1796304610 → 1796304822）。
pub fn classify_image_failure(lines: &[String], requested: &[String]) -> ImageFailure {
    if let Some(m) = missing_build_tool(lines) {
        return ImageFailure::MissingTool(m);
    }
    if let Some(sig) = transient_signal(lines) {
        return ImageFailure::Transient(sig);
    }
    match solver_failure(lines, requested) {
        // 缺包优先于互斥：apk 两件事用同一句标题，先判缺包才不会把“仓库里压根没这个包”
        // 说成“你自己选了两个互斥包”
        Some(f) => ImageFailure::Solver(f),
        None => match conflict_failure(lines) {
            Some(c) => ImageFailure::Conflict(c),
            None => ImageFailure::Plain,
        },
    }
}

/// 依赖解不开的结构化结果（从 `make image` 输出里抽出来）。
///
/// 为什么要拆成结构体而不只给一段文本：这三类信息的**处置方式不同** ——
/// 缺的包如果是用户自己加的，那是“这个包在这个版本下不存在”；
/// 如果是机型默认包（`procd-ujail`、`mtd`），那是上游快照仓库自己对不上，用户改不了。
/// 不分开的话两种情况只能给同一句“装不上”，用户会去改一个本来没错的包名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SolverFailure {
    /// 缺的包（按出现顺序、去重）
    pub missing: Vec<String>,
    /// 依赖它们的包（已去掉版本号）
    pub required_by: Vec<String>,
    /// `required_by` 里“是用户主动加的”那部分（官方可选包 + 第三方包）
    pub requested_involved: Vec<String>,
    /// 给用户看的原文那一段
    pub block: String,
}

impl SolverFailure {
    /// 是不是“全是机型默认包在挂”——也就是用户改包名也修不好的那种。
    pub fn only_factory_packages(&self) -> bool {
        self.requested_involved.is_empty()
    }
}

/// 从 `make image` 输出里认出“依赖解不开”并把缺什么、谁依赖它抽出来。
/// `requested` 是用户选的官方包 + 第三方包名（用来判定“这不是你加的包”）。
///
/// 不靠正则 crate，只靠两个包管理器各自固定的写法（都是实测原文）：
/// - apk 3.x：`ERROR: unable to select packages:` / `  libubox20261103 (no such package):` /
///   `    required by: procd-ujail-2026.11.03~fb611687-r2[libubox20261103]`（后续行只是缩进对齐）
/// - opkg：` * pkg_hash_check_unresolved: cannot find dependency libubox20240329 for block-mount` /
///   ` * satisfy_dependencies_for: Cannot satisfy the following dependencies for automount:`
pub fn solver_failure(lines: &[String], requested: &[String]) -> Option<SolverFailure> {
    let head = lines.iter().position(|l| SOLVER_MARKS.iter().any(|m| l.contains(m)))?;
    let block = solver_block(lines, head)?;

    let mut missing: Vec<String> = Vec::new();
    let mut required_by: Vec<String> = Vec::new();
    // apk 把多个依赖方写成多行：第一行带 `required by:`，后面的只缩进对齐。
    // 不记这个状态就会漏掉后面的（实测 `mtd-29[libubox20261103]` 就是这么没的）。
    let mut in_required_by = false;
    // 扫描整段（包括标题后面的部分），碰到 make 记账行就停
    for l in lines[head..].iter().take_while(|l| !l.trim().starts_with("make")) {
        let t = l.trim();
        // apk：“缺的包名”在这一行开头
        if t.contains("(no such package)") {
            push_unique(&mut missing, t.split_whitespace().next().unwrap_or("").trim_matches(':'));
            in_required_by = false;
            continue;
        }
        // apk：“谁要它”在 `required by:` 后面，后面可能跟好几个（每个一行）
        if let Some(rest) = t.strip_prefix("required by:").or_else(|| t.split_once("required by:").map(|(_, r)| r)) {
            in_required_by = true;
            for tok in rest.split_whitespace() {
                let name = tok.split('[').next().unwrap_or(tok);
                push_unique(&mut required_by, &strip_pkg_version(name));
            }
            continue;
        }
        if in_required_by && t.contains('[') {
            for tok in t.split_whitespace() {
                let name = tok.split('[').next().unwrap_or(tok);
                push_unique(&mut required_by, &strip_pkg_version(name));
            }
            continue;
        }
        in_required_by = false;
        // opkg：一行里同时有缺的包与依赖方
        if let Some(rest) = t.split_once("cannot find dependency ").map(|(_, r)| r) {
            if let Some((dep, user)) = rest.split_once(" for ") {
                push_unique(&mut missing, dep.trim().trim_end_matches('.'));
                push_unique(&mut required_by, &strip_pkg_version(user.trim().trim_end_matches('.')));
            }
        }
        // opkg：“Cannot satisfy the following dependencies for X:” → 依赖方是 X，
        // 下面几行 ` * NAME`（不带冒号、不带下划线）就是缺的包
        if let Some(user) = t
            .split_once("dependencies for ")
            .map(|(_, r)| r.trim().trim_end_matches(':'))
        {
            push_unique(&mut required_by, &strip_pkg_version(user));
        } else if t.starts_with("* ") && !t.contains(':') && !t.contains('_') {
            push_unique(&mut missing, t[2..].trim());
        }
    }

    if missing.is_empty() && required_by.is_empty() {
        return None;
    }
    let requested_involved = required_by
        .iter()
        .filter(|pkg| provides(requested, pkg) || requested.iter().any(|r| r == *pkg))
        .cloned()
        .collect();
    Some(SolverFailure { missing, required_by, requested_involved, block })
}

/// `procd-ujail-2026.11.03~fb611687-r2` → `procd-ujail`；`mtd-29` → `mtd`；`libc` 不动。
/// 划分点只能是“减号紧跟数字”：按第一个减号切会把 `procd-ujail` 自身切碎。
fn strip_pkg_version(s: &str) -> String {
    let bytes = s.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'-' && bytes.get(i + 1).is_some_and(|n| n.is_ascii_digit()) {
            return s[..i].to_string();
        }
    }
    s.to_string()
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    let s = s.trim();
    if !s.is_empty() && !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// “依赖解不开”的结论部分（接在报错块后面）。
///
/// 关键区分：挂的是**机型默认包**（`procd-ujail`、`mtd` 这种）还是**用户自己加的包**。
/// 前者是上游官方仓库自己对不上，用户改包名、重试都没用（实测重试也是同样报错），
/// 不说清楚的话他会去改一个本来没错的配置。
/// `freshness` 是 [`super::index_fresh`] 测到的两个包索引日期，有就一并写进去（第 7 步接上）。
pub fn solver_conclusion(f: &SolverFailure, freshness: Option<&str>) -> String {
    let mut out = String::new();
    out.push_str(&format!("缺的包：{}", f.missing.join("、")));
    if !f.required_by.is_empty() {
        out.push_str(&format!("；依赖它们的是：{}", f.required_by.join("、")));
    }
    out.push('\n');
    if f.only_factory_packages() {
        out.push_str("这些是机型默认包，不是你加的包 —— 它们在官方仓库里依赖的库在包索引里不存在，属于上游仓库自己对不上（重跑不会变好，改包名也修不了）。");
    } else {
        out.push_str(&format!("这里涉及你加的包：{} —— 先确认这些包在该版本下真的存在。", f.requested_involved.join("、")));
    }
    if let Some(fresh) = freshness {
        out.push('\n');
        out.push_str(fresh);
    }
    out
}

/// 包互斥（apk 的 `conflicts:` 写法）的结构化结果。
///
/// 为什么要与“依赖解不开”分家：两者处置完全相反 —— `packages_unresolvable` 多半是上游索引不同期，
/// 用户改不了、只能等；互斥是“你加的这批包里有两个不能共存”，改一个填法就能成。
/// 不分的后果（实测 2026-12-01 构建 b20261201-153243-6abe9f）：只有 `make_image_failed` + 一段 apk 原文，
/// 看不出来是用户自己那条第三方包归档里同时放了 `mihomo-alpha` 与 `mihomo-meta`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictFailure {
    /// 互相冲突的包（已去版本、按出现顺序去重）
    pub pkgs: Vec<String>,
    /// 它们争的（虚拟）包名：`[...]` 里 `=` 左边那个，例：`mihomo`
    pub virtuals: Vec<String>,
    /// 给用户看的原文那一段
    pub block: String,
}

/// apk 互斥段的边界：make 记账行、第二个 `ERROR:`、空行都算结束。
/// 与 [`solver_block`] 分开写是因为互斥那段实测有 8~9 行，限 8 行会切掉第二个包那一组。
fn conflict_segment(lines: &[String], from: usize) -> Vec<String> {
    const MAX_LINES: usize = 14;
    let mut out = vec![lines[from].trim().to_string()];
    for l in lines[from + 1..].iter() {
        let t = l.trim();
        if out.len() >= MAX_LINES
            || t.is_empty()
            || t.starts_with("make")
            || t.starts_with("*** [")
            || t.contains("ERROR:")
        {
            break;
        }
        out.push(t.to_string());
    }
    out
}

/// 从 `make image` 输出里认出“包互斥”。实测原文（25.12.2 x86_64 + nikki 归档）：
///
/// ```text
/// ERROR: unable to select packages:
///   mihomo-alpha-2026.08.16:
///     conflicts: mihomo-meta-1.19.32[mihomo=2026.08.16]
///     satisfies: world[mihomo-alpha]
///                nikki-2026.10.10-r1[mihomo]
///   mihomo-meta-1.19.32:
///     conflicts: mihomo-alpha-2026.08.16[mihomo=1.19.32]
/// ```
///
/// 标题行与“包不存在”是同一句（`unable to select packages:`），所以**必须看到 `conflicts:` 才算互斥**；
/// 否则一次缺包会被报成互斥，用户会去改一个本来没错的白名单。
/// 24.10 的 opkg 冲突写法没有实测原文，这里不猜：认不出就仍然落 `make_image_failed` 把原文交出去。
pub fn conflict_failure(lines: &[String]) -> Option<ConflictFailure> {
    let head = lines.iter().position(|l| l.contains("unable to select packages"))?;
    let seg = conflict_segment(lines, head);
    if !seg.iter().any(|l| l.starts_with("conflicts:")) {
        return None;
    }
    let mut pkgs: Vec<String> = Vec::new();
    let mut virtuals: Vec<String> = Vec::new();
    // apk 先打一行候选包 `xxx-<版本>:`，再打它的 conflicts:/satisfies:
    let mut candidate: Option<String> = None;
    for raw in seg.iter().skip(1) {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix("conflicts:") {
            if let Some(c) = candidate.take() {
                push_unique(&mut pkgs, &c);
            }
            for tok in rest.split_whitespace() {
                let (name, bracket) = match tok.split_once('[') {
                    Some((n, b)) => (n, Some(b)),
                    None => (tok, None),
                };
                let name = name.trim_end_matches(',');
                if !name.is_empty() {
                    push_unique(&mut pkgs, &strip_pkg_version(name));
                }
                if let Some(b) = bracket {
                    let v = b.trim_start_matches('[').split(['=', ']']).next().unwrap_or("").trim();
                    if !v.is_empty() {
                        push_unique(&mut virtuals, v);
                    }
                }
            }
        } else if t.ends_with(':') && !t.contains(' ') {
            candidate = Some(strip_pkg_version(t.trim_end_matches(':')));
        }
    }
    if pkgs.len() < 2 {
        return None;
    }
    Some(ConflictFailure { pkgs, virtuals, block: seg.join("\n") })
}

/// 互斥的结论段：点名谁和谁打架、争什么、下一步改哪一格。
/// `thirdparty` 是本次要烘进固件的第三方包名（已经按「包名」白名单收窄过）。
pub fn conflict_conclusion(f: &ConflictFailure, thirdparty: &[String]) -> String {
    let mut out = String::new();
    out.push_str(&format!("互斥的包：{}", f.pkgs.join("、")));
    if !f.virtuals.is_empty() {
        out.push_str(&format!(
            "；它们都提供 {}，又互相 conflicts —— 同时要求安装时 apk 没有解，重跑多少次结果都一样",
            f.virtuals.join("、")
        ));
    }
    out.push('\n');
    let mine: Vec<&String> = thirdparty.iter().filter(|p| f.pkgs.iter().any(|c| c == *p)).collect();
    if mine.len() >= 2 {
        out.push_str(&format!(
            "下一步：{} 都来自你加的第三方包（本次要烘进固件的第三方包名：{}）。\
             在那条第三方包的「包名」框里只留其中一个（多个用空格或逗号分隔），把互斥的另一个去掉；\
             没选中的包文件仍会留在 ImageBuilder 的本地仓库里，真当依赖用时 apk 会自己挑一个。",
            mine.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("、"),
            thirdparty.join(" ")
        ));
    } else {
        out.push_str(&format!(
            "下一步：互斥的两个包不全在第三方包名单里（本次第三方包名：{}），光改「包名」框不一定能解；\
             先从可选包里去掉其中一个，或换个版本试试。",
            if thirdparty.is_empty() { "无".to_string() } else { thirdparty.join(" ") }
        ));
    }
    out
}

/// 一次构建要用的"不能落库的输入"（root 明文、PPPoE 口令）放这儿。
#[derive(Default)]
pub struct SecretVault {
    map: RwLock<HashMap<String, BuildSpec>>,
}

impl SecretVault {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn put(&self, build_id: &str, spec: BuildSpec) {
        self.map.write().expect("口令表中毒").insert(build_id.to_string(), spec);
    }
    /// 取出并删除：口令只允许被用一次，构建一结束内存里就不留痕。
    pub fn take(&self, build_id: &str) -> Option<BuildSpec> {
        self.map.write().expect("口令表中毒").remove(build_id)
    }
    pub fn forget(&self, build_id: &str) {
        self.map.write().expect("口令表中毒").remove(build_id);
    }
    pub fn len(&self) -> usize {
        self.map.read().expect("口令表中毒").len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 流水线失败：阶段 + 稳定 code + 可读详情（会原样进 `builds.err_code/err_text`）。
#[derive(Debug, Clone)]
pub struct Fail {
    pub stage: &'static str,
    pub code: String,
    pub text: String,
}

impl Fail {
    fn new(stage: &'static str, code: impl Into<String>, text: impl Into<String>) -> Self {
        Self { stage, code: code.into(), text: text.into() }
    }
    /// 统一的"命令失败"三段式。契约要求 make image 失败时必须能看出
    /// 哪一步 / 实际命令 / 第一条报错 —— 其他阶段的命令失败也照这个格式来。
    fn command(stage: &'static str, code: &str, cmd: &str, first_problem: &str, exit: i32) -> Self {
        Self::new(
            stage,
            code,
            format!("{stage} 失败（退出码 {exit}）\n执行的命令：{cmd}\n第一条报错：{first_problem}"),
        )
    }
    fn internal(stage: &'static str, e: impl std::fmt::Display) -> Self {
        Self::new(stage, "internal_error", e.to_string())
    }
}

/// 需要清理的东西。各阶段边跑边填，收尾时不管成败都清一遍。
#[derive(Default)]
struct Cleanup {
    /// 本次上传进 `<IB>/packages` 的包与生成的索引 —— 只是**数据**，收尾当「本次上传名单」
    /// 喂给 `toolchain::purge_shared_ib_state`（它不看官方清单照删，前缀断言锁在 IB 根）
    deployed: Option<repo::Deployed>,
    /// 远端本次构建目录 `<workdir>/builds/<id>`
    build_dir: Option<String>,
    /// 本次用的那份共享 ib/ 缓存（收尾要按官方清单清它，见 `toolchain::purge_shared_ib_state`）
    ib: Option<toolchain::IbRef>,
    /// 开头清掉的残留（本次构建“继承”到的脏缓存）
    purge_before: Option<toolchain::Purged>,
    /// 收尾清掉的残留（本次构建留下的）
    purge_after: Option<toolchain::Purged>,
}

/// 真正干活的作业，由 [`queue`] 的 worker 串行调用。
///
/// **每条构建新建一份**（以前它是进程级单例，`cfg`/`runner` 在启动时被烤死：
/// 页面切成 ssh，构建仍在本容器里跑）。配置快照与执行器都由 [`BuildRunner`] 在开跑那一刻注入。
pub struct BuildJob {
    pub cfg: Config,
    pub db: Db,
    pub meta: Arc<MetaService>,
    pub runner: Arc<dyn Runner>,
    pub buses: events::BusRegistry,
    pub secrets: Arc<SecretVault>,
}

/// 给队列用的薄壳：只存共享的 Arc，**每条构建开跑那一刻**取一次配置快照、现造执行器，
/// 再委托给新建的 `BuildJob`。
///
/// 这条同时满足两件事：
/// 1. **正在跑的构建行为固定**：整条流水线（含清理阶段）用的是开跑时那份配置和
///    它自己那条连接，不会出现「用新机器的连接去删旧机器上的构建目录 → 旧机器残留
///    第三方包 → 下次复用同一 IB 缓存的构建把别人的包烘进固件」；
/// 2. **改设置从下一条起效**（builder_mode、jobs、缓存上限、保留个数…）。
pub struct BuildRunner {
    pub db: Db,
    pub meta: Arc<MetaService>,
    pub runtime: Arc<Runtime>,
    pub buses: events::BusRegistry,
    pub secrets: Arc<SecretVault>,
}

#[async_trait]
impl queue::Job for BuildRunner {
    async fn run(&self, build_id: &str) -> queue::JobOutcome {
        let cfg = self.runtime.cfg(); // 开跑那一刻取一次快照，中途不再读
        let job = BuildJob {
            cfg: cfg.clone(),
            db: self.db.clone(),
            meta: self.meta.clone(),
            runner: make_runner(&cfg),
            buses: self.buses.clone(),
            secrets: self.secrets.clone(),
        };
        job.run_inner(build_id).await
    }
}

/// 一次收尾的保留策略做了什么（进日志与摘要，不参与构建结论）。
#[derive(Default)]
struct RetentionRun {
    /// 要发到 SSE 的行（人话）
    lines: Vec<String>,
    /// 产物被清掉的 build id
    pruned: Vec<String>,
    /// 被 LRU 删掉的 ib/ 组合目录
    ib_deleted: Vec<String>,
}

impl BuildJob {
    /// 跑一整条构建（含收尾清理与保留策略）。由 [`BuildRunner`] 在专属实例上调用。
    pub async fn run_inner(&self, build_id: &str) -> queue::JobOutcome {
        let mut cleanup = Cleanup::default();
        let outcome = self.attempt(build_id, &mut cleanup).await;
        // 清理永远跑；清理失败只发 warn，不能盖掉真正的构建结论
        let residue = self.cleanup(build_id, &mut cleanup).await;
        // 保留策略（task-2.8）：本地产物留最近 N 个、ib/ 超上限按 LRU 删。
        // 放在总线还挂着的时候做，否则"删了哪些、释放多少"用户完全看不见。
        let retention = self.retention().await;
        if let Some(bus) = self.buses.get(build_id) {
            for what in &residue {
                bus.warn(STAGE_CLEAN, &warn::residue_left(what));
            }
            for l in &retention.lines {
                bus.info(STAGE_CLEAN, l.clone());
            }
            bus.flush().await;
        } else {
            // 起步就失败的构建（load_spec 之前就挂了）没有总线，这几句别丢
            for what in &residue {
                tracing::warn!(build = %build_id, "残留没删干净：{}", what);
            }
            for l in &retention.lines {
                tracing::info!(build = %build_id, "{l}");
            }
        }
        self.buses.detach(build_id);

        let mut patch = serde_json::Map::new();
        if !residue.is_empty() {
            patch.insert("residue_left".into(), json!(residue));
        }
        if !retention.pruned.is_empty() {
            patch.insert("artifacts_pruned".into(), json!(retention.pruned));
        }
        if !retention.ib_deleted.is_empty() {
            patch.insert("ib_evicted".into(), json!(retention.ib_deleted));
        }
        // 共享 ImageBuilder 缓存的残留清理结果（开头 + 收尾）：摘要里留下计数，
        // 否则“上一次被杀的构建到底有没有污染这一次”事后无法回答。
        let had_purge = cleanup.purge_before.is_some() || cleanup.purge_after.is_some();
        let before = cleanup.purge_before.take().unwrap_or_default();
        let after = cleanup.purge_after.take().unwrap_or_default();
        if had_purge {
            patch.insert("ib_packages_purged".into(), json!(before.packages.len() + after.packages.len()));
            patch.insert("ib_index_refreshed".into(), json!(before.indexes.len() + after.indexes.len()));
            patch.insert("ib_rootfs_purged".into(), json!(before.root_dirs.len() + after.root_dirs.len()));
            if !(before.packages.is_empty()
                && before.root_dirs.is_empty()
                && after.packages.is_empty()
                && after.root_dirs.is_empty())
            {
                patch.insert(
                    "ib_purge_detail".into(),
                    json!({
                        "before_packages": before.packages,
                        "before_rootfs_dirs": before.root_dirs,
                        "after_packages": after.packages,
                        "allowlist_missing": before.allowlist_missing || after.allowlist_missing,
                    }),
                );
            }
        }
        if !patch.is_empty() {
            let _ = self.merge_summary(build_id, Value::Object(patch)).await;
        }
        match outcome {
            Ok(_) => queue::JobOutcome::succeeded(),
            Err(f) => queue::JobOutcome::failed(f.code, f.text),
        }
    }
}

impl BuildJob {
    /// 跑保留策略。任何一步失败都只发一行日志，**不改变构建结论**：
    /// 固件都做出来了却因为"腾磁盘没成功"被标成失败，是最难向用户解释的失败。
    async fn retention(&self) -> RetentionRun {
        let mut r = RetentionRun::default();
        match retention::prune_local(&self.cfg, &self.db, self.cfg.keep_build_artifacts).await {
            Ok(p) => {
                if !p.deleted.is_empty() {
                    r.lines.push(format!(
                        "本地产物按保留策略清理：删掉 {} 个较早构建的固件文件（释放 {}）；构建记录与日志保留，需要文件请重新构建",
                        p.deleted.len(),
                        human_bytes(p.freed)
                    ));
                    r.pruned = p.deleted;
                }
                for f in &p.failed {
                    r.lines.push(format!("[retention_local_failed] 本地产物没删干净：{f}"));
                }
            }
            Err(e) => r.lines.push(format!("[retention_local_failed] 本地产物保留策略没跑成：{}", e.message())),
        }
        let limit = self.cfg.ib_max_gb.saturating_mul(1024 * 1024 * 1024);
        match retention::evict_ib(&*self.runner, &self.cfg.ib_cache_dir, limit).await {
            Ok((deleted, freed)) if !deleted.is_empty() => {
                let total = retention::ib_total(&*self.runner, &self.cfg.ib_cache_dir)
                    .await
                    .unwrap_or(freed);
                r.lines.push(retention::describe_ib(&deleted, freed, total.max(freed)));
                r.ib_deleted = deleted;
            }
            Ok(_) => {}
            Err(e) => r.lines.push(format!("[retention_ib_failed] ib/ 缓存上限检查没跑成（磁盘可能继续涨）：{e}")),
        }
        r
    }

    async fn attempt(&self, build_id: &str, cleanup: &mut Cleanup) -> Result<Value, Fail> {
        let started = std::time::Instant::now();
        let (source, plain, full) = match self.load_spec(build_id).await {
            Ok(v) => v,
            Err(f) => {
                // 这时日志总线还没建起来，只能写库 + tracing：别留下"一条日志都没有的失败"
                tracing::error!(build = %build_id, code = %f.code, "构建起步就失败：{}", f.text);
                let g = self.db.lock().await;
                let _ = g.execute(
                    "UPDATE builds SET err_code=?2, err_text=?3 WHERE id=?1 AND status='running'",
                    params![build_id, f.code, f.text],
                );
                return Err(f);
            }
        };

        // 脱敏用**完整** spec：库里那份已经没有口令了，拿它建 Redactor 等于不打码
        let bus = events::EventBus::new(build_id, self.db.clone(), events::Redactor::from_spec(&full));
        self.buses.attach(build_id, &bus);
        let sink: Arc<dyn Progress> = Arc::new(bus.clone());

        let result = self.stages(build_id, source, &plain, &full, &bus, &sink, cleanup, started).await;

        // 日志必须先于状态落库，否则用户看到"已失败"却看不到最后几行。
        // 这里**不 detach**：run() 收尾还要往这条总线发"清理与保留策略做了什么"，
        // 提前 detach 会让那些行静默丢掉（原先 residue 告警就只进了摘要、日志里看不到）。
        bus.flush().await;
        self.secrets.forget(build_id);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn stages(
        &self,
        build_id: &str,
        source: Source,
        plain: &BuildSpec,
        full: &BuildSpec,
        bus: &events::EventBus,
        sink: &Arc<dyn Progress>,
        cleanup: &mut Cleanup,
        started: std::time::Instant,
    ) -> Result<Value, Fail> {
        let build_dir = format!("{}/builds/{}", self.cfg.workdir.trim_end_matches('/'), build_id);
        cleanup.build_dir = Some(build_dir.clone());

        // ── 1. 体检 ────────────────────────────────────────────────
        // 第一行日志就把源写清楚：两个源的版本号完全相同，
        // 只写「开始构建 24.10.7 ath79/generic」的话，事后根本分不清是哪一站做的
        self.enter(
            build_id,
            bus,
            STAGE_ENV,
            &format!(
                "开始构建（{label} {version} {target}/{subtarget}，先体检{where_}）",
                label = source.label(),
                version = plain.version,
                target = plain.target,
                subtarget = plain.subtarget,
                where_ = BuilderMode::where_label(self.cfg.builder_mode),
            ),
        )
        .await?;
        // ── 1b. 「根文件系统底盘」兜底（必须在下载工具链之前）──────────
        // 勾了 ISO / qcow2 / vdi / vmdk / vhdx 或本机型真门控的整盘引导，但 squashfs / ext4
        // 一档都没勾 = 没有 `root.<fs>` 底盘，必然零产物而 `make image` 退出码 0
        // （现场 b20261204-102121-a8717d）。提交校验（`spec::check`）已拦这条，这里兜的是
        // 绕过前端的入口：老配方 / 老草稿 / 直接 POST `/api/builds`，以及已在队列里的历史 spec
        // （它们不会重跑 `check()`）。放在这一步是刻意的：下载工具链最贵（实测 47.9 MB，慢线 40 分钟起）。
        if imagefmt::needs_rootfs_base(&full.image_formats, &plain.target) {
            return Err(Fail::new(STAGE_ENV, "image_format_needs_rootfs", imagefmt::NEEDS_ROOTFS_MESSAGE));
        }
        // 官方包索引预检：必须在下载工具链**之前**。那一步最贵（实测 47.9 MB，慢线 40 分钟起），
        // 而两侧索引不同期几乎必挂在最后的装包上 —— 先比两个表头就能避开整轮白跑。
        let fresh = index_fresh::probe(&self.meta, source, &self.cfg, &plain.version, &plain.target, &plain.subtarget).await;
        let idx = match &fresh {
            Some(f) => envcheck::IndexCheck::Done(f),
            None => envcheck::IndexCheck::Skipped(
                "查不到这个机型的 arch_packages，没法比较 target / arch 两侧的包索引",
            ),
        };
        let report = envcheck::run(source, &self.cfg, &*self.runner, idx).await;
        for it in &report.items {
            let fix = it.fix.as_deref().map(|f| format!("（修法：{f}）")).unwrap_or_default();
            let line = format!("[{}] {}：{}{fix}", it.key, it.title, it.detail);
            let level = match it.status {
                envcheck::CheckStatus::Ok | envcheck::CheckStatus::Skipped => Level::Info,
                envcheck::CheckStatus::Error => Level::Error,
                envcheck::CheckStatus::Fixed | envcheck::CheckStatus::Warn | envcheck::CheckStatus::Info => Level::Warn,
            };
            bus.emit(level, STAGE_ENV, &line, None);
        }
        if !report.ok {
            let first = report
                .items
                .iter()
                .find(|i| i.status == envcheck::CheckStatus::Error)
                .map(|i| format!("{}：{}{}", i.title, i.detail, i.fix.as_deref().map(|f| format!("（修法：{f}）")).unwrap_or_default()))
                .unwrap_or_else(|| "见上面体检明细".to_string());
            return Err(Fail::new(STAGE_ENV, "env_check_failed", format!("{}体检没通过：{first}", BuilderMode::where_label(self.cfg.builder_mode))));
        }
        if report.summary.fixed > 0 {
            bus.warn_line(STAGE_ENV, "env_fixed", format!("本次体检自动修了 {} 项（见上面明细）", report.summary.fixed));
        }
        // 带机器可读码的告警：前端按 code 分支，不靠文案匹配（docs/api.md 的约定）。
        // 这里**不中断**：两侧不同期不一定真的对不上（只装依赖自洽的包仍可能成功），
        // 但能让用户在下载工具链之前就知道这次为什么可能挂。
        if let Some(f) = &fresh {
            if f.skewed {
                bus.warn_line(STAGE_ENV, "repo_index_skew", format!("官方包索引可能不一致：{}", f.detail));
            }
        }

        // ── 2. 工具链 ──────────────────────────────────────────────
        self.enter(build_id, bus, STAGE_IB, "准备 ImageBuilder 工具链").await?;
        // 工具链从这个源下载（sha256sums 里的包名两边不同：immortalwrt-imagebuilder-… / openwrt-imagebuilder-…）
        let http = self.meta.http_for(source);
        let ib = toolchain::prepare(source, &self.cfg, &http, &*self.runner, &plain.version, &plain.target, &plain.subtarget, sink.as_ref())
            .await
            .map_err(|e| Fail::new(STAGE_IB, "toolchain_failed", e.to_string()))?;
        {
            let g = self.db.lock().await;
            g.execute("UPDATE builds SET ib_key=?2 WHERE id=?1", params![build_id, ib.key])
                .map_err(|e| Fail::internal(STAGE_IB, e))?;
        }
        bus.info(STAGE_IB, format!("工具链就绪：{}（{}）", ib.key, if ib.reused { "复用缓存，未重新下载" } else { "本次新下载" }));

        // ── 2b. 把这份共享缓存恢复到“接近刚解压”的状态 ───────────────
        // 为什么开头也要清：被 SIGKILL / 断电 / 重启时收尾不会跑，`<IB>/packages/` 里可能
        // 躺着上一条构建的第三方包（会被当成包源装进镜像），`build_dir/target-*/root-*` 里
        // 可能躺着半截 rootfs（下一次 make 会在 `rm -rf $(TARGET_DIR)` 上挂在 `Directory not empty`）。
        // 机制与“不得删 linux-*”的理由见 `build::toolchain::purge_shared_ib_state`。
        // 「本次上传名单」开头传空：这一次放的东西还不存在，这次只按官方清单补上一次的锅。
        cleanup.ib = Some(ib.clone());
        match toolchain::purge_shared_ib_state(&*self.runner, &ib.dir, &ib.root, &[]).await {
            Ok(p) => {
                if p.allowlist_missing {
                    bus.warn_line(
                        STAGE_IB,
                        "ib_packages_not_purged",
                        format!(
                            "{}（缺官方包清单，不感清残留包，免得把预置包删掉）",
                            toolchain::describe_purge(&p)
                        ),
                    );
                } else {
                    bus.info(STAGE_IB, toolchain::describe_purge(&p));
                }
                cleanup.purge_before = Some(p);
            }
            Err(e) => bus.warn_line(
                STAGE_IB,
                "ib_purge_failed",
                format!("清理共享 ImageBuilder 缓存没跑成：{e}（本次继续，但可能看到上一轮残留的包或半截 rootfs）"),
            ),
        }

        // ── 3. 配置注入 ────────────────────────────────────────────
        self.enter(build_id, bus, STAGE_OVERLAY, "注入配置（镜像格式 → uci-defaults）").await?;
        // 3a. 镜像格式：改写 <IB 根>/.config 的 10 个开关（工具预检 + 整块重写 + 回读）。
        // 必须在 make image 之前：命令行传 CONFIG_* 进不去（`image:` 目标 unset MAKEFLAGS），
        // 唯一可靠做法就是改文件。机制与三态语义见 build/imagefmt.rs 模块头。
        let image_formats_effective = imagefmt::apply(
            &*self.runner,
            &ib.dir,
            &ib.root,
            &full.target,
            &full.image_formats,
            bus,
            STAGE_OVERLAY,
        )
        .await
        .map_err(|e| Fail::new(STAGE_OVERLAY, e.code, e.text))?;
        // 3b. uci-defaults（网络 / 口令等）
        let root_pw_hash = if full.root_password.is_empty() {
            bus.info(STAGE_OVERLAY, "未填 root 口令：保持固件出厂状态");
            None
        } else {
            let hash = overlay::hash_root_password(&*self.runner, &build_dir, &full.root_password)
                .await
                .map_err(|e| Fail::new(STAGE_OVERLAY, "overlay_failed", e.to_string()))?;
            {
                let g = self.db.lock().await;
                g.execute("UPDATE builds SET root_pw_hash=?2 WHERE id=?1", params![build_id, hash])
                    .map_err(|e| Fail::internal(STAGE_OVERLAY, e))?;
            }
            bus.info(
                STAGE_OVERLAY,
                format!(
                    "root 口令已在{}上算成 crypt 哈希（$6$…），命令行、日志和数据库里都没有明文",
                    BuilderMode::where_label(self.cfg.builder_mode)
                ),
            );
            Some(hash)
        };
        let ov = overlay::render(full, root_pw_hash.as_deref());
        for w in warn::from_overlay_warnings(&ov.warnings) {
            bus.warn(STAGE_OVERLAY, &w);
        }
        let script_path = format!("{build_dir}/overlay/{}", overlay::SCRIPT_REL_PATH);
        self.runner
            .write_text(&script_path, &ov.script)
            .await
            .map_err(|e| Fail::new(STAGE_OVERLAY, "overlay_failed", format!("写入配置脚本失败：{e}")))?;
        let sections = if ov.sections.is_empty() { "无（全部沿用出厂配置）".to_string() } else { ov.sections.join("、") };
        bus.info(STAGE_OVERLAY, format!("已生成 {script_path}（生效段落：{sections}）"));

        // ── 4. 第三方包 ────────────────────────────────────────────
        let mut thirdparty: Vec<String> = Vec::new();
        // 已放进 <IB>/packages/、但本次不要求装进固件的名字（靠依赖才会被挑走）
        let mut thirdparty_in_repo: Vec<String> = Vec::new();
        // 本次从下载缓存拿到的是哪些 URL（进摘要：回答“这次为什么没走网络、用的哪天的文件”）
        let mut thirdparty_cached: Vec<String> = Vec::new();
        // 被缓存体积上限（LRU）删掉的条目数
        let mut repo_cache_pruned: usize = 0;
        if full.thirdparty.is_empty() {
            self.enter(build_id, bus, STAGE_REPO, "没有第三方包，跳过").await?;
        } else {
            self.enter(build_id, bus, STAGE_REPO, &format!("准备 {} 个第三方包来源", full.thirdparty.len())).await?;
            let dirs = repo::RepoDirs::new(&build_dir, &ib.root);
            repo::prepare_dirs(&*self.runner, &dirs).await.map_err(repo_fail)?;
            // 下载缓存（`<workdir>/repo-cache/`）：同一条 URL 上次下过就直接复用。
            // 只看 URL、不看上游内容变没变（取舍见 `build::repo` 下载缓存一节），所以日志必须
            // 把命中文件的 sha256 与缓存时间写出来；要强制重下就勾页面上那个开关。
            let cache = repo::cache_dir(&self.cfg.workdir);
            if full.thirdparty_refresh {
                bus.info(
                    STAGE_REPO,
                    "已按要求跳过第三方包下载缓存：本次每条来源都重新下载（新文件仍会写回缓存）",
                );
            }
            for (i, tp) in full.thirdparty.iter().enumerate() {
                bus.info(STAGE_REPO, format!("处理「{}」：{}", tp.name, tp.url));
                let f = repo::fetch(&*self.runner, &dirs, &cache, &tp.url, i, full.thirdparty_refresh)
                    .await
                    .map_err(repo_fail)?;
                if f.from_cache {
                    thirdparty_cached.push(tp.url.clone());
                }
                bus.info(STAGE_REPO, format!("已获取 {}（{}，{}）", base_name(&f.path), f.note, human_bytes(f.size)));
                if let Some(w) = &f.warn {
                    bus.warn_line(STAGE_REPO, "repo_cache_note", w.clone());
                }
                if repo::classify(&tp.url) == repo::ArtifactKind::Archive {
                    // 按来源分目录解包：两个归档里有同名成员时不得互相覆盖
                    let ud = dirs.source_unpacked(i);
                    self.runner
                        .mkdir_p(&ud)
                        .await
                        .map_err(|e| run_fail(STAGE_REPO, &e))?;
                    repo::unpack_into(&*self.runner, &ud, &f.path).await.map_err(repo_fail)?;
                    bus.info(STAGE_REPO, format!("已解包 {}", base_name(&f.path)));
                }
            }
            // 缓存体积上限：不拦的后果是构建机磁盘被历史包涨满，下一次 make image 中途挂在
            // `No space left on device`（报错与“第三方包缓存”看着毫无关系）
            let limit = self.cfg.repo_cache_max_gb.saturating_mul(1024 * 1024 * 1024);
            match repo::cache_prune(&*self.runner, &cache, limit).await {
                Ok((deleted, freed, total)) if !deleted.is_empty() => {
                    repo_cache_pruned = deleted.len();
                    bus.warn_line(
                        STAGE_REPO,
                        "repo_cache_pruned",
                        repo::describe_cache_prune(&deleted, freed, total, limit),
                    );
                }
                Ok(_) => {}
                Err(e) => bus.warn_line(
                    STAGE_REPO,
                    "repo_cache_prune_failed",
                    format!("第三方包缓存体积检查没跑成（磁盘可能继续涨）：{e}"),
                ),
            }
            let mut entries = Vec::new();
            for dir in [&dirs.dl, &dirs.unpacked] {
                entries.extend(repo::list_tree(&*self.runner, dir).await.map_err(repo_fail)?);
            }
            let scan = repo::require_packages(repo::scan_entries(&entries), STAGE_REPO).map_err(repo_fail)?;
            for s in &scan.symlinks {
                bus.warn_line(STAGE_REPO, "symlink_skipped", format!("跳过符号链接 {}（不跟随，防止它指向系统文件）", s.path));
            }
            for big in &scan.too_large {
                bus.warn_line(STAGE_REPO, "too_large", format!("{} 超过 {} 上限，已忽略", big.path, human_bytes(repo::MAX_PACKAGE_BYTES)));
            }
            for ign in &scan.ignored {
                bus.info(STAGE_REPO, format!("忽略非包文件：{ign}"));
            }
            let formats: Vec<(String, repo::PkgFormat)> = scan
                .packages
                .iter()
                .filter_map(|p| repo::classify(&p.path).pkg_format().map(|f| (p.name(), f)))
                .collect();
            for w in warn::from_repo_warnings(&repo::format_warnings(&plain.version, &formats)) {
                bus.warn(STAGE_REPO, &w);
            }
            // 预检：control 必填字段齐不齐 + 自己算一份索引对账
            let mut files = Vec::new();
            let mut names = Vec::new();
            for p in &scan.packages {
                // 按后缀选解析器；apk 读不到 .PKGINFO 时用 IB 自带的 apk 工具验（25.12 的官方 apk 是 ADB 格式）
                let apk_tool = format!("{}/staging_dir/host/bin/apk", ib.root);
                let meta = repo::read_meta(&*self.runner, &p.path, Some(&apk_tool)).await.map_err(repo_fail)?;
                let ctl = meta.control.clone();
                let missing = if meta.fields_read { ctl.missing_required_for(meta.format) } else { Vec::new() };
                if !missing.is_empty() {
                    return Err(Fail::new(
                        STAGE_REPO,
                        "repo_invalid_package",
                        format!("{} 缺少必填字段 {}（{} 包），这种包 IB 装不进固件", p.path, missing.join("、"), meta.format.as_str()),
                    ));
                }
                let (sha, size) = repo::sha256_and_size(&*self.runner, &p.path).await.map_err(repo_fail)?;
                bus.info(STAGE_REPO, format!("包 {} v{}（{}，sha256 {}…）", ctl.get("Package").unwrap_or("?"), ctl.get("Version").unwrap_or("?"), human_bytes(size), &sha[..12]));
                files.push(p.path.clone());
                names.push(ctl.get("Package").unwrap_or("?").to_string());
            }
            // 「包名」白名单：只收窄“要装进固件的名字”（进 PACKAGES、也进 manifest 核对），
            // 包文件**仍然全部**放进 <IB>/packages/。为什么不删没选中的：第三方包之间会有依赖，
            // 而官方仓库里没有这些包（实测 25.12.2 x86_64 的 base/packages/luci/routing 四个 feed
            // 都没有 mihomo、nikki）—— 删了的话 `nikki` 的 `mihomo` 依赖无处可解，
            // 现象是失败变成 packages_unresolvable，反而更难懂。
            let filters: Vec<String> = full
                .thirdparty
                .iter()
                .flat_map(|t| repo::parse_name_filter(&t.packages))
                .collect();
            let sel = repo::select_install_names(&names, &filters).map_err(repo_fail)?;
            for w in warn::from_repo_warnings(&repo::selection_warnings(!filters.is_empty(), &names)) {
                bus.warn(STAGE_REPO, &w);
            }
            let deployed = repo::deploy(&*self.runner, &dirs, &files).await.map_err(repo_fail)?;
            bus.info(STAGE_REPO, format!("已放入 {}（共 {} 个包；IB 会自己重建索引，构建结束删掉）", dirs.ib_packages, files.len()));
            if filters.is_empty() {
                bus.info(STAGE_REPO, format!("要装进固件的第三方包名：{}（没填「包名」，扫到的全装）", sel.install.join(" ")));
            } else {
                bus.info(
                    STAGE_REPO,
                    format!(
                        "按「包名」只装 {} 个：{}；另有 {} 个已放进本地仓库供依赖解析、不会主动装进固件：{}",
                        sel.install.len(),
                        sel.install.join(" "),
                        sel.in_repo_only.len(),
                        sel.in_repo_only.join("、")
                    ),
                );
            }
            cleanup.deployed = Some(deployed);
            thirdparty = sel.install;
            thirdparty_in_repo = sel.in_repo_only;
        }

        // ── 5. make image ──────────────────────────────────────────
        self.enter(build_id, bus, STAGE_IMAGE, "开始生成镜像").await?;
        let out_dir = format!("{build_dir}/out");
        let cores = self.cores(bus).await;
        // wgetrc 走的是"写完当场验可读，读不动就换到 /tmp 再试"：
        // 这文件不含秘密，放在数据目录只是为了好排查；真被目录权限挡住时没必要让整场构建失败。
        let wgetrc = self.prepare_wgetrc(&build_dir, bus).await?;
        // overlay 目录只在真有话可说时才传：没有任何配置项要改时，FILES 指向空目录没有意义
        let overlay_arg = if ov.sections.is_empty() { None } else { Some(format!("{build_dir}/overlay")) };
        let img_packages = image_packages(&full.packages, &thirdparty);
        let cmd = make_image_command(&ib.root, &full.profile_key, &img_packages, &out_dir, cores, &wgetrc, overlay_arg.as_deref());
        bus.info(STAGE_IMAGE, format!("执行：{cmd}"));
        self.run_image(&cmd, &ib.root, &img_packages, &thirdparty, fresh.as_ref(), sink, bus).await?;
        bus.info(STAGE_IMAGE, format!("make image 完成（累计用时 {:.0} s）", started.elapsed().as_secs_f64()));

        // ── 6. 产物发现 + 与官方 images[] 对齐 ──────────────────────
        self.enter(build_id, bus, STAGE_ARTIFACT, "查找产物并与官方清单对齐").await?;
        let official = artifact::parse_images(&self.official_images_json(source, plain).await?);
        artifact::seed(&self.db, build_id, &official, &out_dir).await.map_err(|e| Fail::internal(STAGE_ARTIFACT, e))?;
        if !artifact::out_dir_exists(&*self.runner, &out_dir).await.map_err(|e| Fail::new(STAGE_ARTIFACT, "artifact_failed", e.to_string()))? {
            return Err(Fail::new(
                STAGE_ARTIFACT,
                "artifact_missing",
                format!("make image 退出码 0，但产物目录 {out_dir} 不存在 —— BIN_DIR 没生效，产物来路不明，本次结果不采信"),
            ));
        }
        let produced = artifact::list_dir(&*self.runner, &out_dir).await.map_err(|e| Fail::new(STAGE_ARTIFACT, "artifact_failed", e.to_string()))?;
        for p in &produced {
            bus.info(STAGE_ARTIFACT, format!("找到 {}（{}）", p.name, human_bytes(p.size)));
        }
        let mut plan = artifact::align(&official, &produced, &out_dir, &full.image_formats);
        for m in &plan.missing {
            bus.warn(STAGE_ARTIFACT, &warn::ib_does_not_produce(m));
        }
        // 官方条目缺产但原因是「用户把对应格式关了」→ 单独标注。
        // 不混进 ib_does_not_produce，也不去抓官方原件：用户明确不要这个格式。
        // 归因只点一个开关会出现「你勾的是 VMDK，看到的却是 EXT4FS」的误导（2026-12-04 现场），
        // 所以追加整条门链的本次状态；两档底盘都没勾时再补一句根因（门链本身说不出「为什么勾了还不出」）。
        let no_base = !imagefmt::has_rootfs_base(&full.image_formats);
        for d in &plan.disabled {
            let chain = d
                .chain
                .iter()
                .map(|(sym, on)| format!("{} {}", sym, if *on { "已勾" } else { "未勾" }))
                .collect::<Vec<_>>()
                .join(" / ");
            let base_hint = if no_base {
                " —— 虚拟盘与整盘镜像要有 squashfs 或 ext4 当底盘，两档都没勾时勾了对应开关也不会有文件"
            } else {
                ""
            };
            bus.warn_line(
                STAGE_ARTIFACT,
                "artifact_disabled_by_choice",
                format!("{name} 按你的镜像格式选择未生成（{sym} 没勾；本次门链：{chain}）—— 预期结果，不是失败{base_hint}", name = d.name, sym = d.symbol),
            );
        }
        // 官方列未压缩名、IB 实际落盘同名 .gz（armsr 25.12.2 的 ext4 虚拟盘实测这样）。
        // 不点名的话用户会看到「qcow2 没产出」+「多了个 .gz」两条误导并排出现。
        for (name, gz) in &plan.compressed {
            bus.warn_line(STAGE_ARTIFACT, "artifact_compressed_variant", format!("{name}：官方清单的未压缩名没有直接落盘，IB 实际保存的是压缩变体 {gz}（在产物列表里可下载）—— 不算缺产"));
        }
        // 本次造出来、官方清单里没有的镜像类文件：放开下载，但必须把来源说破
        if !plan.extra_published.is_empty() {
            bus.warn_line(
                STAGE_ARTIFACT,
                "artifact_not_in_official_list",
                format!("官方清单里没有这些文件，已放开下载：{} —— 它们是按你选的格式在构建机上生成的，官网没有对应记录", plan.extra_published.join("、")),
            );
        }
        if plan.firmware().is_empty() {
            // firmware() 只数「官方清单上、且真落盘」的行（artifact::Plan::firmware 的注释），
            // 到这里的构建是「一个官方条目都没对齐」。把根因按状态分开说破，别让它看着像构建故障：
            // ① 两档底盘都没勾（第 7 步 squashfs / ext4 全关）——没有 `root.<fs>` 底盘，
            //    combined / ISO / 虚拟盘全都派生不出来，而 make 退出码 0；
            // ② 有底盘但官方条目全被归 disabled_by_choice（勾的格式对不上这机型的官方清单，
            //    例如 ath79 只勾 targz —— 产了 rootfs.tar.gz 也不是固件）；
            // ③ 官方条目是 IB 根本不产的那类（如只列 initramfs-kernel.bin 的机型）——
            //    救砖原件在后面回传一步才会附上，但它不含本次任何包与配置，不能救这道闸（内部决策记录 05 决定 2）。
            let root_cause = if !imagefmt::has_rootfs_base(&full.image_formats) {
                "\n根因：本次 squashfs 与 ext4 都没勾，没有任何根文件系统底盘 —— \
                 combined / combined-efi 整盘、ISO、qcow2/vdi/vmdk/vhdx 都是从 root.squashfs / root.ext4 派生的，\
                 没有底盘时这些开关怎么勾都不产文件（机制见 内部设计记录 04 §9.10）。\n修法：第 7 步勾 squashfs 或 ext4（虚拟盘 / ISO 至少要一档）"
            } else if !plan.disabled.is_empty() {
                "\n根因：官方清单上的条目全被你的镜像格式选择归成「按选择未生成」（见上面 artifact_disabled_by_choice 各行）—— \
                 本次勾的格式对这机型官方清单没有任何一条能落盘（产物区里的文件都标了「官方清单没有此文件」）。\n修法：按上面点名的开关勾回对应格式（多数机型勾 squashfs 就够）"
            } else if !plan.missing.is_empty() {
                "\n根因：官方清单上这些条目是 ImageBuilder 根本不产出的那类（如只列 `…-initramfs-kernel.bin` 的机型）—— \
                 官方原件只在「构建本来就算成功」时作为救砖参考附上（origin=official，里面没有你加的包与配置），不能算本机构建的固件。\n下一步：这个机型用本工具做不出「带你的修改」的固件；换机型，或换到 ImageBuilder 真能产官方条目的格式组合"
            } else {
                ""
            };
            return Err(Fail::new(
                STAGE_ARTIFACT,
                "artifact_missing",
                format!(
                    "产物目录里没有官方清单上的任何文件。期望：{}；实际只有：{}{root_cause}",
                    official.iter().map(|o| o.name.as_str()).collect::<Vec<_>>().join("、"),
                    if produced.is_empty() { "（空目录）".to_string() } else { produced.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join("、") }
                ),
            ));
        }
        for row in plan.rows.iter_mut().filter(|r| r.present) {
            row.sha256 = artifact::sha256(&*self.runner, &row.path).await.map_err(|e| Fail::new(STAGE_ARTIFACT, "artifact_failed", e.to_string()))?;
            bus.info(STAGE_ARTIFACT, format!("sha256({}) = {}", row.name, row.sha256));
        }

        // manifest：验证"要加的包真装进去了、出厂包没被挤掉"
        let mut manifest_count = 0usize;
        match &plan.manifest {
            Some(m) => {
                let text = self.read_remote_text(&format!("{out_dir}/{m}")).await?;
                let list = parse_manifest(&text);
                manifest_count = list.len();
                let missing_added: Vec<&String> = full.packages.iter().filter(|p| !list.iter().any(|m| m == *p)).collect();
                if missing_added.is_empty() {
                    bus.info(
                        STAGE_ARTIFACT,
                        format!("manifest 共 {} 个包，指定的 {} 个可选包 + {} 个第三方包都在", list.len(), full.packages.len(), thirdparty.len()),
                    );
                } else {
                    bus.error_line(STAGE_ARTIFACT, "packages_not_in_manifest", format!("manifest 里找不到指定的包：{}（固件很可能没装上它们）", missing_added.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")));
                }
                // 第三方包不在 manifest 里 → 判整条构建失败（官方可选包只报 error，理由见 内部设计记录 04 §8.2）。
                // 为什么这里要更硬：第三方包不在官方索引里，manifest 是唯一能证明它进过固件的东西；
                // 而它没装上的现象是"页面显示构建成功、刷完机 opkg/apk 里根本没有这个包"。
                let missing_tp: Vec<&String> = thirdparty.iter().filter(|p| !list.iter().any(|m| m == *p)).collect();
                if !missing_tp.is_empty() {
                    return Err(Fail::new(
                        STAGE_ARTIFACT,
                        "thirdparty_not_in_manifest",
                        format!(
                            "第三方包 {} 没出现在固件的 manifest 里（manifest 共 {} 个包）—— 包文件已经放进 ImageBuilder 的 packages/ 且索引重建过，但镜像里就是没有它，不能算构建成功。请检查该包是否匹配机型架构（arch）",
                            missing_tp.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("、"),
                            list.len()
                        ),
                    ));
                }
                let factory = self.meta.factory_packages(source, &plain.version, &plain.target, &plain.subtarget).await;
                if factory.is_empty() {
                    bus.info(STAGE_ARTIFACT, "库里没有该组合的出厂包清单，跳过出厂包完整性校验（先刷新机型元数据就能校验）");
                } else {
                    let gone: Vec<String> = factory.iter().filter(|p| !provides(&list, p)).cloned().collect();
                    match warn::factory_packages_missing(&gone, factory.len()) {
                        Some(w) => bus.warn(STAGE_ARTIFACT, &w),
                        None => bus.info(STAGE_ARTIFACT, format!("出厂包集合完整（{} 个都在）", factory.len())),
                    }
                }
            }
            None => bus.warn_line(STAGE_ARTIFACT, "manifest_missing", "产物里没有 .manifest，无法核对固件到底装了哪些包"),
        }

        // ── 7. 回传 ────────────────────────────────────────────────
        self.enter(build_id, bus, STAGE_FETCH, "回传产物").await?;
        artifact::fetch(&self.cfg, &*self.runner, build_id, &mut plan.rows, sink).await.map_err(|e| Fail::new(STAGE_FETCH, "fetch_failed", e.to_string()))?;
        // 官方 images[] 有、ImageBuilder 没产出的（实测 8dev_carambola2 的 initramfs-kernel.bin）：
        // 补一份官方原件，按官方 sha256 校验后入库，origin=official。救砖要用这个文件，
        // 但它里面没有用户加的包和配置，所以 origin 必须一路带到前端。抓不到不改构建结论。
        if !plan.missing.is_empty() {
            let dir = artifact::release_dir(&plain.version, &plain.target, &plain.subtarget);
            let refs = artifact::official_references(&official, &plan.missing, &dir);
            if refs.is_empty() {
                bus.warn_line(
                    STAGE_FETCH,
                    "official_reference_unverifiable",
                    format!("官方清单里没有这些文件的 sha256，无法证明抓到的原件没坏，因此不附：{}", plan.missing.join("、")),
                );
            } else {
                // 官方原件（sysupgrade/tfactory 等）也在这一条构建的那个站上
                let http = self.meta.http_for(source);
                plan.rows.extend(artifact::fetch_official(&self.cfg, &http, build_id, &refs, sink.as_ref()).await);
            }
        }
        artifact::record(&self.db, build_id, &plan.rows).await.map_err(|e| Fail::internal(STAGE_FETCH, e))?;

        // ── 8. 构建摘要 ────────────────────────────────────────────
        let summary = json!({
            "duration_secs": started.elapsed().as_secs_f64().round() as i64,
            // 那次构建用的是哪个站、哪个基址：历史页与排错都要看这个，
            // 否则「同样的坐标怎么做出来的镜像不一样」没法回答
            "source": source.slug(),
            "download_base": self.meta.base(source),
            "ib": { "key": ib.key, "reused": ib.reused },
            "overlay_sections": ov.sections,
            "root_password_set": !full.root_password.is_empty(),
            "packages_requested": full.packages,
            "thirdparty_packages": thirdparty,
            // 只进了本地仓库、没进 PACKAGES 的名字：像 mihomo-* 这类会被 apk 当依赖自己挑一个进固件，
            // manifest 里会出现、但不在本次指定名单里；不记一行事后没法回答“这个包哪来的”。
            "thirdparty_in_repo": thirdparty_in_repo,
            // 第三方包下载缓存：本次哪几条来源是直接从缓存拿的（日志里逐条写了 sha256 与缓存时间）。
            // 不记这个，“这次为什么几秒就过了”与“用的是哪一天的文件”事后都答不上。
            "thirdparty_from_cache": thirdparty_cached,
            "thirdparty_refresh": full.thirdparty_refresh,
            "repo_cache_pruned": repo_cache_pruned,
            "manifest_packages": manifest_count,
            // 第 7 步：本次真正生效的 10 个开关（按 .config 回读，不按提交值 ——
            // 历史页要说清「那次到底出了哪些格式」，两者不一致本身就是必须暴露的问题）
            "image_formats": image_formats_effective,
            "artifacts": plan.rows.iter().filter(|r| r.present).map(|r| json!({"name": r.name, "kind": r.kind, "size": r.size, "sha256": r.sha256, "origin": r.origin})).collect::<Vec<_>>(),
            "missing_official_images": plan.missing,
            // 按选择未生成的官方条目（name + 责任开关 + 门链）：历史页与产物区都按它出「按你的选择未生成」。
            // `symbol` 保留原样（前端 types.ts / HistoryPanel 依赖）；`gates` 是新增的整条门链本次状态，
            // 用来把「你勾的是 VMDK、归因却是 EXT4FS」这类误导说全（见 artifact::gate_chain）。
            "disabled_official_images": plan.disabled.iter().map(|d| json!({
                "name": d.name,
                "symbol": d.symbol,
                "gates": d.chain.iter().map(|(sym, on)| json!({"symbol": sym, "enabled": on})).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "extra_image_artifacts": plan.extra_published,
            // 官方名 → 实际压缩名 的配对（present=false 的官方行 note=compressed_variant）
            "compressed_image_variants": plan.compressed.iter().map(|(n, f)| json!({"name": n, "file": f})).collect::<Vec<_>>(),
            // 这些不是本机做的固件（IB 不产出的那类文件，取官方原件），前端要单独标注
            "official_reference_artifacts": plan.rows.iter().filter(|r| r.present && r.origin == "official").map(|r| r.name.clone()).collect::<Vec<_>>(),
            // 走"首次开机安装"时才置 true 并附说明；本次是烘进固件（路线 A）
            "first_boot_install": false,
            "warnings": bus.warning_codes().iter().map(|(c, l)| json!({"code": c, "level": l})).collect::<Vec<_>>(),
        });
        {
            let g = self.db.lock().await;
            g.execute("UPDATE builds SET summary=?2 WHERE id=?1", params![build_id, summary.to_string()])
                .map_err(|e| Fail::internal(STAGE_ARTIFACT, e))?;
        }
        bus.info(STAGE_FETCH, format!("构建完成，产物已回传到 {}", artifact::local_dir(&self.cfg, build_id).display()));
        Ok(summary)
    }

    // ────────────────────────── 辅助 ──────────────────────────

    /// 库里那份 spec 没有口令（设计如此），构建用的完整 spec 从内存里拿。
    async fn load_spec(&self, build_id: &str) -> Result<(Source, BuildSpec, BuildSpec), Fail> {
        let (raw, source_raw): (String, String) = {
            let g = self.db.lock().await;
            g.query_row(
                "SELECT spec_json, source FROM builds WHERE id=?1",
                params![build_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| Fail::internal(STAGE_ENV, format!("读构建记录失败：{e}")))?
        };
        // 认不出来的 source 必须当场失败，不能"默认 ImmortalWrt"：
        // 那会让一条 OpenWrt 构建静悄悄用 ImmortalWrt 的工具链与包做出来，固件看起来还是那个机型
        let source = Source::parse_strict(&source_raw).ok_or_else(|| {
            Fail::new(
                STAGE_ENV,
                "unknown_source",
                format!("构建记录里的 source「{source_raw}」不认识（只支持 {}）", Source::slugs_joined()),
            )
        })?;
        let plain: BuildSpec = serde_json::from_str(&raw).map_err(|e| Fail::internal(STAGE_ENV, format!("构建记录里的 spec 解析不了：{e}")))?;
        let full = self.secrets.take(build_id).ok_or_else(|| {
            Fail::new(
                STAGE_ENV,
                "secrets_lost",
                "口令不在内存里了（服务在这条构建排队期间重启过）。口令按设计不存数据库，所以无法恢复，请重新提交一次构建".to_string(),
            )
        })?;
        Ok((source, plain, full))
    }

    async fn enter(&self, build_id: &str, bus: &events::EventBus, stage: &'static str, msg: &str) -> Result<(), Fail> {
        // 总线也要知道阶段：make image 的几千行输出、下载进度都是走裸 sink 进来的，
        // 不带阶段的话日志里它们是"无主"的（前端分组、每阶段耗时都靠这个字段）
        bus.set_stage(stage);
        queue::set_stage(&self.db, build_id, stage).await.map_err(|e| Fail::internal(stage, e))?;
        bus.info(stage, msg);
        Ok(())
    }

    /// `make image -j<N>` 的 N：`IWRT_BUILD_JOBS` 设过就用它，否则问 `nproc`。
    ///
    /// 为什么要有这个开关：容器里 `nproc` 读到的是**宿主机**核数（本机 32）。
    /// 如果给容器加了内存/CPU 限制，`-j32` 会把容器打进 OOM —— 现象是整个容器（连 Web）
    /// 被 kill，重启后这条构建是 `interrupted`。届时 `IWRT_BUILD_JOBS=4` 就能压住，不用改代码。
    async fn cores(&self, bus: &events::EventBus) -> usize {
        if let Some(jobs) = self.cfg.build_jobs {
            bus.info(STAGE_IMAGE, format!("并发度按 IWRT_BUILD_JOBS={jobs}（不再问 nproc）"));
            return jobs.max(1);
        }
        match self.runner.exec("nproc").await {
            Ok(o) if o.ok() => o.stdout.trim().parse().unwrap_or(4),
            _ => {
                bus.warn_line(STAGE_IMAGE, "cores_unknown", "读不到 CPU 核数（nproc），按 4 路并发");
                4
            }
        }
    }

    /// `make image` 的报错已经逐行进 `build_events` 了；取最后一条非 info 行，避免另存一份日志。
    /// 跑 `make image`，网络抖动自动重试一次。
    ///
    /// ImageBuilder 组镜像时要现从官方站点拉几十个 ipk / Packages.gz，网络抖一下就是
    /// `wget returned 4` / `Failed to download`（实测撞到过）。这种失败重跑就好，
    /// 不重试的话用户看到的是一次"莫名其妙要重新点一遍"的失败。
    ///
    /// **重跑之前不要删 `<IB>/build_dir`**（我第一版就是这么写的，把缓存废了一次）：
    /// 1. 没必要 —— IB 自己的 `_call_image` 开头就 `rm -rf $(TARGET_DIR)`，每次都是全新 rootfs，
    ///    不存在"装到一半残留下来"这回事；
    /// 2. 有害 —— `build_dir/target-*/linux-*/linux-*/` 里预置着 `libc_*.ipk` 和 `kernel_*.ipk`，
    ///    `package_install` 前两行直接 install 它们。删了之后 `opkg install` 拿到零个参数，
    ///    报的是 "the install command requires at least one argument"，看着像包名写错，
    ///    实际上整个工具链缓存被废掉，只能重新解压。
    // 8 个参数：与同文件另一处先例一致（阶段函数需要的上下文就是这么多，打包结构体反而拆散可读性）
    #[allow(clippy::too_many_arguments)]
    async fn run_image(
        &self,
        cmd: &str,
        ib_dir: &str,
        requested: &[String],
        thirdparty: &[String],
        fresh: Option<&index_fresh::Freshness>,
        sink: &Arc<dyn Progress>,
        bus: &EventBus,
    ) -> Result<(), Fail> {
        // 只在"网络抖动"那条分支里才会赋值（其它分支直接 return），所以这里声明不初始化
        let probe: Vec<String>;
        let cap = Arc::new(Tee::new(sink.clone()));
        let bridge = Bridge::new(cap.clone());
        let t1 = std::time::Instant::now();
        let code = self.runner.exec_stream(cmd, Some(bridge.exec_tx()), Some(IMAGE_TIMEOUT)).await.map_err(|e| run_fail(STAGE_IMAGE, &e))?;
        let d1 = t1.elapsed();
        bridge.finish().await;
        if code == 0 {
            return Ok(());
        }
        let lines = cap.lines();
        if let Some(line) = wgetrc_problem(&lines) {
            return Err(wgetrc_fail(&line, code));
        }
        match classify_image_failure(&lines, requested) {
            // “依赖解不开”：重跑一次结果一模一样，不能走网络抖动重试，
            // 也不能只给一句 `package_install Error 5`（实测那次就是这么做不到的）。
            ImageFailure::Solver(f) => {
                let note = fresh.and_then(|x| x.conclusion());
                let text = format!(
                    "make image 失败（退出码 {code}）\n执行的命令：{cmd}\n第一条报错：{}\n{}",
                    f.block,
                    solver_conclusion(&f, note.as_deref())
                );
                bus.error_line(STAGE_IMAGE, "packages_unresolvable", format!("依赖解不开：缺 {}", f.missing.join("、")));
                return Err(Fail::new(STAGE_IMAGE, "packages_unresolvable", text));
            }
            // “包互斥”：确定性的，重跑必然一样 → 不重试（白等几分钟），直接把“改哪一格”说清
            ImageFailure::Conflict(c) => {
                bus.error_line(STAGE_IMAGE, "packages_conflict", format!("包互斥：{}", c.pkgs.join("、")));
                return Err(Fail::new(
                    STAGE_IMAGE,
                    "packages_conflict",
                    format!(
                        "make image 失败（退出码 {code}）\n执行的命令：{cmd}\n第一条报错：{}\n{}",
                        c.block,
                        conflict_conclusion(&c, thirdparty)
                    ),
                ));
            }
            ImageFailure::Plain => {
                return Err(Fail::command(
                    STAGE_IMAGE,
                    "make_image_failed",
                    cmd,
                    &first_problem_line(&lines),
                    code,
                ));
            }
            // 缺可执行文件：确定性的，不重试（重跑必然一样，而且每次都是 3 分钟起）
            ImageFailure::MissingTool(f) => {
                bus.error_line(
                    STAGE_IMAGE,
                    "missing_build_tool",
                    format!("构建环境缺可执行文件：{}（与机型/选包/网络无关）", f.tool),
                );
                return Err(Fail::new(
                    STAGE_IMAGE,
                    "missing_build_tool",
                    format!(
                        "make image 失败（退出码 {code}）\n执行的命令：{cmd}\n第一条报错：{}\n{}",
                        f.line,
                        missing_tool_conclusion(&f, self.cfg.builder_mode)
                    ),
                ));
            }
            ImageFailure::Transient(sig) => {
                bus.warn_line(
                    STAGE_IMAGE,
                    "transient_retry",
                    format!(
                        "看起来是网络抖动（{sig}）。先在同一个容器里对 repositories 里的地址做一次 curl 自证，\
                         再等 {RETRY_DELAY_SECS} s 原样重跑一次；第二次还挂的话，下面的自证结果就是判断依据"
                    ),
                );
                probe = self.probe_repositories(ib_dir, bus).await;
                tokio::time::sleep(std::time::Duration::from_secs(RETRY_DELAY_SECS)).await;
            }
        }
        let first = first_problem_line(&lines);
        let cap2 = Arc::new(Tee::new(sink.clone()));
        let bridge2 = Bridge::new(cap2.clone());
        let t2 = std::time::Instant::now();
        let code2 = self.runner.exec_stream(cmd, Some(bridge2.exec_tx()), Some(IMAGE_TIMEOUT)).await.map_err(|e| run_fail(STAGE_IMAGE, &e))?;
        let d2 = t2.elapsed();
        bridge2.finish().await;
        if code2 == 0 {
            bus.info(STAGE_IMAGE, "第二次跑通了（首次失败是网络问题，不是配置问题）");
            return Ok(());
        }
        let lines2 = cap2.lines();
        if let Some(line) = wgetrc_problem(&lines2) {
            return Err(wgetrc_fail(&line, code2));
        }
        // 自证结果拼进最终报错：让用户（和我）一眼看出是上游断了、这台机器的链路不行，
        // 还是"curl 明明能拿到、apk 的取法不行"——三者要做的下一步完全不同。
        let probe_tail = if probe.is_empty() {
            String::new()
        } else {
            format!(
                "\n同一时刻在构建执行处用 curl 直接取这些地址的结果：\n{}\n\
                 （200 + 正常大小 = 地址本身没问题，问题在 apk 那次取法或本机 TLS 链路；\
                  000/超时/大小不对 = 就是网络或上游）",
                probe.join("\n")
            )
        };
        // 第三次：只在"两次都在很短时间内挂 + 都像网络问题"时才再来一次。
        // 便宜是重点：官方索引拉不到时 make 十几秒就退出，再试一次几乎不花时间；
        // 而跑到一半才断的（ wget 下到第 40 个包）再跑一次就是几分钟白等，不值得。
        if matches!(classify_image_failure(&lines2, requested), ImageFailure::Transient(_))
            && d1.as_secs() < FAST_FAIL_SECS
            && d2.as_secs() < FAST_FAIL_SECS
        {
            bus.warn_line(
                STAGE_IMAGE,
                "transient_retry",
                format!(
                    "前两次都在 {FAST_FAIL_SECS} s 内退出（挂在拉索引，不是跑到一半断的），\
                     重试很便宜：等 {RETRY_DELAY_SECS2} s 再试第三次。判读依据看上面 repo_probe 那几行"
                ),
            );
            tokio::time::sleep(std::time::Duration::from_secs(RETRY_DELAY_SECS2)).await;
            let cap3 = Arc::new(Tee::new(sink.clone()));
            let bridge3 = Bridge::new(cap3.clone());
            let code3 = self
                .runner
                .exec_stream(cmd, Some(bridge3.exec_tx()), Some(IMAGE_TIMEOUT))
                .await
                .map_err(|e| run_fail(STAGE_IMAGE, &e))?;
            bridge3.finish().await;
            if code3 == 0 {
                bus.info(STAGE_IMAGE, "第三次跑通了（前两次是官方索引拉取抖动，不是配置问题）");
                return Ok(());
            }
            let lines3 = cap3.lines();
            return Err(Fail::command(
                STAGE_IMAGE,
                "make_image_failed",
                cmd,
                &format!(
                    "{}（已重试两次；首次报错：{first}）{probe_tail}",
                    first_problem_line(&lines3)
                ),
                code3,
            ));
        }
        // 第二次仍失败：这时才按“依赖解不开”报，因为索引若在第二次拉到了，缺包就是真的缺
        match classify_image_failure(&lines2, requested) {
            // 第一次像抖动、第二次才暴露缺命令的情况（少，但文案不能退化成 make_image_failed）
            ImageFailure::MissingTool(f) => {
                bus.error_line(
                    STAGE_IMAGE,
                    "missing_build_tool",
                    format!("构建环境缺可执行文件：{}（与机型/选包/网络无关）", f.tool),
                );
                return Err(Fail::new(
                    STAGE_IMAGE,
                    "missing_build_tool",
                    format!(
                        "make image 失败（退出码 {code2}，已自动重试一次；首次报错：{first}）\n执行的命令：{cmd}\n第一条报错：{}\n{}{probe_tail}",
                        f.line,
                        missing_tool_conclusion(&f, self.cfg.builder_mode)
                    ),
                ));
            }
            ImageFailure::Solver(f) => {
                let note = fresh.and_then(|x| x.conclusion());
                bus.error_line(STAGE_IMAGE, "packages_unresolvable", format!("依赖解不开（已自动重试一次）：缺 {}", f.missing.join("、")));
                return Err(Fail::new(
                    STAGE_IMAGE,
                    "packages_unresolvable",
                    format!(
                        "make image 失败（退出码 {code2}，已自动重试一次；首次报错：{first}）\n执行的命令：{cmd}\n第一条报错：{}\n{}{probe_tail}",
                        f.block,
                        solver_conclusion(&f, note.as_deref())
                    ),
                ));
            }
            ImageFailure::Conflict(c) => {
                bus.error_line(STAGE_IMAGE, "packages_conflict", format!("包互斥（已自动重试一次）：{}", c.pkgs.join("、")));
                return Err(Fail::new(
                    STAGE_IMAGE,
                    "packages_conflict",
                    format!(
                        "make image 失败（退出码 {code2}，已自动重试一次；首次报错：{first}）\n执行的命令：{cmd}\n第一条报错：{}\n{}{probe_tail}",
                        c.block,
                        conflict_conclusion(&c, thirdparty)
                    ),
                ));
            }
            _ => {}
        }
        Err(Fail::command(
            STAGE_IMAGE,
            "make_image_failed",
            cmd,
            &format!(
                "{}（已自动重试一次；首次报错：{first}）{probe_tail}",
                first_problem_line(&lines2)
            ),
            code2,
        ))
    }

    /// 写 wget 重试配置，并把"文件权限 + 执行身份"打进日志。
    ///
    /// 这里有两个实测出来的坑，都写在日志里是为了下次不用再猜：
    ///
    /// 1. **权限必须是 0644**。`make image` 里 apk 的取包助手跑在 ImageBuilder 的 fakeroot 里
    ///    （那个过程自认为是 uid 0），GNU wget 在这种状态下读不动 0600 的配置文件：
    ///    `wget: WGETRC points to …Permission denied.` → `ERROR: wget: exited with error 1` →
    ///    七个仓库索引全部 `unexpected end of file` → 所有包显示"不存在" → 退出码 2。
    ///    A/B 实测：同一份文件 0600 必挂、0644 正常装包。所以这里走 `write_public`。
    /// 2. **光判 `test -r` 抓不到这个坑**（0600 那次它照样回"可读"）。所以这里只留现场，
    ///    真出问题时由 `wgetrc_problem` 从 make 输出里认那句 wget 报错。
    async fn prepare_wgetrc(&self, build_dir: &str, bus: &EventBus) -> Result<String, Fail> {
        let path = format!("{build_dir}/wgetrc");
        self.runner
            .write_public(&path, WGETRC_CONTENT)
            .await
            .map_err(|e| Fail::new(STAGE_IMAGE, "wgetrc_failed", format!("写 wget 重试配置 {path} 失败：{e}")))?;
        match self.runner.exec(&wgetrc_probe_command(&path)).await {
            Ok(out) => {
                let brief: Vec<String> = out
                    .stdout
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty() && l != "IWRT_READABLE")
                    .collect();
                let joined = brief.join(" | ");
                if probe_says_readable(&out.stdout) {
                    bus.info(STAGE_IMAGE, format!("wgetrc 就位：{joined}"));
                } else {
                    bus.warn_line(STAGE_IMAGE, "wgetrc_probe", format!("{path} 连 test -r 都没过：{joined}"));
                }
            }
            Err(e) => bus.warn_line(STAGE_IMAGE, "wgetrc_probe_failed", format!("探测命令没跑成（不影响构建）：{e}")),
        }
        Ok(path)
    }

    /// 网络类失败时，在**同一个构建执行处**对 `<IB>/repositories` 里的地址逐个 curl 一次。
    ///
    /// 为什么要这一步：`unexpected end of file` 这种报错分不出三种情况——官方站/CDN 抖了、
    /// 这台机器的链路有问题、还是只有 apk（libfetch）那种取法不行。现场实测过第三种的反例：
    /// 同一时刻同一网络里 curl 能 200 拿到完整大小，apk 却 7 个索引全部 EOF
    /// （后来定位到是我们自己的 WGETRC 权限把 wget 挡了，见 `prepare_wgetrc`）。
    /// 没有这份对照，用户只能反复点"重新构建"，我也只能猜。
    async fn probe_repositories(&self, ib_dir: &str, bus: &EventBus) -> Vec<String> {
        let repos = format!("{ib_dir}/repositories");
        let out = match self.runner.exec(&repos_probe_command(&repos)).await {
            Ok(o) => o,
            Err(e) => {
                bus.warn_line(STAGE_IMAGE, "repo_probe_failed", format!("自证命令没跑成：{e}"));
                return Vec::new();
            }
        };
        let mut lines: Vec<String> = out
            .stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .take(12)
            .map(|l| clip_probe_line(&l, 240))
            .collect();
        if lines.is_empty() {
            lines.push(format!("读取 {repos} 或取地址失败：{}", out.first_problem_line()));
        }
        for l in &lines {
            bus.warn_line(STAGE_IMAGE, "repo_probe", l.clone());
        }
        lines
    }

    async fn read_remote_text(&self, path: &str) -> Result<String, Fail> {
        let cmd = format!("cat {}", sh_quote(path));
        let out = self.runner.exec(&cmd).await.map_err(|e| run_fail(STAGE_ARTIFACT, &e))?;
        if !out.ok() {
            return Err(Fail::command(STAGE_ARTIFACT, "artifact_failed", &cmd, &out.first_problem_line(), out.code));
        }
        Ok(out.stdout)
    }

    async fn official_images_json(&self, source: Source, spec: &BuildSpec) -> Result<String, Fail> {
        self.meta
            .device_images_json(source, &spec.version, &spec.target, &spec.subtarget, &spec.profile_key)
            .await
            .map_err(|e| Fail::new(STAGE_ARTIFACT, "unknown_coordinate", e.message().to_string()))
    }

    async fn cleanup(&self, build_id: &str, cleanup: &mut Cleanup) -> Vec<String> {
        let mut failed = Vec::new();
        if let Some(dir) = cleanup.build_dir.take() {
            if let Err(e) = self.runner.rm_rf(&dir, &self.cfg.workdir).await {
                failed.push(format!("{dir}：{e}"));
            }
        }
        // 共享 ib/ 缓存不能跟着 `builds/<id>` 一起“整体删掉就干净”——它是跨构建复用的。
        // 收尾再清一次，让下一次开局就是干净的（开头那次是补锅，这次是防锅）。
        // 「本次上传名单」在这里当参数喂进去：它是唯一不看官方清单也能精确删掉本次上传文件的判据
        // （老缓存缺 `.iwrt-ib-packages` 时，按清单的那半不敢删任何包，不喂名单就会真残留）。
        // 前缀断言在 purge 内部锁在 IB 根 —— 以前这里是独立的 `Deployed::cleanup` 拿 workdir 当前缀，
        // 而文件在 ib_cache（兄弟目录），每次都误报 residue_left，见 内部决策记录 05 决策记录。
        let uploaded: Vec<String> = cleanup
            .deployed
            .take()
            .map(|d| d.to_purge())
            .unwrap_or_default();
        if let Some(ib) = cleanup.ib.as_ref() {
            match toolchain::purge_shared_ib_state(&*self.runner, &ib.dir, &ib.root, &uploaded).await {
                Ok(p) => {
                    for f in &p.failed {
                        failed.push(f.clone());
                    }
                    if !p.packages.is_empty() || !p.root_dirs.is_empty() {
                        if let Some(bus) = self.buses.get(build_id) {
                            bus.info(STAGE_CLEAN, toolchain::describe_purge(&p));
                        }
                    }
                    cleanup.purge_after = Some(p);
                }
                Err(e) => failed.push(format!("共享 ImageBuilder 缓存清理：{}", e)),
            }
        } else if !uploaded.is_empty() {
            // 理论到不了这一步：deployed 在 IB 就绪之后才可能有（cleanup.ib 先填）。
            // 真到说明流水线顺序被改坏了 —— 点名报告，别静默把上传的包留在共享缓存里。
            failed.push(format!(
                "本次上传的 {} 个第三方包文件没清（收尾拿不到 IB 根）：{}",
                uploaded.len(),
                uploaded.join("、")
            ));
        }
        // 顺手把上次被 SIGKILL 打断留下的 builds/<id> 也扫掉：进程死在半路时收尾不会跑，
        // 那种目录会一直躺在构建机上并让体检每次报警
        {
            let stale = retention::sweep_stale_remote_builds(&self.db, &*self.runner, &self.cfg.workdir, build_id).await;
            if !stale.is_empty() {
                tracing::info!(build = %build_id, removed = ?stale, "清掉了工作目录里的历史残留构建目录");
            }
        }
        failed
    }

    async fn merge_summary(&self, build_id: &str, extra: Value) -> Result<(), Fail> {
        let g = self.db.lock().await;
        let cur: String = g.query_row("SELECT summary FROM builds WHERE id=?1", params![build_id], |r| r.get(0)).unwrap_or_else(|_| "{}".into());
        let mut v: Value = serde_json::from_str(&cur).unwrap_or_else(|_| json!({}));
        if let (Some(obj), Some(add)) = (v.as_object_mut(), extra.as_object()) {
            for (k, val) in add {
                obj.insert(k.clone(), val.clone());
            }
        }
        g.execute("UPDATE builds SET summary=?2 WHERE id=?1", params![build_id, v.to_string()])
            .map_err(|e| Fail::internal(STAGE_CLEAN, e))?;
        Ok(())
    }
}

fn repo_fail(e: repo::RepoError) -> Fail {
    // code 按"用户下一步该查什么"分：地址问题 / 网络问题 / 包本身问题 / 构建机问题
    let code = match &e {
        repo::RepoError::HttpStatus { .. } | repo::RepoError::Download { .. } => "repo_download_failed",
        repo::RepoError::TooLarge { .. } => "repo_too_large",
        repo::RepoError::NoValidPackage { .. } => "repo_no_valid_package",
        repo::RepoError::PackageNotFound { .. } => "repo_package_not_found",
        repo::RepoError::BadControl { .. } => "repo_invalid_package",
        repo::RepoError::Unpack { .. } => "repo_unpack_failed",
        repo::RepoError::Deploy { .. } => "repo_deploy_failed",
        repo::RepoError::BadUrl { .. } | repo::RepoError::UnsupportedExt { .. } => "repo_bad_url",
        // 缓存本身写不坏构建（`fetch` 自吸并重下），能冒到这里的都是缓存目录不可写一类环境问题
        repo::RepoError::Cache { .. } => "repo_cache_failed",
        repo::RepoError::Runner(_) => "ssh_failed",
    };
    Fail::new(STAGE_REPO, code, e.to_string())
}

fn run_fail(stage: &'static str, e: &RunError) -> Fail {
    match e {
        RunError::Exit { code, cmd, stderr_first } => Fail::command(stage, "command_failed", cmd, stderr_first, *code),
        other => Fail::new(stage, ssh_code(other.kind()), other.to_string()),
    }
}

/// SSH 层错误的稳定 code。名字与 `/api/env-check` 的 `items[].code` 保持一致 ——
/// 前端一次学会就能在两个地方用，不用记"体检叫 ssh_connect_failed、构建叫 connect_failed"。
fn ssh_code(k: crate::runner::RunErrorKind) -> &'static str {
    use crate::runner::RunErrorKind as K;
    match k {
        K::Connect => "ssh_connect_failed",
        K::Auth => "ssh_auth_failed",
        K::Timeout => "ssh_timeout",
        K::Sftp => "ssh_sftp_failed",
        K::LocalIo => "local_io",
        K::Protocol => "ssh_protocol",
        K::Exit => "command_failed",
    }
}

/// 组镜像时 wget 的重试配置（写进本次构建目录，通过 `WGETRC` 指给它）。
///
/// 为什么需要：实测构建机访问官方站点走的是本地代理（`downloads.immortalwrt.org`
/// 解析到 198.18.x.x），同一条 URL 单发 curl/wget 都正常，并发一上来就有请求挂死或
/// 直接失败 —— `make image` 里 opkg 要连着拉几十个包，一次挂就整个构建失败。
/// 让 wget 自己在原地重试（几秒）比整条流水线重跑一次（几分钟）便宜太多，
/// 所以这里给它 5 次机会、每次 25 s 超时、失败间隔 10 s。
/// 配置文件放在构建目录而不是 `~/.wgetrc`：不碰构建机的用户环境，删构建目录就一起没了。
pub const WGETRC_CONTENT: &str = "# 由 wrt-web-builder 生成，见 内部设计记录 04\ntries = 5\ntimeout = 25\nwaitretry = 10\ndns_timeout = 20\nretry_connrefused = on\n";

/// `make image` 实际要装的额外包 = 用户填的可选包 + 从第三方包文件里读出来的包名。
///
/// 这一步不能省，而且省了的现象特别阴：把 ipk/apk 拷进 IB 的 `packages/` 只是把包放进了
/// **本地仓库**，`make image` 仍然只装 `PACKAGES=` 里点名的那些。第一次 25.12 端到端构建
/// 就是这么“成功”的：退出码 0、manifest 173 个包、没有任何一句错，而 htop 根本不在里。
/// 所以第三方包的名字必须一并进 `PACKAGES`（名字取自包自己的元数据，见 `repo::read_meta`）。
/// 去重是因为用户可能把同一个包名既填进“可选包”又递了链接；重复名字传进去只会让日志变长。
pub fn image_packages(requested: &[String], thirdparty: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(requested.len() + thirdparty.len());
    for name in requested.iter().chain(thirdparty.iter()) {
        let name = name.trim();
        if name.is_empty() || out.iter().any(|p| p == name) {
            continue;
        }
        out.push(name.to_string());
    }
    out
}

/// `make image` 的完整命令行。几处刻意的写法（每条都对应一次真机踩坑）：
///
/// - **不用 `EXTRA_IMAGE_NAME`**：它会改产物文件名，产物就对不上官方 `images[]`，对齐校验直接失效。
/// - **`PACKAGES` 是追加语义**（spike 实测：加 curl 之后 luci-light/wpad-openssl 仍在），所以不加 `-k`。
/// - **`BIN_DIR` 指到本次构建目录**：不与 IB 缓存里可能残留的其它产物混在一起。
/// - **`FILES=<overlay 目录>`（参数 `overlay_dir`）决定配置注入进不进固件**：
///   依据是 IB 自己的 Makefile —— usage 第 51 行 `make image FILES="<path>"` → 第 340 行
///   `USER_FILES="$(FILES)"` → 第 262 行 `$(call prepare_rootfs,$(TARGET_DIR),$(USER_FILES),…)`
///   把该目录内容拷进 rootfs。少传它的后果很隐蔽（真机拆包实测抓到过）：退出码 0、
///   manifest 里 curl/htop 都在、固件能刷能启动，唯独 `/etc/uci-defaults/zzz-webbuilder` 不在里面，
///   也就是"包加对了、配置全丢"，用户刷完才发现 LAN IP 和 root 口令都没生效。
pub fn make_image_command(
    ib_root: &str,
    profile: &str,
    packages: &[String],
    out_dir: &str,
    cores: usize,
    wgetrc: &str,
    overlay_dir: Option<&str>,
) -> String {
    let mut cmd = format!(
        "cd {root} && WGETRC={wgetrc} make image PROFILE={profile} BIN_DIR={out} -j{cores}",
        wgetrc = sh_quote(wgetrc),
        root = sh_quote(ib_root),
        profile = sh_quote(profile),
        out = sh_quote(out_dir),
        cores = cores.max(1)
    );
    if !packages.is_empty() {
        // 以 '-' 开头的名字在 IB 语法里是"删掉这个包"（PACKAGES="-pkg"），API 层就该拒掉
        cmd.push_str(&format!(" PACKAGES={}", sh_quote(&packages.join(" "))));
    }
    if let Some(d) = overlay_dir.filter(|d| !d.is_empty()) {
        cmd.push_str(&format!(" FILES={}", sh_quote(d)));
    }
    cmd
}

/// ImageBuilder 的 manifest：每行一个包，形如 `<包名> - <版本>` 或 `<包名>`（也可能带 `arch`）。
pub fn parse_manifest(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let name = match line.split_once(" - ") {
            Some((n, _)) => n,
            None => line,
        };
        let name = name.split('@').next().unwrap_or(name).trim();
        if name.is_empty() || name.starts_with('#') {
            continue;
        }
        out.push(name.to_string());
    }
    out
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::ssh::SshRunner;

    fn spec() -> BuildSpec {
        BuildSpec {
            version: "24.10.7".into(),
            target: "ath79".into(),
            subtarget: "generic".into(),
            profile_key: "8dev_carambola2".into(),
            packages: vec!["curl".into(), "htop".into()],
            root_password: "Adm$in'Pw".into(),
            ..Default::default()
        }
    }

    #[test]
    fn image_command_pins_profile_out_dir_and_jobs() {
        let cmd = make_image_command(
            "/opt/wrtbuilder/ib/24.10.7-ath79-generic/immortalwrt-imagebuilder-24.10.7-ath79-generic.Linux-x86_64",
            "8dev_carambola2",
            &["curl".into(), "htop".into()],
            "/opt/wrtbuilder/builds/b1/out",
            32,
            "/opt/wrtbuilder/builds/b1/wgetrc",
            Some("/opt/wrtbuilder/builds/b1/overlay"),
        );
        // FILES 是配置注入进不进固件的唯一开关（IB Makefile 第 51/262/340 行），
        // 少了它：退出码 0、包也在，但 /etc/uci-defaults/zzz-webbuilder 不在固件里
        assert!(cmd.contains("FILES='/opt/wrtbuilder/builds/b1/overlay'"), "{cmd}");
        assert!(cmd.contains("make image PROFILE='8dev_carambola2'"), "{cmd}");
        // 下载抖动交给 wget 自己重试（WGETRC 指到构建目录里那份）
        assert!(cmd.contains("WGETRC='/opt/wrtbuilder/builds/b1/wgetrc' make image"), "{cmd}");
        assert!(cmd.contains("BIN_DIR='/opt/wrtbuilder/builds/b1/out'"), "{cmd}");
        assert!(cmd.contains("-j32"), "{cmd}");
        assert!(cmd.contains("PACKAGES='curl htop'"), "{cmd}");
        // 用了 EXTRA_IMAGE_NAME 的话产物名就对不上官方 images[] 了
        assert!(!cmd.contains("EXTRA_IMAGE_NAME"), "{cmd}");
        // 加了 PACKAGES 也不该带 -k（-k 会把默认包全去掉 → 没有 luci）
        assert!(!cmd.contains(" -k"), "{cmd}");
        for key in ["tries = 5", "timeout = 25", "waitretry = 10", "retry_connrefused = on"] {
            assert!(WGETRC_CONTENT.contains(key), "wget 重试配置少了 {key}：{WGETRC_CONTENT}");
        }
    }

    #[test]
    fn image_command_omits_packages_when_none() {
        let cmd = make_image_command("/ib", "tl_wdr7650", &[], "/b/out", 0, "/b/wgetrc", None);
        assert!(!cmd.contains("PACKAGES"), "{cmd}");
        assert!(cmd.contains("-j1"), "核数读不到时至少 1 路：{cmd}");
    }

    /// 第三方包名必须进 PACKAGES：只把文件拷进 IB 的 packages/ 不会装进固件
    /// （真机踏过：25.12 那次退出码 0、manifest 173 个包、一句错没有，htop 就是不在）
    #[test]
    fn thirdparty_names_join_the_packages_argument() {
        let req: Vec<String> = vec!["curl".into()];
        let tp: Vec<String> = vec!["htop".into()];
        assert_eq!(image_packages(&req, &tp), vec!["curl".to_string(), "htop".to_string()]);
        // 同一个名字既填在可选包里、又递了链接 → 只出现一次
        let dup: Vec<String> = vec!["htop".into()];
        assert_eq!(image_packages(&dup, &tp), vec!["htop".to_string()]);
        // 只有第三方包时也不能空（PACKAGES 压根不传 → 包不会被装）
        assert_eq!(image_packages(&[], &tp), vec!["htop".to_string()]);
        // 空字串/空白不拼进去，否则 PACKAGES='curl ' 这种丑东西会进日志
        let dirty: Vec<String> = vec![" ".into()];
        assert_eq!(image_packages(&dirty, &tp), vec!["htop".to_string()]);
    }

    #[test]
    fn image_command_quotes_paths_with_spaces() {
        let cmd = make_image_command("/ib dir", "p", &[], "/b o/out", 4, "/b o/wgetrc", Some("/b o/overlay"));
        assert!(cmd.contains("'/ib dir'") && cmd.contains("'/b o/out'"), "{cmd}");
    }

    #[test]
    fn manifest_parsing_tolerates_both_layouts() {
        let text = "# comment\nbase-files - 1:24.10.7-r1\nlibc - 1.2.5\nwpad-openssl\n\n  luci-light - 2024.1 \n";
        assert_eq!(parse_manifest(text), vec!["base-files", "libc", "wpad-openssl", "luci-light"]);
        // 契约点名的三个包要能被认出来
        let l = parse_manifest(text);
        for p in ["wpad-openssl", "luci-light"] {
            assert!(l.iter().any(|m| m == p), "{p} 没解析出来");
        }
    }

    /// 真机撞到过一次的网络失败（原文照抄）。挑出来的必须是那句 opkg 的具体报错：
    /// `Collected errors:` 只是小标题，`make: *** [Makefile:337: image] Error 2` 只是记账行，
    /// 两者都不能当"第一条报错"给用户。
    #[test]
    fn first_problem_line_picks_the_real_cause_not_make_bookkeeping() {
        let lines = [
            "Downloading https://downloads.immortalwrt.org/releases/24.10.7/packages/mips_24kc/routing/Packages.gz".into(),
            "Signature check passed.".into(),
            "Installing packages...".into(),
            "Installing libc (1.2.5-r4) to root...".into(),
            "Collected errors:".into(),
            " * opkg_download: Failed to download https://downloads.immortalwrt.org/releases/24.10.7/targets/ath79/generic/packages/libgcc1_13.3.0-r4_mips_24kc.ipk, wget returned 4.".into(),
            " * opkg_install_cmd: Cannot install package libc.".into(),
            "make[2]: *** [Makefile:232: package_install] Error 255".into(),
            "make: *** [Makefile:337: image] Error 2".into(),
        ];
        let got = first_problem_line(&lines);
        assert!(got.contains("opkg_download") && got.contains("wget returned 4"), "{got}");
        assert!(!got.starts_with("Collected"), "{got}");
        // 这种失败要被判成"重跑就好"，否则用户只能自己猜
        assert!(transient_signal(&lines).is_some(), "网络抖动没认出来");
    }

    /// 实测 24.10.7 ath79/generic 撞到的三个"假缺失"，全部来自包名带 ABI 后缀。
    /// 不处理的话每次构建都会冒一条 error 级"少了 3 个出厂包"，用户以为固件坏了。
    #[test]
    fn factory_names_tolerate_abi_suffixes() {
        let m: Vec<String> = ["libc", "libgcc1", "libustream-openssl20201210", "nftables-json", "luci-light", "wpad-openssl"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for (want, ok) in [
            ("libc", true),
            ("libgcc", true),
            ("libustream-openssl", true),
            ("nftables", true),
            ("luci-light", true),
            ("luci", true),
            ("wpad-openssl", true),
            ("firewall4", false),
            ("dnsmasq-full", false),
        ] {
            assert_eq!(provides(&m, want), ok, "provides({m:?}, {want}) 判错了");
        }
        // 后缀只允许数字或 -：允许字母的话 libc 会被 libcap 顶掉，就成了"看着在、其实没有"
        let with_cap: Vec<String> = ["libcap".to_string()].to_vec();
        assert!(!provides(&with_cap, "libc"), "libcap 不该顶掉 libc");
    }

    /// 实测 25.12.2 ath79/generic 冷缓存构建：apk 自己拉包的报错写法与 24.10 的 opkg 不一样。
    /// 只写 `wget returned 4` 的话，这类抖动不会被判成「重跑就好」，用户白等 8 分钟拿到一条红字。
    /// 实测 snapshots + airoha/an7583（2026-11-30，构建 b20261130-205632-338ccf）的真实输出。
    /// 修之前：没有任何特征命中，退化成报记账行 `package_install Error 5`，用户看不出缺什么。
    /// 修之后：必须是 `ERROR: unable to select packages:` 那段，且带齐缺失包名与依赖方。
    #[test]
    fn apk_solver_failure_is_reported_as_a_block_not_error_5() {
        let lines = real_apk_solver_log();
        let got = first_problem_line(&lines);
        assert!(got.starts_with("ERROR: unable to select packages:"), "{got}");
        assert!(got.contains("libubox20261103"), "{got}");
        assert!(got.contains("procd-ujail"), "{got}");
        assert!(got.contains("mtd"), "{got}");
        // 记账行不能混进来
        assert!(!got.contains("Error 5"), "{got}");
        // 最多 8 行，不要把后面的日志全拼上
        assert!(got.lines().count() <= 8, "{} 行", got.lines().count());
    }

    /// 依赖解不开不是网络抖动，重跑一次结果一模一样（实测那次重试也是同样报错）。
    #[test]
    fn solver_failure_is_not_treated_as_transient() {
        let lines = real_apk_solver_log();
        assert!(transient_signal(&lines).is_none(), "{:?}", transient_signal(&lines));
    }

    /// 本机模式第一轮实测（25.12.2 / x86-64）撞到的真事：apk 连官方索引都没拉到，
    /// 七个仓库全部 `unexpected end of file`，接着输出一大片 `(no such package)`。
    /// 这时**不能**按"你加的包不存在"报，也不能不重试 —— 那是下载站/链路抖动。
    #[test]
    fn unfetchable_apk_index_is_transient_not_missing_packages() {
        let lines: Vec<String> = [
            "Packages: curl 6in4 apk-openssl autocore base-files dnsmasq-full",
            "WARNING: opening /srv/ib/immortalwrt-imagebuilder-25.12.2-x86-64/packages/packages.adb: No such file or directory",
            "WARNING: updating and opening https://downloads.immortalwrt.org/releases/25.12.2/packages/x86_64/base/packages.adb: unexpected end of file",
            "WARNING: updating and opening https://downloads.immortalwrt.org/releases/25.12.2/targets/x86/64/packages/packages.adb: unexpected end of file",
            "ERROR: unable to select packages:",
            "  apk-openssl (no such package):",
            "    required by: world[apk-openssl]",
            "  curl (no such package):",
            "    required by: world[curl]",
            "  6in4 (no such package):",
            "    required by: world[6in4]",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // 两段签名都在：按抖动处理（会自动原样重试一次）
        match classify_image_failure(&lines, &["curl".into(), "6in4".into()]) {
            ImageFailure::Transient(sig) => assert!(sig.contains("unexpected end of file"), "{sig}"),
            other => panic!("应判成网络抖动，实际是 {other:?}"),
        }
        // 索引真拉到了才是"依赖解不开"
        let fetched: Vec<String> = lines
            .iter()
            .filter(|l| !l.starts_with("WARNING: updating and opening"))
            .cloned()
            .collect();
        assert!(
            matches!(classify_image_failure(&fetched, &["6in4".into()]), ImageFailure::Solver(_)),
            "索引拉到了却缺包，就该报依赖问题"
        );
    }

    /// 实测原文（构建 b20261201-153243-6abe9f）：同一条第三方归档里的 `mihomo-alpha` 与 `mihomo-meta`
    /// 都提供 `mihomo`、又互相 conflicts，两个一起进 PACKAGES 时 apk 直接无解。
    #[test]
    fn conflict_block_names_both_packages_and_the_virtual_they_fight_over() {
        let lines: Vec<String> = [
            "ERROR: unable to select packages:",
            "  mihomo-alpha-2026.08.16:",
            "    conflicts: mihomo-meta-1.19.32[mihomo=2026.08.16]",
            "    satisfies: world[mihomo-alpha]",
            "               nikki-2026.10.10-r1[mihomo]",
            "  mihomo-meta-1.19.32:",
            "    conflicts: mihomo-alpha-2026.08.16[mihomo=1.19.32]",
            "    satisfies: world[mihomo-meta]",
            "               nikki-2026.10.10-r1[mihomo]",
            "make[2]: *** [Makefile:254: package_install] Error 7",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let f = conflict_failure(&lines).expect("应当认出包互斥");
        assert_eq!(f.pkgs, vec!["mihomo-alpha", "mihomo-meta"], "版本号要去掉：{:?}", f.pkgs);
        assert_eq!(f.virtuals, vec!["mihomo"], "要说出它们争的是哪个虚拟包：{:?}", f.virtuals);
        assert!(f.block.contains("conflicts:"), "原文那段要原样带给用户：{}", f.block);
        assert!(!f.block.contains("make[2]"), "make 记账行不该混在报错段里：{}", f.block);
        // 不能落回 make_image_failed：那样用户只拿到一段 apk 原文，看不出是自己那条归档带进来的
        match classify_image_failure(&lines, &["mihomo-alpha".into(), "mihomo-meta".into(), "nikki".into()]) {
            ImageFailure::Conflict(_) => {}
            other => panic!("应判成包互斥，实际 {other:?}"),
        }
        let text = conflict_conclusion(&f, &["luci-app-nikki".into(), "mihomo-alpha".into(), "mihomo-meta".into(), "nikki".into()]);
        assert!(text.contains("mihomo-alpha、mihomo-meta"), "{text}");
        assert!(text.contains("「包名」"), "结论要说出改哪一格：{text}");
        assert!(text.contains("本地仓库"), "要说清没选中的包仍可用：{text}");
    }

    /// 缺包不是互斥（两者共用 `unable to select packages:` 这个标题）。
    /// 误判的后果：一次“仓库里压根没这个包”被说成“你自己选了两个互斥包”，用户会去改本来没错的白名单。
    #[test]
    fn missing_packages_block_is_not_a_conflict() {
        let lines: Vec<String> = [
            "ERROR: unable to select packages:",
            "  libubox20261103 (no such package):",
            "    required by: procd-ujail-2026.11.03~fb611687-r2[libubox20261103]",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert!(conflict_failure(&lines).is_none(), "缺包不应算互斥");
    }

    /// 互斥的包不全来自第三方（比如官方包与机型默认包打架）时，
    /// 不能让用户以为改「包名」框就能修。
    #[test]
    fn conflict_conclusion_without_thirdparty_packages_says_so() {
        let f = ConflictFailure {
            pkgs: vec!["wpad-openssl".into(), "wpad-mesh-openssl".into()],
            virtuals: vec!["wpad".into()],
            block: "…".into(),
        };
        let text = conflict_conclusion(&f, &["curl".into()]);
        assert!(text.contains("不全在第三方包名单里"), "{text}");
        assert!(text.contains("从可选包里去掉"), "要给得出下一步：{text}");
    }

    /// 真机原文（构建 `b20261203-213010-1af733`，OpenWrt snapshots / airoha-an7583 / nokia_xg-040g-mf-ubi）。
    /// traceback 里被计划文档省略的那几行按 Python 3.11 subprocess 的常见形态补齐，判定只依赖抄得到的行。
    /// 要钉住三件事：① 认出缺的是 `git`；② 不能被判成网络抖动（否则白跑约 3.5 分钟再重试）；
    /// ③ 报错要说清"跟用户填的配置无关"并给出补法。
    fn real_missing_git_log() -> Vec<String> {
        [
            "  Image: fit (airohaan7583)",
            "  Image: itb (airohaan7583): openwrt-airoha-an7583-nokia_xg-040g-mf-ubi-itb.bin",
            "Traceback (most recent call last):",
            "  File \"/srv/wrtbuilder/ib/openwrt-snapshots-airoha-an7583/openwrt-imagebuilder-airoha-an7583.Linux-x86_64/scripts/json_overview_image_info.py\", line 95, in <module>",
            "    git_commit = run(",
            "  File \"/usr/lib/python3.11/subprocess.py\", line 507, in run",
            "    with Popen(*popenargs, **kwargs) as process:",
            "  File \"/usr/lib/python3.11/subprocess.py\", line 1901, in _execute_child",
            "    raise child_exception_type(errno_num, err_msg, err_filename)",
            "FileNotFoundError: [Errno 2] No such file or directory: 'git'",
            "make[2]: *** [Makefile:308: /srv/wrtbuilder/builds/b1/out/profiles.json] Error 1",
            "make[1]: *** [Makefile:202: _call_image] Error 2",
            "make: *** [Makefile:382: image] Error 2",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    #[test]
    fn missing_git_is_named_and_not_retried() {
        let lines = real_missing_git_log();
        let f = missing_build_tool(&lines).expect("应当认出缺 git");
        assert_eq!(f.tool, "git", "只要命令名，不要把整行当名字：{}", f.tool);
        assert!(f.line.contains("FileNotFoundError"), "原文要带给用户：{}", f.line);
        // 确定性失败：不能落进网络抖动那条分支（那条会先自证 + 重试两次才报错）
        match classify_image_failure(&lines, &["luci".into()]) {
            ImageFailure::MissingTool(m) => assert_eq!(m.tool, "git"),
            other => panic!("应判成缺可执行文件，实际 {other:?}"),
        }
        // 本机模式：容器里没有 sudo，给 apt 命令等于递出去一句 `sudo: command not found`
        let local = missing_tool_conclusion(&f, BuilderMode::Local);
        assert!(local.contains("Dockerfile"), "本机模式指向 Dockerfile：{local}");
        assert!(!local.contains("sudo apt-get install"), "本机模式不给 sudo：{local}");
        // ssh 模式：给构建机上可直接复制的命令
        let ssh = missing_tool_conclusion(&f, BuilderMode::Ssh);
        assert!(ssh.contains("sudo apt-get install -y git"), "ssh 给可复制命令：{ssh}");
        // 共同点：说清这不是用户配置的问题，否则他会去改一个本来没错的包名
        for text in [local, ssh] {
            assert!(text.contains("与机型、选包、网络设置都无关"), "{text}");
            // git 已在体检清单里，所以要说明"为什么这次还是走到了 make"
            assert!(text.contains("已经把 `git` 当必需工具"), "{text}");
        }
    }

    /// 缺可执行文件排在抖动**之前**。顺序反了的后果很具体：
    /// 日志里只要还留着一条网络特征，就会先自证 + 重试（每次约 3.5 分钟）才给出同一个错。
    #[test]
    fn missing_tool_wins_over_transient_signal() {
        let mut lines = real_missing_git_log();
        lines.insert(0, "wget: unable to connect to host: Connection refused".to_string());
        assert!(transient_signal(&lines).is_some(), "这条日志里确实也有抖动特征");
        assert!(
            matches!(classify_image_failure(&lines, &[]), ImageFailure::MissingTool(_)),
            "缺命令是确定性的，不能按抖动重试"
        );
    }

    /// `No such file or directory` 单独出现太常见：缺一个**数据文件**（索引、.ipk）也长这样。
    /// 名字带 `/` 就不能当命令名 —— 报成"补个命令"会把人引向完全错误的方向。
    #[test]
    fn a_missing_data_file_is_not_reported_as_a_missing_command() {
        for l in [
            "FileNotFoundError: [Errno 2] No such file or directory: '/srv/ib/x86-64/packages/packages.adb'",
            "bash: /srv/wrtbuilder/ib/host/bin/mkisofs: command not found",
            "FileNotFoundError: [Errno 2] No such file or directory: ''",
        ] {
            let lines = vec![l.to_string()];
            assert!(missing_build_tool(&lines).is_none(), "不该报成缺命令：{l}");
        }
    }

    /// shell 那支也要认：`sh -c` 里缺命令的形态是 `sh: 1: X: command not found`。
    /// 拿它当真实风险的例子：路由器机型会在 IB 里编 .dts，撞到的是 `dtc`。
    #[test]
    fn shell_command_not_found_is_recognized() {
        let lines: Vec<String> = [
            "make[3]: *** [target/linux/airoha/image/Makefile:42: dtb] Error 127",
            "sh: 1: dtc: command not found",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let f = missing_build_tool(&lines).expect("应当认出缺 dtc");
        assert_eq!(f.tool, "dtc", "{:?}", f.tool);
        // 不在体检清单里的命令不能假称"体检已经会拦"，也不能把没替换的占位符丢给用户
        let text = missing_tool_conclusion(&f, BuilderMode::Ssh);
        assert!(text.contains("TOOLS_PROBE"), "要说清下一步：{text}");
        assert!(!text.contains("{tool}") && !text.contains("已经把 `git` 当必需工具"), "{text}");
    }

    /// 认不出的失败不要瞎猜，把原文交出去
    /// 自证命令是硬编码的 shell，写错了就等于失败时什么数据都拿不到，所以真跑一遍。
    /// 用一个必然连不上的地址（127.0.0.1:9 没监听）验证"取不到也要打印一行"。
    #[test]
    fn repos_probe_prints_one_line_per_repository() {
        let dir = std::env::temp_dir().join(format!("iwrt-repos-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("repositories");
        std::fs::write(&file, "http://127.0.0.1:9/packages.adb\n\n").unwrap();
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(repos_probe_command(&file.to_string_lossy()))
            .output()
            .expect("跑 /bin/sh -c");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            stdout.contains("127.0.0.1:9/packages.adb") && stdout.contains("000"),
            "每个地址都要打印一行（000 = 连不上）：{stdout:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wgetrc_probe_reads_the_readable_token_only() {
        // 两个 token 只差 NOT，判必须用完整 token，否则读不动也会被放过去
        assert!(probe_says_readable("-rw------- 1 99 users 96 Dec 1 09:31 /data/builder/builds/b/wgetrc\nIWRT_READABLE\neuid=99 egid=100"));
        assert!(!probe_says_readable("ls: cannot access '...': No such file or directory\nIWRT_NOT_READABLE\neuid=99 egid=100"));
        assert!(!probe_says_readable(""));
    }

    #[test]
    fn wgetrc_problem_grabs_the_wget_line_before_the_apk_cascade() {
        // 实测措辞（GNU Wget 1.21.3）。这条排在 apk 那一大堆 (no such package) 之前判，
        // 否则真因会被埋掉。
        let lines = vec![
            "wget: WGETRC points to /data/builder/builds/b2/wgetrc, which couldn't be accessed because of error: Permission denied.".to_string(),
            "make[3]: *** [package_install] Error 79".to_string(),
            " * resolve_conffiles: Exec resolve_conffiles hook script failed".to_string(),
        ];
        assert!(wgetrc_problem(&lines).unwrap().contains("WGETRC points to"));
        assert!(wgetrc_problem(&["nothing here".to_string()]).is_none());
    }

    #[test]
    fn unknown_failure_is_plain() {
        let lines = vec!["make[3]: *** [Makefile:42: all] Error 1".to_string()];
        assert!(matches!(classify_image_failure(&lines, &[]), ImageFailure::Plain));
    }

    /// opkg（24.10）时代的同类上游依赖错乱，写法完全不同（官方 firmware-selector 日志里出现过）。
    #[test]
    fn opkg_solver_failure_block_is_picked_too() {
        let lines = [
            "Collected errors:".to_string(),
            " * pkg_hash_check_unresolved: cannot find dependency libubox20240329 for block-mount".to_string(),
            " * satisfy_dependencies_for: Cannot satisfy the following dependencies for automount:".to_string(),
            " * libubox20240329".to_string(),
            " * opkg_install_cmd: Cannot install package automount.".to_string(),
            "make[2]: *** [Makefile:189: package_install] Error 255".to_string(),
            "make: *** [Makefile:279: manifest] Error 2".to_string(),
        ];
        let got = first_problem_line(&lines);
        assert!(got.contains("pkg_hash_check_unresolved"), "{got}");
        assert!(got.contains("libubox20240329"), "{got}");
        assert!(!got.contains("Error 255"), "{got}");
    }

    /// 实测那次：挂在 `procd-ujail` / `mtd` 这些机型默认包上，而用户加的是 `luci-app-ddns-go`。
    /// 判对了才能给出“这不是你加的包”这句话；判错的话用户会去改一个本来没错的包名。
    #[test]
    fn solver_failure_names_missing_pkgs_and_says_the_users_pkg_is_innocent() {
        let lines = real_apk_solver_log();
        let asked = ["luci-app-ddns-go".to_string(), "luci-i18n-ddns-go-zh-cn".to_string()];
        let f = solver_failure(&lines, &asked).expect("没认出 apk 依赖解不开");
        assert_eq!(f.missing, vec!["libubox20261103", "libblobmsg-json20261103", "libubus20261028"], "{:?}", f.missing);
        assert_eq!(f.required_by, vec!["procd-ujail", "mtd"], "{:?}", f.required_by);
        assert!(f.only_factory_packages(), "用户没加这两个包，不该算到他头上：{:?}", f.requested_involved);
        assert!(f.block.starts_with("ERROR: unable to select packages:"), "{}", f.block);
    }

    /// 反过来：如果挂的真是用户加的那个包，`requested_involved` 要能点名。
    #[test]
    fn solver_failure_points_at_the_package_the_user_added() {
        let lines = [
            "ERROR: unable to select packages:".to_string(),
            "  ddns-go (no such package):".to_string(),
            "    required by: luci-app-ddns-go-26.288.69563~17f97c0[ddns-go]".to_string(),
            "make[2]: *** [Makefile:266: package_install] Error 5".to_string(),
        ];
        let asked = ["luci-app-ddns-go".to_string()];
        let f = solver_failure(&lines, &asked).expect("没认出依赖解不开");
        assert_eq!(f.missing, vec!["ddns-go"], "{:?}", f.missing);
        assert_eq!(f.requested_involved, vec!["luci-app-ddns-go"], "{:?}", f.requested_involved);
        assert!(!f.only_factory_packages());
    }

    #[test]
    fn solver_failure_parses_opkg_wording() {
        let lines = [
            "Collected errors:".to_string(),
            " * pkg_hash_check_unresolved: cannot find dependency libubox20240329 for block-mount".to_string(),
            " * satisfy_dependencies_for: Cannot satisfy the following dependencies for automount:".to_string(),
            " * libubox20240329".to_string(),
            " * opkg_install_cmd: Cannot install package automount.".to_string(),
            "make[2]: *** [Makefile:189: package_install] Error 255".to_string(),
        ];
        let f = solver_failure(&lines, &[]).expect("没认出 opkg 依赖解不开");
        assert_eq!(f.missing, vec!["libubox20240329"], "{:?}", f.missing);
        assert_eq!(f.required_by, vec!["block-mount", "automount"], "{:?}", f.required_by);
    }

    #[test]
    fn pkg_version_strip_keeps_dashes_inside_names() {
        assert_eq!(strip_pkg_version("procd-ujail-2026.11.03~fb611687-r2"), "procd-ujail");
        assert_eq!(strip_pkg_version("mtd-29"), "mtd");
        assert_eq!(strip_pkg_version("kmod-nft-offload-6.18.60~abc-r1"), "kmod-nft-offload");
        assert_eq!(strip_pkg_version("libc"), "libc");
        assert_eq!(strip_pkg_version("luci-i18n-ddns-go-zh-cn"), "luci-i18n-ddns-go-zh-cn");
    }

    /// 上面两个用例用的真实日志（原样拄自 SSE 事件行）。
    fn real_apk_solver_log() -> Vec<String> {
        [
            "Building package index...".to_string(),
            "Installing packages...".to_string(),
            "ERROR: unable to select packages:".to_string(),
            "  libubox20261103 (no such package):".to_string(),
            "    required by: procd-ujail-2026.11.03~fb611687-r2[libubox20261103]".to_string(),
            "                 mtd-29[libubox20261103]".to_string(),
            "  libblobmsg-json20261103 (no such package):".to_string(),
            "    required by: procd-ujail-2026.11.03~fb611687-r2[libblobmsg-json20261103]".to_string(),
            "  libubus20261028 (no such package):".to_string(),
            "    required by: procd-ujail-2026.11.03~fb611687-r2[libubus20261028]".to_string(),
            "make[2]: *** [Makefile:266: package_install] Error 5".to_string(),
            "make[1]: *** [Makefile:195: _call_image] Error 2".to_string(),
            "make: *** [Makefile:383: image] Error 2".to_string(),
        ]
        .to_vec()
    }

    #[test]
    fn apk_style_network_failure_is_retried() {
        let lines = [
            "Installing packages...".to_string(),
            "( 77/178) Installing kmod-nft-fullcone (6.12.103.2023.05.17~07d93b62-r3)".to_string(),
            "ERROR: wget: exited with error 4".to_string(),
            "ERROR: kmod-nft-fullcone-6.12.103.2023.05.17~07d93b62-r3: unexpected end of file".to_string(),
            "1 error; 20.0 MiB in 177 packages".to_string(),
            "make[2]: *** [Makefile:254: package_install] Error 1".to_string(),
            "make: *** [Makefile:357: image] Error 2".to_string(),
        ];
        let sig = transient_signal(&lines).expect("25.12 的 apk 网络抖动没认出来");
        assert!(sig.contains("wget: exited with error 4"), "{sig}");
    }

    #[test]
    fn configuration_failures_are_not_retried() {
        // profile 拼错、包名不存在这类问题重跑一百次也是同样结果，不能浪费 4 分钟
        let lines = ["make: *** No rule to make target 'not_a_real_profile'.  Stop.".to_string()];
        assert!(transient_signal(&lines).is_none(), "{:?}", transient_signal(&lines));
        assert!(first_problem_line(&lines).contains("No rule to make target"), "{}", first_problem_line(&lines));
    }

    #[test]
    fn silent_make_still_gets_an_explanation() {
        assert!(first_problem_line(&[]).contains("没有任何输出"), "{}", first_problem_line(&[]));
        // 只有已知噪音时也不要装作无事发生
        let only_noise = ["perl: warning: Setting locale failed.".to_string()];
        assert!(!first_problem_line(&only_noise).contains("perl"), "{}", first_problem_line(&only_noise));
    }

    #[test]
    fn command_failure_text_has_the_three_parts() {
        let f = Fail::command(STAGE_IMAGE, "make_image_failed", "cd /ib && make image", "make[3]: *** [image-commands] Error 1", 2);
        assert_eq!(f.code, "make_image_failed");
        assert!(f.text.contains("make image 失败（退出码 2）"), "{}", f.text);
        assert!(f.text.contains("执行的命令：cd /ib && make image"), "{}", f.text);
        assert!(f.text.contains("第一条报错：make[3]"), "{}", f.text);
    }

    /// 结论文案要能把“上游仓库对不上”与“你加的包不存在”分开说。
    #[test]
    fn solver_conclusion_tells_whose_fault_it_is() {
        let lines = real_apk_solver_log();
        let asked = ["luci-app-ddns-go".to_string()];
        let f = solver_failure(&lines, &asked).unwrap();
        let s = solver_conclusion(&f, None);
        assert!(s.contains("机型默认包"), "{s}");
        assert!(s.contains("不是你加的包"), "{s}");
        assert!(s.contains("libubox20261103") && s.contains("mtd"), "{s}");
        // 带上索引日期时要把两边都写出来
        let with = solver_conclusion(&f, Some("官方包索引：target 2026-11-17 / arch 2026-10-26"));
        assert!(with.contains("2026-11-17") && with.contains("2026-10-26"), "{with}");

        let lines2 = [
            "ERROR: unable to select packages:".to_string(),
            "  ddns-go (no such package):".to_string(),
            "    required by: luci-app-ddns-go-26.288.69563~17f97c0[ddns-go]".to_string(),
        ];
        let f2 = solver_failure(&lines2, &asked).unwrap();
        let s2 = solver_conclusion(&f2, None);
        assert!(s2.contains("你加的包") && s2.contains("luci-app-ddns-go"), "{s2}");
        assert!(!s2.contains("机型默认包"), "{s2}");
    }

    #[test]
    fn vault_gives_secrets_exactly_once() {
        let v = SecretVault::new();
        v.put("b1", spec());
        assert_eq!(v.len(), 1);
        assert!(v.take("b1").unwrap().root_password.contains('$'));
        assert!(v.take("b1").is_none(), "第二次拿必须拿不到（口令只允许用一次）");
        v.put("b2", spec());
        v.forget("b2");
        assert!(v.is_empty());
    }

    #[tokio::test]
    async fn missing_vault_entry_fails_with_a_clear_reason() {
        // 服务重启后排队中的构建：拿不到口令要明确失败，不能默默做个没密码的固件
        let db = crate::db::open_memory().unwrap();
        db.lock().await.execute(
            "INSERT INTO builds (id, created_at, status, spec_json) VALUES ('b1',1,'running','{}')",
            [],
        ).unwrap();
        let job = BuildJob {
            cfg: Config::from_env(),
            db,
            meta: Arc::new(MetaService::new(
                Arc::new(crate::settings::Runtime::with_cfg(Config::from_env())),
                crate::db::open_memory().unwrap(),
            )),
            runner: Arc::new(SshRunner::new(Config::from_env().ssh)),
            buses: events::BusRegistry::new(),
            secrets: Arc::new(SecretVault::new()),
        };
        let err = job.load_spec("b1").await.unwrap_err();
        assert_eq!(err.code, "secrets_lost");
        assert!(err.text.contains("重启") && err.text.contains("重新提交"), "{}", err.text);
    }

    #[test]
    fn stored_spec_has_no_plaintext_password() {
        // POST /api/builds 落库前先抹口令（成功标准 7：DB 只有 crypt 哈希）
        let (sanitized, flags) = spec().sanitized_for_recipe();
        let json = serde_json::to_string(&sanitized).unwrap();
        assert!(!json.contains("Adm$in'Pw"), "落库的 spec 里还有明文：{json}");
        assert!(flags.root_password, "要记住'原本填过'，否则前端不知道要重填");
    }
}
