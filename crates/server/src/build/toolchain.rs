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
//! snapshots 的包名官方不带版本号（例如
//! `immortalwrt-imagebuilder-ath79-generic.Linux-x86_64.tar.zst`），所以文件名一律从同目录
//! `sha256sums` 里抽，绝不自己拼名字 —— 拼错的现象是工具链阶段 404，用户完全看不出为什么。

use std::time::{Duration, Instant};

use crate::config::Config;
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

pub fn ib_key(version: &str, target: &str, subtarget: &str) -> String {
    format!("{version}-{target}-{subtarget}")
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
pub async fn prepare(
    cfg: &Config,
    http: &Http,
    runner: &dyn Runner,
    version: &str,
    target: &str,
    subtarget: &str,
    sink: &dyn Progress,
) -> Result<IbRef, ToolError> {
    let key = ib_key(version, target, subtarget);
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

    // 2. 缓存判定：标记文件说"当时就是这套"，且解压结果四样都在
    if let Some(m) = read_ready(runner, &dir).await? {
        if m.file == file && m.sha256 == sha256 && root_ok(runner, &m.root).await? {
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
        let why = if m.file != file || m.sha256 != sha256 {
            "缓存里记的是另一个包（官方换过文件或版本）"
        } else {
            "上次解压的目录不完整"
        };
        sink.line(Level::Warn, &format!("ib/{key} 不能复用：{why}，重新下载"));
    }

    // 3. 下载（在构建机上 curl，本工具只轮询进度）
    download(runner, &dir, &tar, &url, &sha256, size, sink).await?;

    // 4. 解压
    let root = extract(runner, &dir, &tar, &file, sink, &key).await?;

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
        "#!/bin/sh\n# 由 ImmortalWrt-web-builder 生成：下载 ImageBuilder\n\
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
    fn ib_key_is_cache_dir_name() {
        assert_eq!(
            ib_key("24.10.7", "ath79", "generic"),
            "24.10.7-ath79-generic"
        );
        assert_eq!(
            ib_key("snapshots", "armsr", "armv8"),
            "snapshots-armsr-armv8"
        );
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
