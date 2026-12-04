//! 工具链阶段：在**构建机上**下载 ImageBuilder、校验、解压、按组合复用。
//!
//! 为什么下载放在构建机（`内部决策记录 05` Q1）：ImageBuilder 包 100~120 MB，本工具中转一次
//! 等于两头各跑一遍带宽，还要在本机留临时文件。构建机直连下载站实测约 240 KB/s～5 MB/s。
//!
//! 复用单位是 `(version, target, subtarget)`，落在 `<ib_cache_dir>/<key>/` 下。
//! 判定复用不能只看目录在不在 —— 上次可能解压到一半被杀，所以我们写一个 `.iwrt-ib`
//! 标记文件记下"当时用的是哪个包、sha256 是什么"，并现场校验 `Makefile/scripts/
//! staging_dir/target` 四样都在。任一条不满足就重下，**不猜**。
//!
//! **官方原件（`内部设计记录 04` §9.2、本文件 §官方原件）**：解压当场还要在 `<key>/` 下（IB 根目录**外**，
//! 不参与 make）另存两份元数据 —— `.iwrt-ib-config.orig`（官方 `.config` 原件）与
//! `.iwrt-ib-packages`（官方自带的 `<IB>/packages/` 文件名清单）。它们是这个工具"每次构建先把
//! ImageBuilder 恢复到官方状态、再注入本次配置"的地基：没有原件就无从判断"机型自带的根分区大小
//! 是多少"，没有清单就不敢清 `packages/`（清错会把官方预置的 libc/kernel 删掉）。
//! 缺了就先从保留下来的 `.tar.zst` 里补（不重下 100 MB），补不出来才判不可复用。
//!
//! snapshots 的包名官方不带版本号（例如
//! `immortalwrt-imagebuilder-ath79-generic.Linux-x86_64.tar.zst`），所以文件名一律从同目录
//! `sha256sums` 里抽，绝不自己拼名字 —— 拼错的现象是工具链阶段 404，用户完全看不出为什么。

use std::time::{Duration, Instant};

use crate::config::{Config, Source};
use crate::meta::http::{FetchError, Http};
use crate::runner::{human_bytes, RunError, Runner};
use crate::spec::sh_quote;

use super::{Level, Progress};

/// 下载停滞判定：这么久没有新字节就认为远端 curl 已经死了（sshd 被重启、OOM 等）
const STALL_LIMIT: Duration = Duration::from_secs(240);
/// 单次下载上限（**所有续传尝试合计**，不是每轮重新计时）。实测 100 MB 走 240 KB/s 要 440s，给足冗余但别无限等
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(45 * 60);
/// 速率低于这个值（字节/秒）连续 [`SPEED_TIME_SECS`] 就主动断掉，交给外层续传重试。
/// 实测 2026-11-30 那次：47.9 MB 的包以 ~17 KB/s 爬，8分43秒只到 17%，ETA 49:10，最后 curl 56 中断 ——
/// 不如提前断下来从断点接着下。定 15 KB/s 是为了不卡死正常线路（实测慢线也在 30 KB/s 以上）。
const SPEED_LIMIT_BPS: u32 = 15_000;
/// 低于上面的速率持续这么久才算慢（给瞬时抖动留余地，不会因为一次卡顿就中断）
const SPEED_TIME_SECS: u32 = 30;
/// 一轮 `download()` 里最多几轮 curl。每轮都从 `.part` 断点续传，不从头开始。
/// curl 自己的 `--retry` 是在同一次传输里重试且从头开始，慢速链路上等于把已下字节全丢掉。
/// 实测更糟：`--retry 3` 配上 `--speed-time 30` 会把一轮拖成四段 30 s 的传输（~2 分钟）才交回控制权，
/// 所以只留 `--retry 1`（处理纯连接抖动），剩下的交给外面带续传的重试。
const DOWNLOAD_ATTEMPTS: u32 = 3;
/// 轮询间隔：1s 足够画出平滑进度，又不会把 SSH 打满
const POLL: Duration = Duration::from_secs(2);
/// 解压后必须存在的东西，缺一样就是解压没完成
const IB_REQUIRED: [&str; 4] = ["Makefile", "scripts", "staging_dir", "target"];
/// 预置在 `build_dir` 里的 libc / kernel 包所在目录（`make image` 的 `package_install` 第一、二行
/// 就是 `opkg install $(wildcard $(LINUX_DIR)/libc_*.ipk)`）。目录名中间两级带 arch 和 board，只能 glob。
/// 少了它现象很诡异：`opkg install` 一个参数都没有，报"the install command requires at least one argument"，
/// 看起来像包名写错，其实是工具链被删过。
const IB_KERNEL_GLOB: &str = "build_dir/target-*/linux-*";
const IB_KERNEL_LABEL: &str = "build_dir/*/linux-*（预置的 libc/kernel 包）";
/// 缓存有效性标记文件（放在 `<ib_cache_dir>/<key>/` 里）
const READY_MARKER: &str = ".iwrt-ib";
/// 官方 `.config` 原件（解压当场另存；`build::imagefmt` 每次以它为基线重写）
pub const CONFIG_ORIG: &str = ".iwrt-ib-config.orig";
/// 上一次我们写回 `<IB>/.config` 的内容（用来识别"这份缓存被外部改过"）
pub const CONFIG_LAST: &str = ".iwrt-ib-config.last";
/// 官方自带的 `<IB>/packages/` 文件名清单（一行一个；`purge_shared_ib_state` 按它决定该留什么）
pub const PACKAGES_ALLOWLIST: &str = ".iwrt-ib-packages";
/// `<IB>/packages/` 里 make 自己生成的索引文件（为什么照删见下面 [`purge_ib_packages`]）
pub const IB_INDEX_FILES: [&str; 5] = [
    "Packages",
    "Packages.gz",
    "Packages.sig",
    "Packages.bin",
    "packages.adb",
];

/// `<ib_cache_dir>/<key>/<name>`：三份元数据都放这里 —— IB 根目录之外，
/// 既不会被 make 读到，也不会被 ImageBuilder 自己的 `clean` 牵连。
pub fn sidecar_path(ib_dir: &str, name: &str) -> String {
    format!("{}/{}", ib_dir.trim_end_matches('/'), name)
}

/// 官方 `.config` 原件的路径（`imagefmt::apply` 的基线）
pub fn config_orig_path(ib_dir: &str) -> String {
    sidecar_path(ib_dir, CONFIG_ORIG)
}

/// 上次写回的 `.config` 快照路径（手改探测用）
pub fn config_last_path(ib_dir: &str) -> String {
    sidecar_path(ib_dir, CONFIG_LAST)
}

/// 官方包清单路径（`packages/` 清理的白名单）
pub fn packages_allowlist_path(ib_dir: &str) -> String {
    sidecar_path(ib_dir, PACKAGES_ALLOWLIST)
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("拿不到 {url}：{reason}")]
    Fetch { url: String, reason: String },

    #[error("官方 {url} 里没有 ImageBuilder 条目；这个 target/subtarget 可能不提供工具链")]
    NoEntry { url: String },

    #[error("下载失败（curl 退出码 {rc}）：{detail}")]
    DownloadFailed { rc: i32, detail: String },

    #[error("下载停滞：{secs}s 没有新字节（下载进程可能已经被杀掉）")]
    Stalled { secs: u64 },

    #[error("下载超过 {secs}s 上限，已主动中止并清掉半成品")]
    TimedOut { secs: u64 },

    #[error("sha256 校验不通过：期望 {want}，实际 {got}。坏包已删除，下次会重下")]
    ShaMismatch { want: String, got: String },

    #[error("解压后的 ImageBuilder 目录不完整（缺 {}），目录 {}。已清掉，下次会重下", .missing.join(" "), .dir)]
    ExtractIncomplete { missing: Vec<String>, dir: String },

    #[error("命令执行失败：{0}")]
    Runner(#[from] RunError),

    #[error(
        "没能从 ImageBuilder 里取出官方原件（{detail}）。\n\
         这些是每次构建「先恢复官方状态再注入」的地基，缺了不敢接着用这份缓存。\n\
         修法：删掉 ib/ 缓存里这个组合的目录重新构建（会自动重下载）"
    )]
    OfficialCopies { detail: String },
}

impl From<FetchError> for ToolError {
    fn from(e: FetchError) -> Self {
        let (url, reason) = match &e {
            FetchError::NotFound { url } => (url.clone(), "官方没有这个文件（404）".into()),
            FetchError::Unreachable { url, reason } => {
                (url.clone(), format!("连不上官方站：{reason}"))
            }
            FetchError::HttpStatus { url, status } => {
                (url.clone(), format!("官方返回 HTTP {status}"))
            }
            FetchError::Parse { url, reason } => (url.clone(), format!("内容解析失败：{reason}")),
        };
        ToolError::Fetch { url, reason }
    }
}

/// 一次工具链准备的结果。
#[derive(Debug, Clone)]
pub struct IbRef {
    /// `<version>-<target>-<subtarget>`，同时是缓存目录名
    pub key: String,
    /// `<ib_cache_dir>/<key>`
    pub dir: String,
    /// 解压出来的 ImageBuilder 根目录（`<dir>/immortalwrt-imagebuilder-…`）
    pub root: String,
    /// 下载下来的 `.tar.zst`（保留，用于日后核对；LRU 会连目录一起清）
    pub tar: String,
    pub url: String,
    pub sha256: String,
    /// 是否命中缓存（true 表示这次没下载也没解压）
    pub reused: bool,
    /// 包体大小（HEAD 拿到的 content-length，可能没有）
    pub size: Option<u64>,
}

/// 工具链缓存目录名（= `builds.ib_key`）。
///
/// **必须带源 slug**：两个源的版本号完全相同（24.10.7、25.12.2 两边都有），
/// 不带 slug 的话 ImmortalWrt 与 OpenWrt 会抢同一个 `ib_cache/<key>/` 目录。
/// 后果不是"下次重下"那么轻：`purge_shared_ib_state` 是按「上一次是什么状态」清理的，
/// 两个源交替用同一目录，会让一次构建看到另一源的 `.config` 与 `packages/`。
pub fn ib_key(source: Source, version: &str, target: &str, subtarget: &str) -> String {
    format!("{}-{version}-{target}-{subtarget}", source.slug())
}

/// 目标目录（`releases/24.10.7/targets/ath79/generic/`），用于拼 `sha256sums` 与包体 URL。
pub fn target_dir_path(base_for_version: &str) -> String {
    format!("{}/targets/", base_for_version.trim_end_matches('/'))
}

/// 从官方 `sha256sums` 里挑出 ImageBuilder 那一行，返回 `(文件名, sha256)`。
///
/// 官方格式两种分隔都见过：`<hash> *<name>`（busybox sha256sum 二进制模式）和
/// `<hash>  <name>`。`*` 必须剥掉，否则拿它去拼 URL 会 404（spike 时踩过）。
pub fn parse_imagebuilder_entry(shasums: &str, url: &str) -> Result<(String, String), ToolError> {
    let mut found: Vec<(String, String)> = Vec::new();
    for line in shasums.lines() {
        let line = line.trim_end_matches('\r');
        if !line.contains("imagebuilder") || !line.contains(".tar.zst") {
            continue;
        }
        let mut it = line.split_whitespace();
        let (Some(hash), Some(name)) = (it.next(), it.next()) else {
            continue;
        };
        let name = name.trim_start_matches(['*', '=']);
        if hash.len() == 64 && name.ends_with(".tar.zst") {
            found.push((name.to_string(), hash.to_lowercase()));
        }
    }
    found.into_iter().next().ok_or_else(|| ToolError::NoEntry {
        url: url.to_string(),
    })
}

/// 读 `<dir>/.iwrt-ib` 标记（不存在返回 None）。
pub fn parse_ready_marker(text: &str) -> Option<ReadyMarker> {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(&format!("{key}=")))
            .map(|v| v.trim().to_string())
    };
    Some(ReadyMarker {
        file: get("file")?,
        sha256: get("sha256")?,
        root: get("root")?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyMarker {
    pub file: String,
    pub sha256: String,
    pub root: String,
}

/// 准备（或复用）某个组合的 ImageBuilder。
///
/// `http` 必须是**该源**的访问器（`MetaService::http_for(source)`）：
/// 工具链文件名一律从该源的 `sha256sums` 里读（`immortalwrt-imagebuilder-…` /
/// `openwrt-imagebuilder-…`，snapshots 都不带版本号），拿错站的清单就会 404 或装错工具链。
// 参数已经到 8 个（多出来的就是 source）。不打包成 struct 的理由：
// 调用点只有流水线一处 + 集成测试几处，包一层反而要把 cfg/http/runner 再搬一遍；
// 真正容易错的"源"参数已被放在**第一位**，漏传会直接编译不过。
#[allow(clippy::too_many_arguments)]
pub async fn prepare(
    source: Source,
    cfg: &Config,
    http: &Http,
    runner: &dyn Runner,
    version: &str,
    target: &str,
    subtarget: &str,
    sink: &dyn Progress,
) -> Result<IbRef, ToolError> {
    let key = ib_key(source, version, target, subtarget);
    let dir = format!("{}/{}", cfg.ib_cache_dir.trim_end_matches('/'), key);
    let rel_dir = format!(
        "{}targets/{target}/{subtarget}/",
        crate::meta::versions::base_path_for(version)
    );

    // 1. 官方 sha256sums → 真实包名 + 期望哈希
    let shasums_path = format!("{rel_dir}sha256sums");
    let shasums_url = http.url(&shasums_path);
    sink.line(Level::Info, &format!("读取官方校验清单 {shasums_url}"));
    let shasums = http.text(&shasums_path).await?;
    let (file, sha256) = parse_imagebuilder_entry(&shasums, &shasums_url)?;
    sink.line(
        Level::Info,
        &format!("ImageBuilder 包：{file}（sha256 {}…）", &sha256[..12]),
    );

    let tar = format!("{dir}/{file}");
    let url = format!("{}{file}", http.url(&rel_dir));
    let size = http.head_len(&format!("{rel_dir}{file}")).await;

    // 2. 缓存判定：标记文件说"当时就是这套"，解压结果四样都在，官方原件也在（缺了先补）
    if let Some(m) = read_ready(runner, &dir).await? {
        let stale_pkg = m.file != file || m.sha256 != sha256;
        let root_good = !stale_pkg && root_ok(runner, &m.root).await?;
        let has_official = root_good && ensure_official_copies(runner, &dir, &tar, sink).await?;
        if stale_pkg || !root_good || !has_official {
            let why = if stale_pkg {
                "缓存里记的是另一个包（官方换过文件或版本）"
            } else if !root_good {
                "上次解压的目录不完整"
            } else {
                "缺官方 .config 原件与 packages/ 清单，而且从包体里补不出来"
            };
            sink.line(Level::Warn, &format!("ib/{key} 不能复用：{why}，重新下载"));
        } else {
            sink.line(
                Level::Info,
                &format!("复用 ib/{key}（已就绪，跳过下载与解压）：{}", m.root),
            );
            // 命中缓存也要把标记 touch 一遍：`build::retention` 按 `.iwrt-ib` 的 mtime 排 LRU，
            // 不 touch 的话"天天在用"的组合会被当成最久没用的先删掉，下次就得重下 100 MB。
            let marker = format!("{dir}/{READY_MARKER}");
            if let Err(e) = runner.exec(&format!("touch {}", sh_quote(&marker))).await {
                sink.line(Level::Warn, &format!("touch {marker} 失败（不影响本次构建，只影响 ib/ 缓存的 LRU 判断）：{e}"));
            }
            return Ok(IbRef {
                key,
                dir,
                root: m.root,
                tar,
                url,
                sha256,
                reused: true,
                size,
            });
        }
    }

    // 3. 下载（在构建机上 curl，本工具只轮询进度）
    download(runner, &dir, &tar, &url, &sha256, size, sink).await?;

    // 4. 解压
    let root = extract(runner, &dir, &tar, &file, sink, &key).await?;

    // 4b. 钉下"官方状态长什么样"：只有刚解压完的这一刻，`<root>/.config` 与
    //     `<root>/packages/` 一定是官方原样（之后 `.config` 会被我们改、`packages/` 会被构建污染）。
    save_official_copies(runner, &dir, &root).await?;

    // 5. 写复用标记
    let marker = format!(
        "file={file}\nsha256={sha256}\nroot={root}\nprepared_at={}\n",
        crate::db::now_ts()
    );
    runner
        .write_text(&format!("{dir}/{READY_MARKER}"), &marker)
        .await?;
    sink.line(Level::Info, &format!("ib/{key} 已就绪：{root}"));

    Ok(IbRef {
        key,
        dir,
        root,
        tar,
        url,
        sha256,
        reused: false,
        size,
    })
}

/// 在构建机上下载并校验包体。
///
/// `pub` 是给集成测试留的口：要拿故意写错的 sha256 验证坏包不会留在缓存里。
pub async fn download(
    runner: &dyn Runner,
    dir: &str,
    tar: &str,
    url: &str,
    want_sha: &str,
    total: Option<u64>,
    sink: &dyn Progress,
) -> Result<(), ToolError> {
    runner.mkdir_p(dir).await?;
    let part = format!("{tar}.part");
    let work = format!("{dir}/.dl");
    runner.mkdir_p(&work).await?;
    let script = format!("{work}/download.sh");
    let log = format!("{work}/download.log");
    let rc = format!("{work}/download.rc");
    let pid = format!("{work}/download.pid");

    // 包体本身已经下过（标记失效但包还在，例如换了缓存 key 之外的原因重准备）：
    // 校验通过就跳过下载，只重跑解压。100 MB 的 sha256sum 在构建机上约 1s，
    // 而重新下载实测要 440s。
    if let Some(existing) = runner.remote_size(tar).await? {
        if existing > 0 && remote_sha(runner, tar).await.as_deref() == Some(want_sha) {
            sink.line(
                Level::Info,
                &format!(
                    "复用已下载的包体 {}（校验通过，只重跑解压）",
                    human_bytes(existing)
                ),
            );
            return Ok(());
        }
        sink.line(Level::Warn, "已存在的包体校验不过，删掉重下");
        runner.exec(&format!("rm -f {}", sh_quote(tar))).await?;
    }

    // 残留清理：只清本轮的状态文件。**故意不清 `.part`** —— 清了就等于把断点丢了。
    // 实测 2026-11-30 那次：47.9 MB 下到 17% 被掐断（curl 56），从头重来要多等 40 分钟。
    for f in [&log, &rc, &pid, &script] {
        runner.exec(&format!("rm -f {}", sh_quote(f))).await?;
    }
    // 断点只对**同一个包**有效：snapshots 每天换文件，续传半个新包只会得到一个永远校验不过的文件。
    // 所以把目标 sha256 记在旁边的 meta 里，对不上就作废。
    let meta = format!("{part}.meta");
    if runner.remote_size(&part).await?.unwrap_or(0) > 0 {
        let held = runner
            .exec(&format!("cat {} 2>/dev/null || true", sh_quote(&meta)))
            .await?;
        if held.stdout.trim() != want_sha {
            sink.line(Level::Info, "上次的断点属于另一个包（官方换过快照），作废重下");
            for f in [&part, &meta] {
                runner.exec(&format!("rm -f {}", sh_quote(f))).await?;
            }
        }
    }

    let size_hint = total.map(human_bytes).unwrap_or_else(|| "未知".into());
    // 整个下载（含所有续传尝试）的预算，每轮重新计时就等于无限等
    let started = Instant::now();
    let deadline = started + DOWNLOAD_LIMIT;
    let mut attempt: u32 = 0;

    // 最多 DOWNLOAD_ATTEMPTS 轮：curl 自带的 `--retry` 是在同一次传输里重试且从头开始，
    // 慢速链路上等于每轮把已下字节全丢掉。这里外层自己续传，每轮用 `-C -` 接着下。
    loop {
        attempt += 1;
        // 每轮开头清 rc/pid：不清的话会读到上一轮的退出码，把还在跑的下载当成已结束
        for f in [&rc, &pid] {
            runner.exec(&format!("rm -f {}", sh_quote(f))).await?;
        }
        let resumed = runner.remote_size(&part).await?.unwrap_or(0);
        // 断点可能其实已经是完整包：08 那类"下载中途 kill 后端"的场景里，远端 curl 是我们
        // nohup 起来的孤儿进程，服务端死了它照跑不误，把包下完就走了。下一次构建拿着
        // 完整断点再 `curl -C -`，等于从文件末尾续传 → 站方回 416 → curl 退出码 22，
        // 于是"包明明在盘上，构建却永远起不来"。所以每轮开头先算断点 sha：对上就直接进校验收尾。
        // 100 MB 的 sha256sum 在构建机上约 1 s（283 行的复用路径同款判断），比白下 100 MB 便宜得多。
        if resumed > 0 {
            let pre = runner
                .exec(&format!("sha256sum {}", sh_quote(&part)))
                .await?;
            if pre.stdout.split_whitespace().next().unwrap_or_default() == want_sha {
                sink.line(
                    Level::Info,
                    "断点其实已经是完整包（上次下载其实跑完了，多半是重启后端时 curl 还在远端继续跑），跳过下载直接校验",
                );
                break;
            }
        }
        // 记下这份断点属于哪个包，下次（包括服务重启后）才能判断能不能接着用
        runner.write_text(&meta, want_sha).await?;
        // `-C -` 只在已有断点时用：有的站不支持 Range，curl 会直接报 33
        let script_body = download_script(&pid, &log, &rc, &part, url, resumed > 0);
        // 把下载脚本写成文件再执行：命令行里套两层引号迟早出错，而且报错时
        // "哪条命令失败了"很难说清 —— 文件版本出问题时可以直接 cat 出来看。
        runner.write_text(&script, &script_body).await?;

        if attempt == 1 {
            sink.line(Level::Info, &format!("开始下载 {url}（{size_hint}）"));
            // 跳过了服务重启的情况：上一轮（甚至上一进程）留下的断点还在。
            // 不说明的话，日志里只看到“下载完了”，用户不知道刚才其实只下了零头。
            if resumed > 0 {
                sink.line(
                    Level::Info,
                    &format!("发现上次留下的断点（已 {}），从断点继续", human_bytes(resumed)),
                );
            }
        } else {
            sink.line(
                Level::Info,
                &format!("第 {attempt} 轮下载：{}", if resumed > 0 { format!("从断点继续，已下 {}", human_bytes(resumed)) } else { "从头开始".into() }),
            );
        }

        let started_proc = runner
            .exec_checked(&format!("nohup sh {} >/dev/null 2>&1 & echo STARTED", sh_quote(&script)))
            .await?;
        if !started_proc.stdout.contains("STARTED") {
            return Err(ToolError::DownloadFailed {
                rc: -1,
                detail: format!("启动下载脚本失败：{}", started_proc.first_problem_line()),
            });
        }

        let rc_curl = match poll_once(
            runner,
            &Attempt { pid_path: &pid, rc_path: &rc, part: &part, resumed_from: resumed },
            total,
            deadline,
            sink,
        )
        .await
        {
            Ok(c) => c,
            Err(ToolError::TimedOut { secs }) | Err(ToolError::Stalled { secs }) if attempt < DOWNLOAD_ATTEMPTS => {
                sink.line(
                    Level::Warn,
                    &format!("本轮下载已中断（{secs}s 没进展或超总时限），保留断点，下一轮续传"),
                );
                continue;
            }
            Err(e) => return Err(e),
        };
        if rc_curl == 0 {
            break;
        }

        let tail = runner
            .exec(&format!("tail -c 400 {} 2>/dev/null", sh_quote(&log)))
            .await?;
        // 33 = 站不支持 Range：断点留着也没用，删了不续传重来
        if rc_curl == 33 {
            sink.line(Level::Warn, "下载站不支持断点续传（curl 33），作废断点从头下");
            for f in [&part, &meta] {
                runner.exec(&format!("rm -f {}", sh_quote(f))).await.ok();
            }
            if attempt < DOWNLOAD_ATTEMPTS {
                continue;
            }
        }
        // 22 + 已有断点：多半是断点字节数已到（或超过）文件大小，续传被站方拒绝（416）。
        // 每轮开头的 sha 预检已接住"断点是完整好包"的情况；走到这里说明断点要么内容坏了、
        // 要么站方文件换过 —— 续传永远修不好它，作废从头下。
        if rc_curl == 22 && resumed > 0 {
            sink.line(Level::Warn, "续传被下载站拒绝（curl 22，通常是断点已到文件末尾但内容对不上），作废断点从头下");
            for f in [&part, &meta] {
                runner.exec(&format!("rm -f {}", sh_quote(f))).await.ok();
            }
            if attempt < DOWNLOAD_ATTEMPTS {
                continue;
            }
        }
        if curl_retryable(rc_curl) && attempt < DOWNLOAD_ATTEMPTS {
            let held = runner.remote_size(&part).await?.unwrap_or(0);
            sink.line(
                Level::Warn,
                &format!(
                    "第 {attempt} 轮下载失败：{}；已下 {}，续传再试",
                    describe_curl(rc_curl, &tail.stdout),
                    human_bytes(held)
                ),
            );
            continue;
        }
        return Err(ToolError::DownloadFailed {
            rc: rc_curl,
            detail: format!(
                "{}（共试了 {attempt} 轮）",
                describe_curl(rc_curl, &tail.stdout)
            ),
        });
    };

    // 校验：让构建机自己算，我们只比字符串。校验不过必须删掉 ——
    // 留着它下次还会被 sha256 判定为坏包，或者更糟：被当成好包解压出一堆残缺文件。
    let sum = runner
        .exec_checked(&format!("sha256sum {}", sh_quote(&part)))
        .await?;
    let got = sum
        .stdout
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    if got != want_sha {
        // 断点拼坏了（或属于另一个包）：连 meta 一起删，下一轮从 0 开始，
        // 不然会拿着同一个坏断点续传出一个永远校验不过的文件
        runner
            .exec(&format!("rm -f {} {}", sh_quote(&part), sh_quote(&meta)))
            .await
            .ok();
        return Err(ToolError::ShaMismatch {
            want: want_sha.to_string(),
            got,
        });
    }
    let done_bytes = runner.remote_size(&part).await?.unwrap_or(0);
    sink.line(
        Level::Info,
        &format!(
            "下载完成并校验通过：{}，耗时 {:.0}s（{} 轮）",
            human_bytes(done_bytes),
            started.elapsed().as_secs_f64(),
            attempt
        ),
    );
    // 断点已经变成正式包体，旁边的 meta 就没用了
    runner.exec(&format!("rm -f {}", sh_quote(&meta))).await.ok();
    runner
        .exec_checked(&format!("mv {} {}", sh_quote(&part), sh_quote(tar)))
        .await?;
    // 下载成功就别把日志留在 ib/ 里占地
    runner
        .exec(&format!("rm -rf {}", sh_quote(&work)))
        .await
        .ok();
    Ok(())
}

/// 生成构建机上的下载脚本。
///
/// `resume=true` 加 `-C -`（从 `.part` 接着下）。慢速熔断（`--speed-limit/--speed-time`）
/// 是一直开着的：实测最坑的不是“链路断了”，而是“以 17 KB/s 再爬四十分钟后断”。
fn download_script(pid: &str, log: &str, rc: &str, part: &str, url: &str, resume: bool) -> String {
    let resume_opt = if resume { " -C -" } else { "" };
    format!(
        "#!/bin/sh\n# 由 wrt-web-builder 生成：下载 ImageBuilder\n\
         echo $$ > {pid}\n\
         curl -fSL --connect-timeout 20 --retry 1 --retry-delay 5 \
           --speed-limit {SPEED_LIMIT_BPS} --speed-time {SPEED_TIME_SECS}{resume_opt} \
           -o {part} {url} >> {log} 2>&1\n\
         echo $? > {rc}\n",
        pid = sh_quote(pid),
        resume_opt = resume_opt,
        part = sh_quote(part),
        url = sh_quote(url),
        log = sh_quote(log),
        rc = sh_quote(rc),
    )
}

/// 轮询本次尝试的结局，返回 curl 退出码。超总时限 / 停滞则中断并**保留断点**。
///
/// 停滞只在**本次尝试**内算：续传后字节数会跳，跟上一轮比没意义。
/// 进度里的速率按本轮新增字节算，不然续传时会报出一个虚高的平均值。
/// 一次下载尝试的落点。收成结构体是因为这几个值总是一起飞：
/// pid 文件、退出码文件、断点文件、断点已有字节数（8 个参数的函数在 Rust 里通常说明少了一层结构）。
struct Attempt<'a> {
    pid_path: &'a str,
    rc_path: &'a str,
    part: &'a str,
    resumed_from: u64,
}

async fn poll_once(
    runner: &dyn Runner,
    at: &Attempt<'_>,
    total: Option<u64>,
    deadline: Instant,
    sink: &dyn Progress,
) -> Result<i32, ToolError> {
    let started = Instant::now();
    let mut last_bytes = at.resumed_from;
    let mut last_change = Instant::now();
    loop {
        if Instant::now() > deadline {
            abort_download(runner, at.pid_path, at.part, true).await;
            return Err(ToolError::TimedOut {
                secs: DOWNLOAD_LIMIT.as_secs(),
            });
        }
        if let Some(c) = read_rc(runner, at.rc_path).await? {
            // 落码这刻补一条**对齐终值**的进度再返回：下载常常在两次轮询之间跑完，
            // 不补的话最后一条事件停在上一轮的字节数上，前端进度条永远差一截（真机实测停在 95%）。
            // `max(last_bytes)` 防回退：失败路径上 .part 可能已被清（rc 33 作废重来那类），
            // 别把进度从 100% 拉回 0。
            let final_bytes = runner.remote_size(at.part).await?.unwrap_or(0).max(last_bytes);
            let secs = started.elapsed().as_secs_f64().max(0.001);
            sink.progress(
                final_bytes,
                total,
                (final_bytes.saturating_sub(at.resumed_from) as f64 / secs) as u64,
                "下载 ImageBuilder",
            );
            return Ok(c);
        }
        let got = runner.remote_size(at.part).await?.unwrap_or(0);
        if got != last_bytes {
            last_bytes = got;
            last_change = Instant::now();
        }
        let secs = started.elapsed().as_secs_f64().max(0.001);
        sink.progress(
            got,
            total,
            (got.saturating_sub(at.resumed_from) as f64 / secs) as u64,
            "下载 ImageBuilder",
        );
        if last_change.elapsed() > STALL_LIMIT {
            abort_download(runner, at.pid_path, at.part, true).await;
            return Err(ToolError::Stalled {
                secs: STALL_LIMIT.as_secs(),
            });
        }
        tokio::time::sleep(POLL).await;
    }
}

/// 解压并校验目录完整性，返回 ImageBuilder 根目录。
async fn extract(
    runner: &dyn Runner,
    dir: &str,
    tar: &str,
    file: &str,
    sink: &dyn Progress,
    key: &str,
) -> Result<String, ToolError> {
    // 期望的根目录名 = 包名去掉 .tar.zst；万一官方改了内部结构，下面会用 ls 兜底
    let expect_root = format!("{dir}/{}", file.trim_end_matches(".tar.zst"));
    sink.line(Level::Info, "解压 ImageBuilder（tar -I zstd，实测约 6s）");
    runner
        .exec_checked(&format!(
            "rm -rf {} && tar -I zstd -xf {} -C {}",
            sh_quote(&expect_root),
            sh_quote(tar),
            sh_quote(dir)
        ))
        .await?;

    let root = if root_ok(runner, &expect_root).await? {
        expect_root
    } else {
        // 兜底：以实际解出来的目录为准（只认 ib/<key>/ 下的第一个目录）
        let listing = runner
            .exec(&format!("ls -d {}/*/ 2>/dev/null | head -1", sh_quote(dir)))
            .await?;
        let found = listing.stdout.trim().trim_end_matches('/').to_string();
        if found.is_empty() || !root_ok(runner, &found).await? {
            let missing = missing_paths(
                runner,
                if found.is_empty() {
                    &expect_root
                } else {
                    &found
                },
            )
            .await?;
            runner.exec(&format!("rm -rf {}", sh_quote(dir))).await.ok();
            return Err(ToolError::ExtractIncomplete {
                missing,
                dir: format!("ib/{key}"),
            });
        }
        sink.line(
            Level::Warn,
            &format!("解压出的目录名与包名不一致，按实际目录 {} 继续", found),
        );
        found
    };
    Ok(root)
}

// ---------------------------------------------------------- 官方原件（恢复的地基）----

/// 解压当场把两份官方原件存进 `<ib_cache_dir>/<key>/`：官方 `.config` 与官方自带的
/// `packages/` 文件名清单。
///
/// 为什么必须在解压完这一刻做：这份缓存是跨构建共享的，之后 `<IB>/.config` 会被我们每轮重写
/// （开「根分区大小」覆盖时还会删掉机型自带那一行，删了就没有回头路），`packages/` 可能被
/// 上一条构建残留的第三方包污染（见 `内部设计记录 04` §4.6）。不先把"官方原样"钉下来，
/// 下一次构建就无从判断"机型自带的值到底是多少"、也不敢清 `packages/`（清错会把预置的
/// libc/kernel 删掉，现象是 `make image` 里报一句与真因毫不相干的 opkg 用法错误）。
pub async fn save_official_copies(
    runner: &dyn Runner,
    dir: &str,
    root: &str,
) -> Result<(), ToolError> {
    let orig = config_orig_path(dir);
    let cp = runner
        .exec(&format!(
            "cp -f {} {}",
            sh_quote(&format!("{root}/.config")),
            sh_quote(&orig)
        ))
        .await?;
    if !cp.ok() {
        return Err(ToolError::OfficialCopies {
            detail: format!("复制 {root}/.config 失败：{}", cp.first_problem_line()),
        });
    }
    let listing = runner
        .exec(&format!(
            "find {} -maxdepth 1 -type f -printf '%f\\n' 2>/dev/null",
            sh_quote(&format!("{root}/packages"))
        ))
        .await?;
    // `find` 报错（目录不在、没权限）不能当成"官方就是没带包"：写进白名单就是空的，
    // 下次清理会把 packages/ 里的东西全删掉。宁可在这一关就报出来。
    if !listing.ok() {
        return Err(ToolError::OfficialCopies {
            detail: format!(
                "列 {root}/packages 失败：{}",
                listing.first_problem_line()
            ),
        });
    }
    runner
        .write_text(&packages_allowlist_path(dir), &join_allowlist(&split_names(&listing.stdout)))
        .await?;
    Ok(())
}

/// 命中缓存但缺官方原件（本次改动上线前建的缓存）：从保留下来的 `.tar.zst` 里补。
///
/// 返回 `false` = 补不出来，调用方会判这份缓存不可复用；但走下载路径时
/// `download()` 开头会先校已存在包体的 sha256，对上就只重跑解压，不会白下 100 MB。
/// 补的成本只有两次读包体（实测 x86 54 MB / ath79 105 MB，几秒）。
async fn ensure_official_copies(
    runner: &dyn Runner,
    dir: &str,
    tar: &str,
    sink: &dyn Progress,
) -> Result<bool, RunError> {
    if runner.remote_exists(&config_orig_path(dir)).await?
        && runner.remote_exists(&packages_allowlist_path(dir)).await?
    {
        return Ok(true);
    }
    if runner.remote_size(tar).await?.unwrap_or(0) == 0 {
        return Ok(false);
    }
    let listing = runner
        .exec(&format!("tar -I zstd -tf {} 2>/dev/null", sh_quote(tar)))
        .await?;
    if !listing.ok() {
        return Ok(false);
    }
    let Some(member) = parse_config_member(&listing.stdout) else {
        return Ok(false);
    };
    let work = format!("{dir}/.sidecar");
    runner.mkdir_p(&work).await?;
    // 只解那一个成员（几 KB），不解整包；解完直接把 `<root>/.config` 挪到元数据位置
    let cmd = format!(
        "tar -I zstd -xf {tar} -C {work} {member} && mv {from} {orig} && rm -rf {work}",
        tar = sh_quote(tar),
        work = sh_quote(&work),
        member = sh_quote(&member),
        from = sh_quote(&format!("{work}/{member}")),
        orig = sh_quote(&config_orig_path(dir)),
    );
    let out = runner.exec(&cmd).await?;
    if !out.ok() {
        runner.rm_rf(&work, dir).await.ok();
        return Ok(false);
    }
    let names = parse_packages_allowlist(&listing.stdout);
    runner
        .write_text(&packages_allowlist_path(dir), &join_allowlist(&names))
        .await?;
    sink.line(
        Level::Info,
        "已从包体里补出官方 .config 原件与 packages/ 清单（老缓存升级，没重下也没重解压）",
    );
    Ok(true)
}

/// 从 `tar -tf` 的清单里找出顶层那个 `.config` 成员（形如 `<root>/.config`）。
/// `<root>/target/…/.config`、`<root>/build_dir/…/.config` 这类嵌套的**不算** ——
/// 它们不是 make 读的那一份。
pub fn parse_config_member(listing: &str) -> Option<String> {
    listing
        .lines()
        .map(str::trim)
        .find(|l| {
            let l = l.trim_end_matches('/');
            let path = l.strip_prefix("./").unwrap_or(l);
            let mut it = path.split('/');
            it.next().is_some_and(|h| !h.is_empty()) && it.next() == Some(".config") && it.next().is_none()
        })
        .map(str::to_string)
}

/// 从 `tar -tf` 的清单里挑出官方自带的包文件名：`<root>/packages/<文件>` → `<文件>`。
/// 目录成员（以 `/` 结尾）与更深一层的（`packages/<子目录>/…`）不算 ——
/// 实测官方 IB 的 `packages/` 就是平铺的（24.10.7 ath79 = `Packages`、`README.md`；
/// 25.12.2 x86 = `README.md`、`base-files-*.apk`、`kernel-*.apk`、`libc-*.apk`）。
pub fn parse_packages_allowlist(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|l| {
            let l = l.trim_end_matches('/');
            if l.ends_with('/') {
                return None;
            }
            let path = l.strip_prefix("./").unwrap_or(l);
            let mut it = path.split('/');
            let head = it.next()?;
            if head.is_empty() || it.next()? != "packages" {
                return None;
            }
            let name = it.next()?;
            if name.is_empty() || it.next().is_some() {
                return None;
            }
            Some(name.to_string())
        })
        .collect()
}

/// 拆 `find -printf '%f\n'` 的输出（一行一个名字，顺带挡掉名字里带 `/` 的意外）。
fn split_names(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains('/') && *l != "." && *l != "..")
        .map(str::to_string)
        .collect()
}

/// 白名单文件的写法：排序（下次好 diff）、一行一个、以换行结尾。
pub fn join_allowlist(names: &[String]) -> String {
    let mut sorted: Vec<&String> = names.iter().collect();
    sorted.sort();
    let mut s = String::new();
    for n in sorted {
        s.push_str(n);
        s.push('\n');
    }
    s
}

/// 读白名单（不存在 = 这份缓存没钉过官方状态，调用方应拒绝清理）。
pub async fn read_allowlist(runner: &dyn Runner, dir: &str) -> Result<Vec<String>, RunError> {
    let out = runner
        .exec(&format!(
            "cat {} 2>/dev/null || true",
            sh_quote(&packages_allowlist_path(dir))
        ))
        .await?;
    Ok(split_names(&out.stdout))
}

// ----------------------------------------- 共享缓存里的“上一轮残留”清理（E + G）----

/// 一次清理的结果。进日志也进 `build_summary`：“本次到底清了什么”必须看得见，
/// 否则下次排查时只能猜。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Purged {
    /// `<IB>/packages/` 里删掉的包文件（按官方清单判出的残留包 + 本次上传名单里的第三方包；
    /// 官方自带的那些不在此列）。收尾摘要的 `after_packages` 就来自这里。
    pub packages: Vec<String>,
    /// 删掉的包索引文件（`Packages*` / `packages.adb`）：make 会重建，列出来是为了看得懂日志
    pub indexes: Vec<String>,
    /// 删掉的 `<IB>/build_dir/target-*/root-*` 目录（绝对路径）
    pub root_dirs: Vec<String>,
    /// 白名单缺失（本机制上线前建的老缓存）→ 没敢清 `packages/`
    pub allowlist_missing: bool,
    /// 没删干净的条目（带路径与原因）。不算构建失败，但必须进日志：
    /// 它意味着下一次构建可能看到上一轮的残留。
    pub failed: Vec<String>,
}

// 关于 [`IB_INDEX_FILES`]（上面那些名字）：它们**不管在不在官方清单里都删**（与残留包不同）。
// IB Makefile 的 `package_reload` 就是“索引不在 → `$(MAKE) package_index` 重建”，删了只会多一句
// “Package list missing or not up-to-date, generating it.”；**留着**才会出问题：上一轮的残留包
// 已被收尾删掉，但索引里还写着它（删文件不会让其它文件变新，所以 make 不会主动重建），
// 下一次装包会报 `Unable to open package file` 或把不存在的包列进依赖图。

/// 把共享的 ImageBuilder 缓存恢复到“接近刚解压”的状态：
/// E 清 `<IB>/packages/` 里上一轮留下的第三方包，G 删 `build_dir/target-*/root-*`。
///
/// `uploaded` 是**本次构建放进 `<IB>/packages/` 的文件**（`repo::Deployed` 记的上传路径 + 索引路径）：
/// 开头调用（`STAGE_IB`）传空，收尾调用传本次名单 —— 名单里的名字**不看官方清单照删**（它们是我们自己
/// `cp` 进去的，不可能是官方预置包），缺官方清单的老缓存也保证不残留本次的包。
/// 两套清理器合成这一套：前缀守卫统一锁在 `ib_root` 里，不会再出现「收尾拿 workdir 当前缀去删
/// `ib_cache` 下的文件」这种脱钩（每次误报 `residue_left` 的根因，见 `内部决策记录 05`）。
///
/// 为什么必须有这一步（两条都是实测过的现场，见 `内部设计记录 04` §4.6、§9.7）：
///
/// * **E**：`<IB>/packages/` 是 IB 自己的包源（opkg 时代 `src imagebuilder file:packages`，
///   apk 时代 `--repository $(PACKAGE_DIR)/packages.adb`）。第三方包会复制到这里，正常收尾会删；
///   但**被杀 / 断电 / 进程没走到收尾**就没人删。现象：下一次构建的 `make package_install`
///   把上一次的包当本地源装进镜像 —— 用户没勾它，但它装进了 rootfs。
/// * **G**：`make image` 被杀后 `build_dir/target-*/root-*` 会剩半截 rootfs（apk 的 `lib/apk/db` 还在）。
///   下一次构建走到 `include/image.mk` 的 `_call_image: rm -rf $(TARGET_DIR)`（编译完、组镜像前），
///   `rm: cannot remove .../root-ath79/lib/apk/db: Directory not empty` → 退出码 2。
///   同 subtarget 的组合共用一份 `build_dir`，换一个同 subtarget 的 profile 也会撞。
///
/// **不得删 `build_dir/target-*/linux-*`**：libc / kernel 的包文件就在 `LINUX_DIR` 下
/// （`include/image.mk:219-220` 先找 `$(LINUX_DIR)/*.ipk` 再找 `$(PACKAGE_DIR)/*.ipk`）。
/// 删了会看到 `ERROR: Unable to find a kernel for the target` / `Unable to select packages`，
/// 现象完全不像“我们清错了地方”，而且等于把这份缓存半损坏（下次更慢、更容易错）。
pub async fn purge_shared_ib_state(
    runner: &dyn Runner,
    ib_dir: &str,
    ib_root: &str,
    uploaded: &[String],
) -> Result<Purged, RunError> {
    let mut out = Purged {
        allowlist_missing: read_allowlist(runner, ib_dir).await?.is_empty(),
        ..Purged::default()
    };
    purge_ib_packages(runner, ib_dir, ib_root, uploaded, &mut out).await?;
    purge_ib_rootfs(runner, ib_root, &mut out).await?;
    Ok(out)
}

/// E：按官方清单删掉 `<IB>/packages/` 里多出来的普通文件。
///
/// 只处理 `maxdepth 1` 的普通文件（实测官方 `packages/` 就是平铺的），
/// 不递归删子目录：子目录里可能放着官方预置的包文件，误删一次就要重下 100 MB 才能恢复。
///
/// `uploaded`（本次上传名单）走另一条判据：不看清单、照删，但**每条路径必须落在 `ib_root` 下** ——
/// 名单来自我们自己拼的路径（`RepoDirs`），拼错时宁可计入 `failed` 也不能把错路径混进 `rm -f`。
async fn purge_ib_packages(
    runner: &dyn Runner,
    ib_dir: &str,
    ib_root: &str,
    uploaded: &[String],
    out: &mut Purged,
) -> Result<(), RunError> {
    let allow = read_allowlist(runner, ib_dir).await?;
    let pkgs = format!("{ib_root}/packages");
    // ① 本次上传名单：断言落在 ib_root 下，越界的点名进 failed、不删。
    let mut up_paths: Vec<String> = Vec::new();
    for p in uploaded {
        match crate::runner::assert_under_prefix(p, ib_root) {
            Ok(p) => {
                if !up_paths.contains(&p) {
                    up_paths.push(p);
                }
            }
            Err(e) => out.failed.push(format!("本次上传 {p} 没删：{e}")),
        }
    }
    let up_names: Vec<String> = up_paths
        .iter()
        .map(|p| p.rsplit('/').next().unwrap_or_default().to_string())
        .collect();
    // ② 官方清单判据只挑“更早轮次”的残留：本次上传的由 ① 删，同一个文件不两算。
    let listing = runner
        .exec(&format!(
            "find {} -maxdepth 1 -type f -printf '%f\\n' 2>/dev/null || true",
            sh_quote(&pkgs)
        ))
        .await?;
    let found = split_names(&listing.stdout);
    let mut stale: Vec<String> = Vec::new();
    let mut idx: Vec<String> = Vec::new();
    for n in found {
        if up_names.contains(&n) {
            continue;
        }
        if IB_INDEX_FILES.contains(&n.as_str()) {
            // 索引文件不看白名单、照删：缺了 make 会重建（`package_reload`），
            // 留着才会让索引里写着已被删掉的包
            idx.push(n);
        } else if allow.is_empty() {
            // 白名单缺失就不清残留包：少清一次只是残留，多清一次会直接让构建挂
            // （官方预置的 libc/kernel 没了，只会得到一句与真因不相干的 opkg 用法错）
        } else if !allow.contains(&n) {
            stale.push(n);
        }
    }
    // ③ 一次 `rm -f` 删完：① 用整路径（已过断言），② 拼回 `{pkgs}/`；名字逐个 shell 引号（可能带 `~`、`+`）。
    if up_paths.is_empty() && idx.is_empty() && stale.is_empty() {
        return Ok(());
    }
    let mut names: Vec<String> = up_paths.iter().map(|p| sh_quote(p)).collect();
    names.extend(
        idx.iter()
            .chain(stale.iter())
            .map(|n| sh_quote(&format!("{pkgs}/{n}"))),
    );
    let rm = runner.exec(&format!("rm -f {}", names.join(" "))).await?;
    if !rm.ok() {
        // 删不掉不中断构建（固件可能仍然正常），但必须说破：下一次可能把这次的包当包源
        out.failed.push(format!("{pkgs} 清理失败：{}", rm.first_problem_line()));
    } else {
        // 本次上传的也按名字进摘要（收尾的 `after_packages` 要继续列得出本次那几个 apk）
        for n in up_names {
            if IB_INDEX_FILES.contains(&n.as_str()) {
                out.indexes.push(n);
            } else {
                out.packages.push(n);
            }
        }
        out.packages.extend(stale);
        out.indexes.extend(idx);
    }
    Ok(())
}

/// G：删掉 `<IB>/build_dir/target-*/root-*`（半截 rootfs）。
///
/// `find -maxdepth 2 -type d -name 'root-*'` 也会把 `kernel-*`、`rootless_*` 这类名字带进来，
/// 所以下面还要确认“父亲那一层是 `target-*`”才删（宁可漏删，不要误删）。
async fn purge_ib_rootfs(runner: &dyn Runner, ib_root: &str, out: &mut Purged) -> Result<(), RunError> {
    let bd = format!("{ib_root}/build_dir");
    let listing = runner
        .exec(&format!(
            "find {} -maxdepth 2 -type d -name 'root-*' -printf '%p\\n' 2>/dev/null || true",
            sh_quote(&bd)
        ))
        .await?;
    let dirs: Vec<String> = listing
        .stdout
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty() && p.starts_with(&bd))
        .map(str::to_string)
        .filter(|p| {
            let name = std::path::Path::new(p).file_name().and_then(|n| n.to_str());
            let parent = std::path::Path::new(p)
                .parent()
                .and_then(|x| x.file_name())
                .and_then(|n| n.to_str());
            name.is_some_and(|n| n.starts_with("root-"))
                && parent.is_some_and(|n| n.starts_with("target-"))
        })
        .collect();
    for d in &dirs {
        // 前缀锁在 IB 根里：路径是远端 `find` 输出的，不能让一条怪输出删到 IB 外面
        if let Err(e) = runner.rm_rf(d, ib_root).await {
            out.failed.push(format!("删 {d} 失败：{e}"));
        } else {
            out.root_dirs.push(d.clone());
        }
    }
    Ok(())
}

/// 给日志用的一句话：本次清了什么（没清就说“没残留”）。
pub fn describe_purge(p: &Purged) -> String {
    let mut s = String::from("共享 ImageBuilder 缓存清理：");
    if p.allowlist_missing {
        s.push_str("没拿到官方包清单（老缓存），残留包本次没清；");
    } else if p.packages.is_empty() {
        s.push_str("packages/ 没残留包；");
    } else {
        s.push_str(&format!(
            "packages/ 删残留包 {} 个（{}）；",
            p.packages.len(),
            p.packages.join(", ")
        ));
    }
    if !p.indexes.is_empty() {
        s.push_str(&format!(
            "顺带删了 {} 个包索引（{}，make 会重建）；",
            p.indexes.len(),
            p.indexes.join(", ")
        ));
    }
    s.push_str(&format!(
        "build_dir 删 root-* 残留 {} 个（linux-* 不动）",
        p.root_dirs.len()
    ));
    if !p.failed.is_empty() {
        s.push_str(&format!("；没删干净：{}", p.failed.join("；")));
    }
    s
}

/// 完整性探针：五项都要在。缺哪一项就输出 `MISS <名字>`，最后一行 `END` 用来说明"探针跑完了"
/// —— 没有它，SSH 层的输出被截断时会被误判成"都齐"。
fn ib_probe(root: &str) -> String {
    let r = sh_quote(root);
    format!(
        "for p in {}; do test -e {r}/\"$p\" || echo \"MISS $p\"; done; ls -d {r}/{glob} >/dev/null 2>&1 || echo \"MISS {label}\"; echo END",
        IB_REQUIRED.join(" "),
        glob = IB_KERNEL_GLOB,
        label = IB_KERNEL_LABEL,
    )
}

/// 必需路径是否都在。
pub async fn root_ok(runner: &dyn Runner, root: &str) -> Result<bool, RunError> {
    let out = runner.exec(&ib_probe(root)).await?;
    Ok(out.ok() && out.stdout.contains("END") && !out.stdout.contains("MISS"))
}

/// 缺了哪些（给日志用，直接拼进"缺 X、Y"这种人话）。
pub async fn missing_paths(runner: &dyn Runner, root: &str) -> Result<Vec<String>, RunError> {
    let out = runner.exec(&ib_probe(root)).await?;
    Ok(out
        .stdout
        .lines()
        .filter_map(|l| l.trim().strip_prefix("MISS ").map(|m| m.trim().to_string()))
        .collect())
}

pub async fn read_ready(runner: &dyn Runner, dir: &str) -> Result<Option<ReadyMarker>, RunError> {
    let out = runner
        .exec(&format!(
            "cat {} 2>/dev/null || true",
            sh_quote(&format!("{dir}/{READY_MARKER}"))
        ))
        .await?;
    if !out.ok() || out.stdout.trim().is_empty() {
        return Ok(None);
    }
    Ok(parse_ready_marker(&out.stdout))
}

async fn read_rc(runner: &dyn Runner, rc_path: &str) -> Result<Option<i32>, RunError> {
    let out = runner
        .exec(&format!("cat {} 2>/dev/null || true", sh_quote(rc_path)))
        .await?;
    Ok(out.stdout.trim().parse::<i32>().ok())
}

/// 让构建机自己算 sha256。命令失败（文件不在、没权限）当作"不匹配"而不是错误 ——
/// 调用方要的行为都是"不确定就当不可信"。
async fn remote_sha(runner: &dyn Runner, path: &str) -> Option<String> {
    let sum = runner
        .exec(&format!("sha256sum {}", sh_quote(path)))
        .await
        .ok()?;
    if !sum.ok() {
        return None;
    }
    let got = sum.stdout.split_whitespace().next().unwrap_or_default();
    if got.len() == 64 {
        Some(got.to_lowercase())
    } else {
        None
    }
}

/// 中止卡住的下载：杀进程。`keep_part=false` 时连半成品一起删（例如校验不过的坏包），
/// `true` 时保留 `.part`，下一轮从断点接着下。
async fn abort_download(runner: &dyn Runner, pid_path: &str, part: &str, keep_part: bool) {
    let drop = if keep_part { "" } else { &format!("; rm -f {}", sh_quote(part)) };
    let _ = runner
        .exec(&format!(
            "if [ -f {} ]; then kill \"$(cat {})\" 2>/dev/null; fi; pkill -f {} 2>/dev/null{drop}",
            sh_quote(pid_path),
            sh_quote(pid_path),
            sh_quote(part),
            drop = drop
        ))
        .await;
}

/// 这些 curl 退出码值得**续传重试**（链路/服务器抖动）；其余是重试也不会变好的问题
/// （6=DNS、22=文件不存在、60=证书、67=须要认证），多试一轮只会多等一轮。
fn curl_retryable(rc: i32) -> bool {
    matches!(rc, 7 | 16 | 18 | 28 | 35 | 52 | 55 | 56)
}

/// curl 退出码 → 人话（与 `envcheck` 的三分法一致，多了 22/56 这两个下载常见的）。
/// `pub` 给 [`super::repo`] 复用：两处都在构建机上 curl，翻译表不该有两份。
pub fn describe_curl(rc: i32, log: &str) -> String {
    let tail = log.trim();
    let head = match rc {
        6 => "解析不了下载站域名（DNS）：这台机器解析不了它，或这个域名没被网关放行",
        7 => "连不上下载站",
        22 => "下载站返回了 HTTP 错误（多半是文件不存在或已被删）",
        28 => "下载超时或太慢（链路被掐断，或命中了太慢熔断）",
        33 => "下载站不支持断点续传（Range）—— 已作废断点从头下",
        35 => "TLS 握手被中间设备断开（代理/网关拦了这个域名）",
        52 => "下载站返回空响应",
        56 => "接收数据失败（链路中断）",
        60 => "证书链校验失败（CA 缺失或系统时间不对）",
        _ => "curl 报错",
    };
    if tail.is_empty() {
        head.to_string()
    } else {
        format!(
            "{head}；curl 输出末段：{}",
            tail.chars().take(300).collect::<String>()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实抓取：24.10.7 / 25.12.2 的 sha256sums 里 imagebuilder 那两行
    const REAL_2410: &str = "4d4a5b7061d8cd369c0b847d41f2936641598bc28e4d3bb1f22f010b30dc1751 *immortalwrt-imagebuilder-24.10.7-ath79-generic.Linux-x86_64.tar.zst\n";
    const REAL_2512: &str = "0b975e3b1e09d5c381b5fef27fc11ad484a613378e5c3f56ac94ae5d6338e7cf *immortalwrt-imagebuilder-25.12.2-ath79-generic.Linux-x86_64.tar.zst\n";

    #[test]
    fn parses_real_entries_and_strips_leading_star() {
        for (src, want_name, want_sha) in [
            (
                REAL_2410,
                "immortalwrt-imagebuilder-24.10.7-ath79-generic.Linux-x86_64.tar.zst",
                "4d4a5b7061d8cd369c0b847d41f2936641598bc28e4d3bb1f22f010b30dc1751",
            ),
            (
                REAL_2512,
                "immortalwrt-imagebuilder-25.12.2-ath79-generic.Linux-x86_64.tar.zst",
                "0b975e3b1e09d5c381b5fef27fc11ad484a613378e5c3f56ac94ae5d6338e7cf",
            ),
        ] {
            let (name, sha) = parse_imagebuilder_entry(src, "https://x/sha256sums").unwrap();
            assert_eq!(
                name, want_name,
                "带 * 的名字必须剥掉 *，否则拼出来的 URL 404"
            );
            assert_eq!(sha, want_sha);
        }
    }

    #[test]
    fn snapshots_entry_has_no_version_in_name() {
        // 真实抓取（2026-11-25）：snapshots 的包名里没有版本号，
        // 谁要是按 "immortalwrt-imagebuilder-<版本>-<target>-…" 拼名字，snapshots 一定 404
        const SNAP: &str = "37d47c246e0246ad34e44bb8a3475880eaba31dbe5dd3fb802d4755d9d383b4b *immortalwrt-imagebuilder-ath79-generic.Linux-x86_64.tar.zst\n";
        let (name, sha) = parse_imagebuilder_entry(SNAP, "u").unwrap();
        assert_eq!(name, "immortalwrt-imagebuilder-ath79-generic.Linux-x86_64.tar.zst");
        assert!(!name.contains("snapshot"), "snapshots 的包名里没有版本号：{name}");
        assert_eq!(sha, "37d47c246e0246ad34e44bb8a3475880eaba31dbe5dd3fb802d4755d9d383b4b");
    }

    #[test]
    fn snapshots_path_is_not_under_releases() {
        // 与 base_url_for 共用一套规则；releases/snapshots/ 实测 404
        assert_eq!(crate::meta::versions::base_path_for("snapshots"), "snapshots/");
        assert_eq!(crate::meta::versions::base_path_for("24.10.7"), "releases/24.10.7/");
        assert_eq!(
            crate::meta::versions::base_url_for("https://d.immortalwrt.org", "snapshots"),
            "https://d.immortalwrt.org/snapshots"
        );
    }

    #[test]
    fn handles_two_space_separator_and_crlf_and_snapshots_name() {
        // snapshots 的包名里没有版本号；分隔符也可能是两个空格（GNU coreutils 文本模式）
        let src = "ab cd\r\n".to_string()
            + "9f2e0c1d2b3a4567890abcdef0123456789abcdef0123456789abcdef0123456  \
               immortalwrt-imagebuilder-ath79-generic.Linux-x86_64.tar.zst\r\n";
        let (name, sha) = parse_imagebuilder_entry(&src, "u").unwrap();
        assert_eq!(
            name,
            "immortalwrt-imagebuilder-ath79-generic.Linux-x86_64.tar.zst"
        );
        assert_eq!(sha.len(), 64);
    }

    #[test]
    fn ignores_other_artifacts_and_short_hashes() {
        let src = "abc *immortalwrt-24.10.7-ath79-generic-squashfs-sysupgrade.bin\n\
                   0000000000000000000000000000000000000000000000000000000000000000 *immortalwrt-toolchain-24.10.7.tar.zst\n\
                   deadbeef *garbage-imagebuilder-thing.tar.zst\n";
        // toolchain 包（内部决策记录 05 已定不下载）与短哈希的垃圾行都不能被选中
        let err = parse_imagebuilder_entry(src, "https://x/sha256sums").unwrap_err();
        assert!(
            err.to_string().contains("没有 ImageBuilder 条目"),
            "实际：{err}"
        );
    }

    #[test]
    fn ready_marker_round_trip_and_rejects_partial() {
        let text = "file=immortalwrt-imagebuilder-24.10.7-ath79-generic.Linux-x86_64.tar.zst\n\
                    sha256=4d4a5b70\nroot=/opt/wrtbuilder/ib/24.10.7-ath79-generic/immortalwrt-imagebuilder-24.10.7-ath79-generic.Linux-x86_64\nprepared_at=1\n";
        let m = parse_ready_marker(text).unwrap();
        assert_eq!(m.sha256, "4d4a5b70");
        assert!(m.root.ends_with("Linux-x86_64"));
        // 少一行就当没有标记：宁重下也不要半包
        assert!(parse_ready_marker("file=x\n").is_none());
        assert!(parse_ready_marker("").is_none());
    }

    #[test]
    fn ib_key_leads_with_the_source_slug() {
        // 版本号在两个源之间会撞（两边都有 24.10.7 / 25.12.2），
        // 所以 key 的第一段必须是源 slug：不带的话两个源会抢同一个 ib_cache/<key>/ 目录，
        // 现象是"构建看着很快"，但一次构建看到的是另一源的 .config 与 packages/。
        assert_eq!(ib_key(Source::Immortalwrt, "24.10.7", "ath79", "generic"), "immortalwrt-24.10.7-ath79-generic");
        assert_eq!(ib_key(Source::Openwrt, "24.10.7", "ath79", "generic"), "openwrt-24.10.7-ath79-generic");
        assert_eq!(ib_key(Source::Openwrt, "snapshots", "armsr", "armv8"), "openwrt-snapshots-armsr-armv8");
        // 目录名里不能出现需要 shell 转义的字符：这些 key 会被拼进
        // `rm -rf <ib_cache_dir>/<key>`、`du`、LRU 扫描等命令，带空格或引号就会删错东西
        for key in [
            ib_key(Source::Immortalwrt, "24.10.7", "ath79", "generic"),
            ib_key(Source::Openwrt, "snapshots", "x86", "64"),
        ] {
            assert!(key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.'), "{key}");
        }
    }

    /// 同一个版本/坐标在两个源必须是**不同**的缓存目录。
    /// 这条断言看着显然，但它挡住的是"以后有人把 slug 当成可选参数省掉"。
    #[test]
    fn two_sources_never_share_one_ib_cache_dir() {
        assert_ne!(
            ib_key(Source::Immortalwrt, "25.12.2", "ath79", "generic"),
            ib_key(Source::Openwrt, "25.12.2", "ath79", "generic")
        );
    }

    /// 官方包体清单的真实片段（`tar -I zstd -tf` 实跑截的）。
    const REAL_X86_LISTING: &str = "\
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/rules.mk
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/.config
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/build_dir/
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/build_dir/target-x86_64_glibc/linux-ath79/foo/.config
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/packages/
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/packages/README.md
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/packages/base-files-1950~0c4cd0f9920a.apk
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/packages/kernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/packages/libc-1.2.5-r5.apk
immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/target/linux/x86/image/Makefile
";

    /// 补建老缓存时只能拿顶层那份 `.config`：拿错就是把 build_dir 里的东西当原件，
    /// 下一次“沿随机型”会沿到一个不存在的东西上。
    #[test]
    fn config_member_is_the_top_level_one_only() {
        assert_eq!(
            parse_config_member(REAL_X86_LISTING).as_deref(),
            Some("immortalwrt-imagebuilder-25.12.2-x86-64.Linux-x86_64/.config")
        );
        // 带 ./ 前缀的写法也认，并且**原样返回** —— 剔掉 ./ 可能让 `tar -xf` 匹配不上成员名
        assert_eq!(
            parse_config_member("./ib-1.0/.config\n./ib-1.0/target/x/.config\n").as_deref(),
            Some("./ib-1.0/.config")
        );
        assert_eq!(parse_config_member("ib-1.0/Makefile\n"), None);
        assert_eq!(parse_config_member(""), None);
    }

    /// 白名单必须是“官方自带的那几个”：多了会删掉预置包（make 报那句著名的零参数错），
    /// 少了会把残留包留下（下一条构建把别人的包当包源）。
    #[test]
    fn allowlist_picks_flat_package_dir_entries() {
        let got = parse_packages_allowlist(REAL_X86_LISTING);
        assert_eq!(
            got,
            vec![
                "README.md",
                "base-files-1950~0c4cd0f9920a.apk",
                "kernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk",
                "libc-1.2.5-r5.apk",
            ]
        );
        // 24.10（opkg）只有索引与 README；没带包就不允许多删
        let ath79 = "ib/packages/\nib/packages/Packages\nib/packages/README.md\n";
        assert_eq!(
            parse_packages_allowlist(ath79),
            vec!["Packages", "README.md"]
        );
        // 目录成员、更深一层、以及 `packages` 出现在其它位置的，全部不算
        assert!(
            parse_packages_allowlist("ib/target/packages/x.apk\nib/packages/sub/y.apk\n").is_empty()
        );
        // 排好序、一行一个、以换行结尾：下次好 diff
        assert_eq!(join_allowlist(&["b.apk".into(), "a.apk".into()]), "a.apk\nb.apk\n");
    }

    #[test]
    fn sidecar_paths_live_outside_the_ib_root() {
        // 三份元数据都在 `<ib_cache_dir>/<key>/` 下、IB 根目录外：不参与 make，
        // 也不会被 ImageBuilder 自己的 clean 牵连
        let dir = "/opt/wrtbuilder/ib/25.12.2-x86-64";
        assert_eq!(config_orig_path(dir), format!("{dir}/.iwrt-ib-config.orig"));
        assert_eq!(config_last_path(dir), format!("{dir}/.iwrt-ib-config.last"));
        assert_eq!(packages_allowlist_path(dir), format!("{dir}/.iwrt-ib-packages"));
    }

    #[test]
    fn curl_codes_have_actionable_text() {
        for rc in [6i32, 7, 22, 28, 33, 35, 56, 60, 99] {
            let s = describe_curl(rc, "curl: (22) The requested URL returned error: 404");
            assert!(!s.is_empty());
        }
        assert!(describe_curl(22, "").contains("HTTP"));
        // 33 单独说清“已作废断点从头下”，否则用户会以为续传坏了
        assert!(describe_curl(33, "").contains("断点续传"), "{}", describe_curl(33, ""));
    }

    /// 续传重试只给“链路抖动”；DNS、404、证书这类重试也不会变好，多试一轮只是多等一轮。
    #[test]
    fn only_flaky_curl_codes_are_retried() {
        // 实测撞到过的 56（接收中断）与熔断后的 28（太慢）必须重试
        for rc in [7i32, 16, 18, 28, 35, 52, 55, 56] {
            assert!(curl_retryable(rc), "{rc} 应该重试");
        }
        for rc in [6i32, 22, 33, 60, 67, 77] {
            assert!(!curl_retryable(rc), "{rc} 不重试（33 走单独的删断点分支）");
        }
    }

    /// 下载脚本的两个关键点：有断点才加 `-C -`；慢速熔断一直开着。
    #[test]
    fn download_script_resumes_and_breaks_out_of_a_too_slow_link() {
        let first = download_script("/w/pid", "/w/log", "/w/rc", "/ib/x.tar.zst.part", "https://h/x.tar.zst", false);
        let again = download_script("/w/pid", "/w/log", "/w/rc", "/ib/x.tar.zst.part", "https://h/x.tar.zst", true);
        assert!(!first.contains("-C -"), "没断点不该带 -C -\n{first}");
        assert!(again.contains("-C -"), "有断点必须续传\n{again}");
        for s in [&first, &again] {
            assert!(s.contains(&format!("--speed-limit {SPEED_LIMIT_BPS}")), "{s}");
            assert!(s.contains(&format!("--speed-time {SPEED_TIME_SECS}")), "{s}");
            assert!(s.contains("--retry 1"), "内建重试只留 1 次，否则一轮被拖成四段：{s}");
            assert!(s.contains("'https://h/x.tar.zst'"), "URL 必须引起来：{s}");
            assert!(s.contains("-o '/ib/x.tar.zst.part'"), "{s}");
        }
    }

    /// 阈值要落在实测的两个区间之间：比正常线路（实测 240 KB/s、慢线也在 30 KB/s 以上）低很多，
    /// 不会误断；又能在“快停滞”（实测最后那阶段只剩十几 KB/s、ETA 49 分钟）时把传输拉回来续传。
    /// 实测那条 17 KB/s 的链路是靠 curl 56 → 续传重试兼的，不是靠熔断。
    #[test]
    fn slow_link_breaker_is_conservative() {
        let limit = SPEED_LIMIT_BPS;
        assert!((10_000..=20_000).contains(&limit), "{limit} 要么会误断正常慢线，要么拉不回快停滞的传输");
        let stall_secs = SPEED_TIME_SECS;
        assert!((15..=60).contains(&stall_secs), "{stall_secs}：太短会误断，太长发现不了停滞");
        assert_eq!(DOWNLOAD_ATTEMPTS, 3, "尝试次数变了要同步改这里的用例");
    }
}
