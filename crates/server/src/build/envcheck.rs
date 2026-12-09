//! 构建机体检（`GET /api/env-check`）。
//!
//! 为什么要单独做一件事：构建流水线里最贵的失败是"跑到第 6 步才发现构建机没装 zstd"
//! —— 用户已经等了 7 分钟下载工具链。体检在构建开始前（以及页面上手动点一次）把
//! 这些前提条件一次问清，并把每一项的**修法**写出来。
//!
//! 每一项都带机器可读的 `code`，前端按 code 分支、不要按文案分支。
//! 检查项清单与阈值来自 `内部设计记录 04` §5，实测补充见 `内部设计记录 04` §4.3。

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::{BuilderMode, Config, Source};
use crate::runner::{RunErrorKind, Runner};
use crate::spec::sh_quote;

/// 磁盘低于此值直接 error：解压后的 ImageBuilder 约 1.3~1.4 GB，`make image` 再吃约 1 GB
const DISK_ERROR_GB: u64 = 5;
/// 低于此值给 warning（还能跑，但同盘放第二个组合就可能中途爆盘）
const DISK_WARN_GB: u64 = 10;
/// `ImageBuilder` 解压后必须存在的目录，用来判断"上次解压是不是中途断了"
const IB_REQUIRED_PATHS: [&str; 4] = ["Makefile", "scripts", "staging_dir", "target"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// 通过
    Ok,
    /// 修好了（例如自动装上 zstd），仍然可以继续
    Fixed,
    /// 不影响本次构建，但用户该知道
    Warn,
    /// 会直接导致构建失败
    Error,
    /// 有信息量但不判定（缓存占用、残留）
    Info,
    /// 因前面的硬性失败而没跑
    Skipped,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckItem {
    pub key: &'static str,
    pub title: String,
    pub status: CheckStatus,
    /// 机器可读码，前端按它分支
    pub code: Option<&'static str>,
    /// 给人看的结论（含实测数字）
    pub detail: String,
    /// 具体修法；没有就表示"这不是用户能自己修的"
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CheckSummary {
    pub ok: usize,
    pub fixed: usize,
    pub warn: usize,
    pub error: usize,
    pub info: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvReport {
    /// 所有检查项里没有 error 就是 true（warn 不挡构建）
    pub ok: bool,
    pub checked_at: i64,
    pub duration_ms: u128,
    /// `builder@builder.example:2223`
    pub builder: String,
    pub workdir: String,
    pub items: Vec<CheckItem>,
    pub summary: CheckSummary,
}

impl EnvReport {
    fn finish(mut self, started: Instant) -> Self {
        self.duration_ms = started.elapsed().as_millis();
        for it in &self.items {
            match it.status {
                CheckStatus::Ok => self.summary.ok += 1,
                CheckStatus::Fixed => self.summary.fixed += 1,
                CheckStatus::Warn => self.summary.warn += 1,
                CheckStatus::Error => self.summary.error += 1,
                CheckStatus::Info => self.summary.info += 1,
                CheckStatus::Skipped => self.summary.skipped += 1,
            }
        }
        self.ok = self.summary.error == 0;
        self
    }
}

fn item(
    key: &'static str,
    title: &str,
    status: CheckStatus,
    code: Option<&'static str>,
    detail: impl Into<String>,
    fix: Option<String>,
) -> CheckItem {
    CheckItem {
        key,
        title: title.to_string(),
        status,
        code,
        detail: detail.into(),
        fix,
    }
}

/// 索引预检的结果怎么进体检报告。
pub enum IndexCheck<'a> {
    /// 比过了（带坐标的体检、以及真正的构建）
    Done(&'a super::index_fresh::Freshness),
    /// 没法比。带上原因，报告里不会出现“不知道为什么缺一项”
    Skipped(&'static str),
}

/// 跑完整套体检。永不返回 Err：连不上构建机（本机模式下是起不了进程）本身也是报告里的一项，
/// 这样前端永远能拿到一份结构化结果，而不是一个 HTTP 502。
///
/// `fresh` 是 [`super::index_fresh`] 的官方包索引预检结果（需要机型坐标才能算）。
///
/// `source` 决定两件事：出网探测打哪个站、`ib/` 缓存统计数哪种目录名
/// （`immortalwrt-imagebuilder-…` / `openwrt-imagebuilder-…`）。
/// **不能省**：OpenWrt 页的体检若照 ImmortalWrt 探测，会报「官方站可达、缓存 0 个」，
/// 而真实情况恰恰相反（OpenWrt 可达性才是问题、缓存其实有 3 个）。
pub async fn run(source: Source, cfg: &Config, runner: &dyn Runner, fresh: IndexCheck<'_>) -> EnvReport {
    let started = Instant::now();
    let mut report = EnvReport {
        ok: false,
        checked_at: crate::db::now_ts(),
        duration_ms: 0,
        builder: runner.display(),
        workdir: cfg.workdir.clone(),
        items: Vec::new(),
        summary: CheckSummary::default(),
    };

    // ---- 1. 能不能起命令（ssh 模式=连上并通过密码认证；local 模式=/bin/sh 起得来）----
    let where_ = BuilderMode::where_label(cfg.builder_mode);
    let local_mode = cfg.builder_mode == BuilderMode::Local;
    let exec_probe = match tokio::time::timeout(
        Duration::from_secs(cfg.ssh.connect_timeout_secs + 5),
        runner.exec(&format!("echo {}", sh_quote("iwrt-ok"))),
    )
    .await
    {
        Err(_elapsed) => Err(format!(
            "连接或执行超时（{}s）",
            cfg.ssh.connect_timeout_secs + 5
        )),
        Ok(Err(err)) => Err(err.to_string()),
        Ok(Ok(out)) if out.stdout.trim() != "iwrt-ok" => {
            Err(format!("命令有回显但没有预期内容：{:?}", out.stdout.trim()))
        }
        Ok(Ok(_)) => Ok(()),
    };

    if let Err(reason) = exec_probe {
        let (code, fix) = if local_mode {
            (
                "local_exec_failed",
                "本容器里起不了 `/bin/sh -c`：镜像缺 /bin/sh，或进程数被限制（`docker logs` / `docker stats` 里能看到）".to_string(),
            )
        } else {
            classify_ssh_failure(&runner.display(), &reason)
        };
        report.items.push(item(
            if local_mode { "exec" } else { "ssh" },
            if local_mode { "在本容器内执行命令" } else { "SSH 可连接并通过密码认证" },
            CheckStatus::Error,
            Some(code),
            reason.clone(),
            Some(fix),
        ));
        // 后面的项全都要跑命令，逐个试只会把一份报告拖成 8 条同样的错
        for (key, title) in [
            ("outbound", format!("{where_}能访问官方下载站")),
            ("toolchain_tools", "curl 与 CA 证书".to_string()),
            ("arch", format!("{where_}架构是 x86_64")),
            ("disk", "工作区磁盘空间".to_string()),
            ("zstd", "zstd（解压 ImageBuilder 必需）".to_string()),
            ("tools", "make/wget/flock/tar/sha256sum 等构建依赖".to_string()),
            ("workdir", "工作目录可写".to_string()),
            ("cache", "ImageBuilder 缓存与上次残留".to_string()),
            ("repo_cache", "第三方包下载缓存".to_string()),
            ("repo_index", "官方包索引是否同期（target / arch）".to_string()),
        ] {
            report.items.push(item(
                key,
                &title,
                CheckStatus::Skipped,
                Some("not_checked"),
                if local_mode { "本容器里连命令都起不来，跳过这一项" } else { "SSH 没通，跳过这一项" },
                None,
            ));
        }
        return report.finish(started);
    }

    report.items.push(item(
        if local_mode { "exec" } else { "ssh" },
        if local_mode { "在本容器内执行命令" } else { "SSH 可连接并通过密码认证" },
        CheckStatus::Ok,
        None,
        if local_mode {
            format!("可以直接在这里跑 make image：{}", runner.display())
        } else {
            format!("已连上 {}", runner.display())
        },
        None,
    ));

    // ---- 2. 出网（工具链是在构建机上下载的，这项不过就一步都动不了）----
    // 探的是**这一页那个源**的站：两个源各有一个下载基址，探错站等于替另一个源打包票
    let probe_url = format!("{}/releases/", source.base_in(cfg).trim_end_matches('/'));
    let out = runner
        .exec(&format!(
            "out=$(curl -sS --max-time 20 -o /dev/null -w '%{{http_code}}' {} 2>&1); rc=$?; echo \"RC=$rc\"; echo \"OUT=$out\"",
            sh_quote(&probe_url)
        ))
        .await;
    match out {
        Err(err) => report.items.push(item(
            "outbound",
            &format!("{where_}能访问 {} 官方下载站", source.label()),
            CheckStatus::Error,
            Some("curl_missing_or_blocked"),
            format!("连跑探测命令都失败：{err}"),
            Some(if local_mode {
                "镜像里要有 curl（见 Dockerfile 的依赖清单），并确认这个容器能出网".into()
            } else {
                "确认构建机上有 curl，并且 SSH 通道正常".into()
            }),
        )),
        Ok(o) => {
            let rc = parse_key_value_i32(&o.stdout, "RC").unwrap_or(-1);
            let body = parse_key_value_string(&o.stdout, "OUT").unwrap_or_default();
            if rc == 0 {
                report.items.push(item(
                    "outbound",
                    &format!("{where_}能访问官方下载站"),
                    CheckStatus::Ok,
                    None,
                    format!("{probe_url} 可达（HTTP {body}）"),
                    None,
                ));
            } else {
                let (detail, fix) = describe_curl_failure(rc, &body, &probe_url);
                report.items.push(item(
                    "outbound",
                    &format!("{where_}能访问官方下载站"),
                    CheckStatus::Error,
                    Some("no_outbound"),
                    detail,
                    Some(fix),
                ));
            }
        }
    }

    // ---- 3. curl + CA 证书（缺证书的现象是 curl (60)，跟"没网"完全不同）----
    let out = runner
        .exec("command -v curl || echo NO_CURL; test -r /etc/ssl/certs/ca-certificates.crt && echo CA_OK || echo CA_NO")
        .await;
    match out {
        Err(err) => report.items.push(item(
            "toolchain_tools",
            "curl 与 CA 证书",
            CheckStatus::Warn,
            Some("check_failed"),
            format!("检查命令没跑成：{err}"),
            None,
        )),
        Ok(o) => {
            let has_curl = !o.stdout.contains("NO_CURL");
            let has_ca = o.stdout.contains("CA_OK");
            if has_curl && has_ca {
                report.items.push(item(
                    "toolchain_tools",
                    "curl 与 CA 证书",
                    CheckStatus::Ok,
                    None,
                    "curl 在 PATH，/etc/ssl/certs/ca-certificates.crt 可读".to_string(),
                    None,
                ));
            } else {
                let what = match (has_curl, has_ca) {
                    (false, false) => "既没有 curl 也没有 CA 证书",
                    (false, true) => "PATH 里没有 curl",
                    _ => "缺 /etc/ssl/certs/ca-certificates.crt（现象会是 curl: (60) SSL certificate problem）",
                };
                report.items.push(item(
                    "toolchain_tools",
                    "curl 与 CA 证书",
                    CheckStatus::Error,
                    Some("missing_curl_or_ca"),
                    what.to_string(),
                    Some("sudo apt-get install -y ca-certificates curl".into()),
                ));
            }
        }
    }

    // ---- 4. 架构 ----
    let out = runner.exec("uname -m").await;
    match out {
        Ok(o) if o.stdout.trim() == "x86_64" => report.items.push(item(
            "arch",
            &format!("{where_}架构是 x86_64"),
            CheckStatus::Ok,
            None,
            "x86_64".to_string(),
            None,
        )),
        Ok(o) => report.items.push(item(
            "arch",
            &format!("{where_}架构是 x86_64"),
            CheckStatus::Error,
            Some("wrong_arch"),
            format!(
                "实际是 {}，官方只提供 Linux-x86_64 的 ImageBuilder",
                o.stdout.trim()
            ),
            Some(if local_mode {
                "官方只发 x86_64 的 ImageBuilder：换 x86_64 的机器跑这个容器，或者在页面「设置 → 构建位置」选「SSH 构建机」，指到一台 x86_64 构建机".into()
            } else {
                "换一台 x86_64 的构建机".into()
            }),
        )),
        Err(err) => report.items.push(item(
            "arch",
            &format!("{where_}架构是 x86_64"),
            CheckStatus::Error,
            Some("check_failed"),
            format!("uname -m 没跑成：{err}"),
            None,
        )),
    }

    // ---- 5. 磁盘 ----
    // 体检跑在构建之前，第一次部署时工作目录**还没建**（实测就是这条）：直接 df 一个不存在的
    // 路径只会输出空，这项就退化成"读不到可用空间"的 warn，磁盘满这个真该挡的检查就白瞎了。
    // 往上找最近的已存在目录：同一个文件系统，可用空间是一样的。
    let out = runner.exec(&disk_probe_command(&cfg.workdir)).await;
    let avail: Result<u64, String> = match out {
        Err(e) => Err(format!("探测命令失败：{e}")),
        Ok(o) => parse_avail_bytes(&o.stdout).ok_or_else(|| {
            format!("df 没给出可解析的数字（输出：{:?}）", o.stdout.trim())
        }),
    };
    match avail {
        Err(err) => report.items.push(item(
            "disk",
            "工作区磁盘空间",
            CheckStatus::Warn,
            Some("check_failed"),
            format!("读不到 {} 所在分区的可用空间：{err}", cfg.workdir),
            None,
        )),
        Ok(avail) => {
            let gib = avail / 1024 / 1024 / 1024;
            let text = format!(
                "{} 剩余 {}（解压 ImageBuilder 约需 1.4 GB，构建再吃约 1 GB）",
                cfg.workdir,
                crate::runner::human_bytes(avail)
            );
            let status = if gib < DISK_ERROR_GB {
                CheckStatus::Error
            } else if gib < DISK_WARN_GB {
                CheckStatus::Warn
            } else {
                CheckStatus::Ok
            };
            let (code, fix) = match status {
                CheckStatus::Error => (
                    Some("disk_too_low"),
                    Some(format!(
                        "清理 {}/builds 与 {}/ib 里的旧组合，或把可用空间提到 {} GB 以上",
                        cfg.workdir, cfg.ib_cache_dir, DISK_WARN_GB
                    )),
                ),
                CheckStatus::Warn => (
                    Some("disk_tight"),
                    Some(format!(
                        "能跑，但同盘再放第二个 ImageBuilder 组合就可能中途 No space left；建议清到 {} GB 以上",
                        DISK_WARN_GB
                    )),
                ),
                _ => (None, None),
            };
            report
                .items
                .push(item("disk", "工作区磁盘空间", status, code, text, fix));
        }
    }

    // ---- 6. zstd（缺了就只能卡在工具链阶段：tar: zstd: Cannot exec）----
    match ensure_zstd(cfg.builder_mode, runner).await {
        ZstdState::Present => report.items.push(item(
            "zstd",
            "zstd（解压 ImageBuilder 必需）",
            CheckStatus::Ok,
            None,
            "已安装".to_string(),
            None,
        )),
        ZstdState::Installed(version) => report.items.push(item(
            "zstd",
            "zstd（解压 ImageBuilder 必需）",
            CheckStatus::Fixed,
            None,
            format!("原本缺失，本次体检已自动装好（{version}）"),
            Some(
                "镜像里没有 zstd、而且 apt 包索引是空的，建议在建镜像时就装好并 apt-get update"
                    .into(),
            ),
        )),
        ZstdState::MissingInImage(why) => report.items.push(item(
            "zstd",
            "zstd（解压 ImageBuilder 必需）",
            CheckStatus::Error,
            Some("zstd_missing_in_image"),
            why.clone(),
            Some("重建镜像：apt-get install -y zstd（清单见 Dockerfile 运行层那段注释）".into()),
        )),
        ZstdState::Failed(why) => report.items.push(item(
            "zstd",
            "zstd（解压 ImageBuilder 必需）",
            CheckStatus::Error,
            Some("zstd_install_failed"),
            why.clone(),
            Some("在构建机上执行：sudo apt-get update && sudo apt-get install -y zstd".into()),
        )),
    }

    // ---- 7. 构建依赖工具 ----
    let probe = TOOLS_PROBE;
    match runner.exec(probe).await {
        Err(err) => report.items.push(item(
            "tools",
            "make/wget/flock/tar/sha256sum 等构建依赖",
            CheckStatus::Warn,
            Some("check_failed"),
            format!("检查命令没跑成：{err}"),
            None,
        )),
        Ok(o) => {
            let missing: Vec<&str> = o
                .stdout
                .lines()
                .filter_map(|l| l.strip_prefix("MISS ").map(|t| t.trim()))
                .collect();
            let hard: Vec<&str> = missing
                .iter()
                .copied()
                .filter(|t| !SOFT_TOOLS.contains(t))
                .collect();
            let soft: Vec<&str> = missing
                .iter()
                .copied()
                .filter(|t| SOFT_TOOLS.contains(t))
                .collect();
            if hard.is_empty() && soft.is_empty() {
                report.items.push(item(
                    "tools",
                    "make/flock/tar/sha256sum 等构建依赖",
                    CheckStatus::Ok,
                    None,
                    "make wget flock tar sha256sum git file openssl qemu-img mkisofs mcopy 全在".to_string(),
                    None,
                ));
            } else if !hard.is_empty() {
                report.items.push(item(
                    "tools",
                    "make/flock/tar/sha256sum 等构建依赖",
                    CheckStatus::Error,
                    Some("missing_tool"),
                    format!("缺少必需工具：{}", hard.join(" ")),
                    Some(hard_tools_fix_text(&hard, local_mode)),
                ));
            } else {
                // 工具名 ≠ apt 包名的那几个必须映射，否则给出去的可复制命令直接 apt 失败
                let pkgs: Vec<&str> = soft.iter().copied().map(apt_pkg_for).collect();
                report.items.push(item(
                    "tools",
                    "make/flock/tar/sha256sum 等构建依赖",
                    CheckStatus::Warn,
                    Some("missing_optional_tool"),
                    format!("缺少可选工具：{}", soft.join(" ")),
                    Some(format!(
                        "sudo apt-get install -y {}（缺 qemu-img 时选 qcow2/vdi/vmdk/vhdx 会在构建前被拦下；缺 genisoimage 时选 ISO 也会被构建前拦下 —— IB 包里的 mkisofs 只是指向它的软链，机器上没有就是没有；缺 openssl 时 root 密码改走设备端设置）",
                        pkgs.join(" ")
                    )),
                ));
            }
        }
    }

    // ---- 8. 工作目录可写 ----
    // 属主用 `stat` 实测，而不是把配置里的用户名抄一遍：本机模式下没有"配置里的用户"，
    // 而真正决定能不能写的就是这个目录在文件系统上的属主。
    let probe = writability_probe(&cfg.workdir);
    match runner.exec(&probe).await {
        Ok(o) if probe_says_writable(&o.stdout) => report.items.push(item(
            "workdir",
            "工作目录可写",
            CheckStatus::Ok,
            None,
            format!(
                "{} 可写（属主 {}）",
                cfg.workdir,
                owner_label(parse_key_value_string(&o.stdout, "OWNER"))
            ),
            None,
        )),
        Ok(o) => report.items.push(item(
            "workdir",
            "工作目录可写",
            CheckStatus::Error,
            Some("workdir_not_writable"),
            format!("{} 建不出文件：{}", cfg.workdir, first_problem(&o)),
            Some(workdir_fix_text(cfg, local_mode)),
        )),
        Err(err) => report.items.push(item(
            "workdir",
            "工作目录可写",
            CheckStatus::Error,
            Some("workdir_not_writable"),
            format!("探测命令失败：{err}"),
            None,
        )),
    }

    // ---- 8b. 工具链缓存目录可写 ----
    // 为什么不并进上面那项：两个目录现在都从数据目录派生（<data>/builder、<data>/ib_cache），
    // 但失败原因可以不同 —— 例如升级后只预建了 builder/ 没有 ib_cache/，或 ssh 模式下
    // 构建机上只建了一个。只查 workdir 的话，构建会跑到工具链阶段才炸在
    //     mkdir: cannot create directory '/data/ib_cache': Permission denied
    // 而前端把 toolchain 阶段的失败显示成"下载失败，多半是链路抖动"——方向完全错。
    let ib_probe = writability_probe(&cfg.ib_cache_dir);
    match runner.exec(&ib_probe).await {
        Ok(o) if probe_says_writable(&o.stdout) => {
            let mut detail = format!(
                "{} 可写（属主 {}）",
                cfg.ib_cache_dir,
                owner_label(parse_key_value_string(&o.stdout, "OWNER"))
            );
            // 新布局下 ib_cache 永远与 builder 并列（都从数据目录派生），说清楚防止用户去找旧路径
            detail.push_str(&format!("；它与 {} 并列，两者都由 WRT_DATA_DIR 派生", cfg.workdir));
            report.items.push(item("ib_cache", "工具链缓存目录可写", CheckStatus::Ok, None, detail, None));
        }
        Ok(o) => report.items.push(item(
            "ib_cache",
            "工具链缓存目录可写",
            CheckStatus::Error,
            Some("ib_cache_not_writable"),
            format!("{} 建不出文件：{}", cfg.ib_cache_dir, first_problem(&o)),
            Some(ib_cache_fix_text(cfg, local_mode)),
        )),
        Err(err) => report.items.push(item(
            "ib_cache",
            "工具链缓存目录可写",
            CheckStatus::Error,
            Some("ib_cache_not_writable"),
            format!("探测命令失败：{err}"),
            Some(ib_cache_fix_text(cfg, local_mode)),
        )),
    }

    // ---- 9. 缓存与上次残留（只报不删；删在构建流程里按白名单 / LRU 做）----
    // 三件事一起探，因为它们都是“`ib/` 是跟 (版本,target,subtarget) 走的共享缓存”带出来的：
    // ① 已解压组合数与占用（超阈值按 LRU 清整组合）；
    // ② `<IB>/packages/` 里有没有上一轮留下的第三方包——进程被 kill / 容器重启时收尾不跑，
    //    而这个目录官方就是当包源挂上的（下一次构建会把它当本地源装进镜像）；
    // ③ 第三方包下载缓存 `<workdir>/repo-cache/` 占多少、有没有超上限（上限在「设置」页调）。
    let probe = cache_probe_cmd(source, &cfg.ib_cache_dir, &cfg.workdir);
    match runner.exec(&probe).await {
        Ok(o) => {
            let p = parse_cache_probe(&o.stdout);
            let (status, fix) = cache_verdict(&p);
            report.items.push(item(
                "cache",
                &format!("ImageBuilder 缓存与上次残留（只数 {} 的目录）", source.label()),
                status,
                if status == CheckStatus::Warn {
                    Some("ib_cache_residue")
                } else {
                    None
                },
                cache_detail(source, &p),
                fix,
            ));
            let (rc_status, rc_fix) = repo_cache_verdict(cfg.repo_cache_max_gb, &p);
            report.items.push(item(
                "repo_cache",
                "第三方包下载缓存",
                rc_status,
                if rc_status == CheckStatus::Warn {
                    Some("repo_cache_over_limit")
                } else {
                    None
                },
                repo_cache_detail(&cfg.workdir, cfg.repo_cache_max_gb, &p),
                rc_fix,
            ));
        }
        Err(err) => {
            report.items.push(item(
                "cache",
                "ImageBuilder 缓存与上次残留",
                CheckStatus::Info,
                None,
                format!("读不到缓存目录：{err}"),
                None,
            ));
            report.items.push(item(
                "repo_cache",
                "第三方包下载缓存",
                CheckStatus::Info,
                None,
                format!("读不到缓存目录：{err}"),
                None,
            ));
        }
    }

    // ---- 9. 官方包索引是不是同一次构建（只警告，不拦）----
    // 两侧索引不同期时，新包依赖的库可能在旧索引里不存在，make image 会挂在装包上。
    // 实测过一次（见 index_fresh 模块头），所以这里把两边的日期直接写出来，
    // 不用用户去 curl 表头。不拦的理由：依赖不一定真的对不上，拦太死会挡住能成的构建。
    match fresh {
        IndexCheck::Done(f) => {
            let status = if f.skewed {
                CheckStatus::Warn
            } else if f.unknown {
                CheckStatus::Info
            } else {
                CheckStatus::Ok
            };
            report.items.push(item(
                "repo_index",
                "官方包索引是否同期（target / arch）",
                status,
                if f.skewed { Some("repo_index_skew") } else { None },
                &f.detail,
                f.fix(),
            ));
        }
        IndexCheck::Skipped(why) => report.items.push(item(
            "repo_index",
            "官方包索引是否同期（target / arch）",
            CheckStatus::Skipped,
            Some("not_checked"),
            why,
            None,
        )),
    }

    report.finish(started)
}

/// 缺了会让构建直接失败的工具 vs 只影响功能的工具（见 `内部设计记录 04` §5）
/// 缺了只警告、不当失败的软工具。
/// qemu-img/mkisofs/mcopy 是第 7 步镜像格式带进来的：
/// - qcow2/vdi/vmdk/vhdx 靠 `qemu-img`（走 PATH，**IB 包内不带**，实测 25.12.2 x86 没有）；
/// - ISO 靠 mkisofs/genisoimage/xorrisofs：IB 包内 `staging_dir/host/bin/mkisofs` 只是指向
///   系统 genisoimage 的软链（25.12.2 x86 实测），机器上没装就是悬空，所以这里缺只警告；
///   真正选了 ISO 且 PATH 与 host/bin 两侧都没有可用候选时，构建前的格式预检会拦
///   （见 `build/imagefmt.rs::tools_required`）；
/// - mcopy（mtools）同样常由 IB 包自带，缺了只警告。
const SOFT_TOOLS: [&str; 5] = ["file", "openssl", "qemu-img", "mkisofs", "mcopy"];
/// 命令名 → apt 包名（不给映射的话，照着提示敲会拿到 "Unable to locate package"）。
/// `pipeline.rs` 报 `missing_build_tool` 时也用它给可复制的命令，所以是 pub(crate)。
pub(crate) fn apt_pkg_for(tool: &str) -> &str {
    match tool {
        "qemu-img" => "qemu-utils",
        "mkisofs" => "genisoimage",
        "mcopy" => "mtools",
        // 必需工具里也有两个名字对不上包名：flock 属 util-linux、sha256sum 属 coreutils。
        // 缺必需工具时给的是可复制的 apt 命令，不映射就当场 "Unable to locate package"。
        "flock" => "util-linux",
        "sha256sum" => "coreutils",
        other => other,
    }
}
/// 缺**必需**工具时的修法文案。为什么按模式给：两种模式说的不是同一台机器。
/// 本机模式下构建就发生在这个容器里，而容器里没有 sudo（uid 也不是 root）——
/// 照抄 `sudo apt-get install -y …` 只会得到 `bash: sudo: command not found`，
/// 就算装上也会在下一次重建镜像时没了。真要修的是改 Dockerfile 运行层并重建。
/// ssh 模式才是"在那台构建机上 apt"。与 `outbound`、`arch` 两项按模式给 fix 的先例一致。
fn hard_tools_fix_text(tools: &[&str], local_mode: bool) -> String {
    let pkgs: Vec<&str> = tools.iter().copied().map(apt_pkg_for).collect();
    // 只在真的对不上时才解释这一句，否则用户要多读一句无关的话
    let renames: Vec<String> = tools
        .iter()
        .copied()
        .filter(|t| apt_pkg_for(t) != *t)
        .map(|t| format!("{t} 属 {}", apt_pkg_for(t)))
        .collect();
    let rename_note = if renames.is_empty() {
        String::new()
    } else {
        format!("（给出的是 apt 包名，不是命令名：{}）", renames.join("、"))
    };
    let names = tools.join(" ");
    let pkgs_joined = pkgs.join(" ");
    if local_mode {
        format!(
            "本容器里没有 {names}：镜像就没带。改 Dockerfile 运行层的 apt 清单（要加的是 {pkgs_joined}）并重建镜像 \
             {rename_note}—— 那一层末尾还有一圈 `command -v` 自检，漏装会在**打镜像时**就失败，不用等构建跑到中途。\
             别在运行中的容器里现装：这个容器没有 sudo，而且装上的东西下次重建就没了"
        )
    } else {
        format!("在构建机上执行：sudo apt-get update && sudo apt-get install -y {pkgs_joined} {rename_note}").trim_end().to_string()
    }
}
/// 探测命令。`wget` 是实测要加的：`make image` 组镜像时由 ImageBuilder 自己调 wget 拉包
/// （我们传 `WGETRC=` 就是给它用的），缺了会挂在最后一步。
/// `git` 是 snapshots 实测补的（构建 b20261203-213010-1af733）：ImageBuilder 写 `profiles.json` 那一步
/// 会跑 `scripts/json_overview_image_info.py`，上游 master 上它调 `git rev-parse HEAD`，
/// 而它只容忍"不是 git 仓库"（returncode 非 0），不容忍"没有 git 这个程序"（Python 直接抛
/// `FileNotFoundError`）。缺 git 的构建**镜像已经组完了**，却挂在最后一步只留一段 traceback，
/// 所以按必需工具处理：在体检阶段就拦，而不是等 3 分钟 make 跑到尾声。
/// release 分支（24.10 / 23.05 / IWRT 25.12.2）的脚本不调 git —— 已知副作用：ssh 构建机没装 git 时，
/// 只建 release 版本也会被拦（见 内部决策记录 05 的决定）。代价是构建机上多 5 MB，比"先跑 3 分钟再挂"便宜。
const TOOLS_PROBE: &str =
    "for t in make wget flock tar sha256sum git file openssl qemu-img mkisofs mcopy; do command -v $t >/dev/null 2>&1 || echo MISS $t; done; echo DONE";
/// `ib/` 缓存超过这个量就提示按 LRU 清（约 8 个组合）
const IB_LRU_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// 体检第 9 项的探测命令（第 9 项现在要看三件事，见 [`parse_cache_probe`]）。
/// 抽成函数是为了在单测里钉住形状，最关键的两处：
/// * 已解压组合是 `<ib_cache_dir>/<key>/immortalwrt-imagebuilder-…/`（**不是** `<ib_cache_dir>/immortalwrt-imagebuilder-…/`），
///   数错了会永远报“0 个缓存”；
/// * 残留包只能按官方清单（`<key>/.wrt-ib-packages`）比；没清单的组合**不计数**，另走 `NOLIST` 报一条
///   能操作的提示 —— 拿“目录里有东西”当残留会把官方自带的 libc/kernel 包报成残留。
pub fn cache_probe_cmd(source: Source, ib_dir: &str, workdir: &str) -> String {
    let wd = workdir.trim_end_matches('/');
    let idx = crate::build::toolchain::IB_INDEX_FILES
        .iter()
        .map(|f| format!("-e {f}"))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "cd {ib} 2>/dev/null || exit 0; \
         printf 'IB='; for d in {pfx}-*/; do ls -d \"$d\"{pfx}-imagebuilder-*/ >/dev/null 2>&1 && echo x; done | wc -l; \
         printf 'IBSIZE='; du -sx --block-size=1 . 2>/dev/null | awk '{{print $1}}'; \
         printf 'DOWNLOADS='; ls -1 ./*/*.tar.zst 2>/dev/null | wc -l; \
         printf 'BUILDS='; ls {wd}/builds 2>/dev/null | wc -l; \
         printf 'RESIDUE='; for p in {pfx}-*/{pfx}-imagebuilder-*/packages; do \
         [ -d \"$p\" ] || continue; a=\"$(dirname \"$p\")/../.wrt-ib-packages\"; [ -s \"$a\" ] || continue; \
         ls -1 \"$p\" 2>/dev/null | grep -Fxv -f \"$a\" | grep -Fxv {idx} | wc -l; done | awk '{{s+=$1}} END {{print s+0}}'; \
         printf 'NOLIST='; for p in {pfx}-*/{pfx}-imagebuilder-*/packages; do \
         [ -d \"$p\" ] || continue; [ -s \"$(dirname \"$p\")/../.wrt-ib-packages\" ] || echo x; done | wc -l; \
         printf 'REPOCACHE='; du -sx --block-size=1 {rc} 2>/dev/null | awk '{{print $1}}'; \
         printf 'REPOCACHE_N='; ls -1 {rc} 2>/dev/null | wc -l; \
         printf 'LEGACY='; for d in */; do case \"$d\" in immortalwrt-*/|openwrt-*/) ;; *) echo x;; esac; done | wc -l; echo END",
        ib = sh_quote(ib_dir),
        // {pfx} 是 ImageBuilder 解压目录名的前缀（两个源不同：immortalwrt- / openwrt-），
        // 与 `ib =`（缓存根目录）不是一回事，所以名字分开写。
        // IB / RESIDUE / NOLIST 三项都限定在 `{pfx}-*/` 之下：换源前的旧命名目录
        // （不带前缀）不会被新的 ib_key 命中，把它算进"本源有几个组合"就会报出
        // "有 3 个组合，但每次构建都说没缓存"这种自相矛盾的结论。
        pfx = source.slug(),
        wd = sh_quote(wd),
        rc = sh_quote(&format!("{wd}/repo-cache")),
        idx = idx,
    )
}

/// 第 9 项探测结果（全 0 是合法结果：缓存目录还不存在）
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CacheProbe {
    pub ib: i64,
    pub ib_size: u64,
    pub downloads: i64,
    pub builds: i64,
    /// 有官方清单的那些组合里，`packages/` 中名单外、也不是索引的文件数
    pub residue: i64,
    /// 没官方清单（本机制上线前的老缓存）的组合数 —— 这些组合的残留包**没敢清**
    pub no_list: i64,
    pub repo_cache: u64,
    pub repo_cache_entries: i64,
    /// 目录名**不带源前缀**的旧缓存组合数（换源改造之前的命名：`24.10.7-ath79-generic`）。
    /// 新键是 `immortalwrt-24.10.7-ath79-generic`，所以这些目录不会再被复用，
    /// 只会白占磁盘 —— 不写出来，用户只会看到"缓存 3 个组合"却一个都命中不了。
    pub legacy: i64,
}

fn parse_cache_probe(text: &str) -> CacheProbe {
    let n = |k: &str| parse_key_value_i32(text, k).unwrap_or(0);
    CacheProbe {
        ib: n("IB"),
        ib_size: n("IBSIZE").max(0) as u64,
        downloads: n("DOWNLOADS"),
        builds: n("BUILDS"),
        residue: n("RESIDUE"),
        no_list: n("NOLIST"),
        repo_cache: n("REPOCACHE").max(0) as u64,
        repo_cache_entries: n("REPOCACHE_N"),
        legacy: n("LEGACY"),
    }
}

/// 第 9 项正文（进体检页，也进日志）：把“多少个、多大、有没有残留”写成能对着做决定的一句话
fn cache_detail(source: Source, p: &CacheProbe) -> String {
    // 组合数按**本源**统计（探测命令的目录前缀就是源 slug），
    // 但占用与包体文件数是整个 ib/ 目录的磁盘事实 —— 两个源的缓存同住一个 ib/ 根目录，
    // 按源切分占用会让"磁盘还剩多少"这个问题答错，所以这里把口径写明白。
    let mut detail = format!(
        "{} 在这台机器上有 {} 个已解压组合；整个 ib/ 目录共 {}（含 {} 个下载包，两个源的缓存同住这一个目录）",
        source.label(),
        p.ib,
        crate::runner::human_bytes(p.ib_size),
        p.downloads
    );
    if p.builds > 0 {
        detail.push_str(&format!(
            "；builds/ 下还有 {} 个上次构建的目录 —— 正常应该在构建结束时被删掉，如果构建没跑完过就会留在这里",
            p.builds
        ));
    }
    if p.residue > 0 {
        detail.push_str(&format!(
            "；`<IB>/packages/` 里还有 {} 个名单外的残留包（上一轮被 kill / 重启没收尾）。\
             下次构建开头会自动清掉，但本次体检不删东西",
            p.residue
        ));
    }
    if p.legacy > 0 {
        // 换源改造之前的命名（不带 immortalwrt- / openwrt- 前缀）不会再被新键命中。
        // 说清楚"不会被自动复用、也不会被构建删掉"，否则只会看到磁盘一点点涨。
        detail.push_str(&format!(
            "；另有 {} 个旧命名（不带源前缀）的缓存目录，换源后不会再被复用，首次构建该组合会重下一次工具链；保留策略按 LRU 仍会清它们",
            p.legacy
        ));
    }
    if p.no_list > 0 {
        detail.push_str(&format!(
            "；有 {} 个组合缺官方包清单（本机制上线前解压的老缓存），它们的 packages/ 残留不敢清（分不清哪个是官方自带的 libc/kernel）",
            p.no_list
        ));
    }
    detail
}

fn cache_verdict(p: &CacheProbe) -> (CheckStatus, Option<String>) {
    if p.no_list > 0 {
        // 这种残留不会自动消：只有重新解压（或手动删整组合）才会生成清单
        return (
            CheckStatus::Warn,
            Some(format!(
                "重新跑一条该组合的构建（会从留下的 .tar.zst 补建清单），或现在手动删 {}/<那个组合> 让它重解压",
                "<数据目录>/ib_cache"
            )),
        );
    }
    if p.ib_size > IB_LRU_BYTES {
        return (
            CheckStatus::Warn,
            Some(format!(
                "缓存超过 {}，构建流程会按最久未用删整组合；也可以现在手动删 <数据目录>/ib_cache/<旧组合>",
                crate::runner::human_bytes(IB_LRU_BYTES)
            )),
        );
    }
    (CheckStatus::Info, None)
}

/// 第三方包下载缓存那一行：没缓存是正常态（第一次构建前就是空的），不该报成问题
fn repo_cache_detail(workdir: &str, max_gb: u64, p: &CacheProbe) -> String {
    let limit = max_gb.max(1) * 1024 * 1024 * 1024;
    format!(
        "{}/repo-cache 共 {}（{} 个条目），上限 {}（{} GB）；不勾「本次全部重新下载」时就用它，超上限按最久未用自动清",
        workdir.trim_end_matches('/'),
        crate::runner::human_bytes(p.repo_cache),
        p.repo_cache_entries,
        crate::runner::human_bytes(limit),
        max_gb
    )
}

fn repo_cache_verdict(max_gb: u64, p: &CacheProbe) -> (CheckStatus, Option<String>) {
    let limit = max_gb.max(1) * 1024 * 1024 * 1024;
    if p.repo_cache > limit {
        // 真到这里多半是清理那步没跑成（每次构建后都会查，正常不会超）
        return (
            CheckStatus::Warn,
            Some("构建日志里看 `repo_cache_prune_failed`；或直接删 <工作目录>/repo-cache/ 下的旧条目（只是下次要多下一次）".into()),
        );
    }
    (CheckStatus::Info, None)
}

enum ZstdState {
    Present,
    /// 只有 ssh 模式会走到：本次体检在构建机上装好了
    Installed(String),
    Failed(String),
    /// 本机模式缺 zstd：**不**在运行中的容器里 apt 装（重建容器就没了，而且镜像内容应可复现），
    /// 直接报 error，把修法写回 Dockerfile
    MissingInImage(String),
}

/// 缺 zstd 就自动补一次。
///
/// 这里有个真实的坑：镜像里的 apt 包索引是空的，直接 `apt-get install zstd` 会报
/// `E: Unable to locate package zstd`，看起来像"没有权限/没有这个包"，实际上只是
/// 没跑 `apt-get update`（见 `内部设计记录 04` §4.3 ①）。所以顺序固定为 update → install → 复查。
async fn ensure_zstd(mode: BuilderMode, runner: &dyn Runner) -> ZstdState {
    if let Ok(out) = runner.exec("command -v zstd").await {
        if out.ok() && !out.stdout.trim().is_empty() {
            return ZstdState::Present;
        }
    }
    if mode == BuilderMode::Local {
        // 实测：缺 zstd 时工具链阶段的第一句就是 `tar (child): zstd: Cannot exec`，
        // 挂在解压 100+ MB 工具链那一步，很晚、也很难联想到"镜像少装一个包"。
        return ZstdState::MissingInImage(
            "本容器里没有 zstd：解压 ImageBuilder 必需。这类工具应在构建镜像时装好（Dockerfile 运行层的 apt-get install zstd），而不是在运行中的容器里现装 —— 现装的东西重建容器就没了，而且没人知道那次 apt 拉到了哪个版本".to_string(),
        );
    }
    tracing::warn!("构建机缺 zstd，尝试 sudo apt-get update + install 自动补上");

    let fix = "sudo -n apt-get update -qq && sudo -n apt-get install -y zstd >/dev/null && command -v zstd && zstd --version";
    match tokio::time::timeout(Duration::from_secs(300), runner.exec(fix)).await {
        Err(_elapsed) => ZstdState::Failed("自动安装超过 300s 没结束（apt 源可能不通）".into()),
        Ok(Err(err)) => ZstdState::Failed(format!("自动安装失败：{err}")),
        Ok(Ok(out)) if !out.ok() => ZstdState::Failed(format!(
            "自动安装失败（退出码 {}）：{}",
            out.code,
            first_problem(&out)
        )),
        Ok(Ok(out)) => {
            let version = out
                .stdout
                .lines()
                .rev()
                .find(|l| l.contains("zstd"))
                .unwrap_or("已安装")
                .trim()
                .to_string();
            ZstdState::Installed(version)
        }
    }
}

/// SSH 失败分类：口令错和端口错必须给不同 code —— 用户看到"连不上"会去查网络和端口，
/// 看到"认证失败"才会去查口令，两者混在一起就只能瞎试。
/// （设置页「测试连接」也用它，见 `settings::ssh_test`。）
pub fn classify_ssh_failure(builder: &str, reason: &str) -> (&'static str, String) {
    let lower = reason.to_lowercase();
    if lower.contains("认证") || lower.contains("auth") || lower.contains("permission denied") {
        return (
            "ssh_auth_failed",
            format!(
                "确认设置页里的 SSH 口令是否与 {builder} 这个账号的口令一致（口令明文存在 app.db，容器重建不会丢）"
            ),
        );
    }
    if lower.contains("超时") || lower.contains("timed out") {
        return (
            "ssh_timeout",
            "端口开着但没响应：检查中间防火墙是否只做了一半放行，或构建机负载过高".to_string(),
        );
    }
    (
        "ssh_connect_failed",
        format!(
            "检查构建机是否在跑、{builder} 端口是否映射对（docker compose ps / nc -zv）"
        ),
    )
}

/// `RunErrorKind` 留在这里给上层（构建流水线）复用，避免它自己再去 match 字符串。
pub fn kind_hint(kind: RunErrorKind) -> &'static str {
    match kind {
        RunErrorKind::Connect => "ssh_connect_failed",
        RunErrorKind::Auth => "ssh_auth_failed",
        RunErrorKind::Timeout => "ssh_timeout",
        RunErrorKind::Exit => "command_failed",
        RunErrorKind::Sftp => "sftp_failed",
        RunErrorKind::LocalIo => "local_io",
        RunErrorKind::Protocol => "ssh_protocol",
    }
}

/// `RC=0` / `BUILDS=3` 这类单行键值。
fn parse_key_value_i32(text: &str, key: &str) -> Option<i64> {
    parse_key_value_string(text, key)?.parse().ok()
}

fn parse_key_value_string(text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    text.lines()
        .find_map(|l| l.strip_prefix(&prefix))
        .map(|v| v.trim().to_string())
}

/// `df --output=avail` 的输出可能带前导空格，也可能是多行；取最后一个纯数字。
/// 磁盘探测命令：先往上走找到最近的已存在目录，再 df。
/// `--output=avail` 是 coreutils 的写法；老 df 不认，所以留了 `awk` 兜底。
/// 工作目录不可写的修法文案。两种模式给的是**不同机器上**的命令：
/// local 是容器/宿主机权限问题，ssh 是「构建机上没人预建目录」——
/// 这是把 workdir/ib_cache 改成从数据目录派生后**第一次切 ssh 最容易撞**的错，
/// 文案必须能直接抄（mkdir -p + chown），且不许出现任何环境变量名形式的"可配项"：
/// 这两个路径只能由数据目录派生，写一个根本不存在的键名只会让人去改一个改了没用的地方。
fn workdir_fix_text(cfg: &Config, local_mode: bool) -> String {
    let root = parent_dir(&cfg.workdir);
    if local_mode {
        format!(
            "{w} 在本容器里不可写。最常见原因是数据目录由 docker 首次以 root 建（755），容器进程写不进去。先试：\
             mkdir -p {w} {ib} && chmod -R 777 {w} {ib}（在宿主机对挂载进容器的目录做，或在容器 shell 里做都行）。\
             这个路径由 WRT_DATA_DIR 派生（<数据目录>/builder），不在设置页里；要挪只能改 WRT_DATA_DIR 并同步改卷挂载",
            w = cfg.workdir,
            ib = cfg.ib_cache_dir
        )
    } else {
        format!(
            "{w} 是**构建机上**的目录：切到 ssh 后需要你先在构建机上预建（以 {u} 能写为准），第一次构建就会停在这一步。在构建机执行：\
             mkdir -p {w} {ib} && chown -R {u}:{u} {root}",
            w = cfg.workdir,
            ib = cfg.ib_cache_dir,
            u = cfg.ssh.user,
            root = root
        )
    }
}

/// `/data/builder` → `/data`（chown 的公共父目录）。没有 `/` 就原样返回。
fn parent_dir(p: &str) -> String {
    match p.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => p[..i].to_string(),
        None => p.to_string(),
    }
}

/// 工具链缓存目录建不出来时的修法文案。为什么单独写：本机模式下最容易踩的是
/// 数据目录权限（docker 首建 root 755）；ssh 模式下最容易踩的是**构建机上没预建**
/// （新布局要求构建机上存在 <数据目录>/builder 与 <数据目录>/ib_cache）。
/// 报错长得像"下载失败"，所以修法必须给可抄的命令。
fn ib_cache_fix_text(cfg: &Config, local_mode: bool) -> String {
    let root = parent_dir(&cfg.ib_cache_dir);
    if local_mode {
        format!(
            "{dir} 在本容器里建不出来。本机模式下这个路径必须在本容器内存在且可写（由 WRT_DATA_DIR 派生为 <数据目录>/ib_cache）：\
             mkdir -p {dir} && chmod -R 777 {dir}。旧布局的 <数据目录>/builder/ib 已不再被读取，\
             想省一次重新下载可以 mv 过来，否则让它重新下",
            dir = cfg.ib_cache_dir
        )
    } else {
        format!(
            "{dir} 是**构建机上**的目录，需要预建。在构建机执行：\
             mkdir -p {w} {dir} && chown -R {u}:{u} {root}",
            dir = cfg.ib_cache_dir,
            w = cfg.workdir,
            u = cfg.ssh.user,
            root = root
        )
    }
}

/// 目录可写性探测命令。要点：`WROTE=ok` 必须只在"建目录 + 建文件 + 删文件"全成功时才打印。
///
/// 为什么专门提这句：旧写法结尾是无条件的 `; echo WRITABLE`，判断又只看 stdout 里有没有
/// `WRITABLE` —— 于是 mkdir 被 Permission denied 挡住时 stdout 照样有 WRITABLE，
/// 体检就把不可写的目录报成"可写（属主 未知）"，构建接着往下跑，最后炸在工具链阶段
/// 一句 `mkdir: cannot create directory …: Permission denied`（现网实测）。
/// 属主单独问（`stat` 失败也不影响结论），失败时错误在 stderr，由调用方取第一行。
fn writability_probe(dir: &str) -> String {
    let probe_file = format!("{dir}/.wrt-probe");
    format!(
        "mkdir -p {d} && touch {f} && rm -f {f} && printf 'WROTE=ok\n'; \
         printf 'OWNER='; stat -c %u {d} 2>/dev/null || echo UNKNOWN",
        d = sh_quote(dir),
        f = sh_quote(&probe_file)
    )
}

/// 把 `stat -c %u` 的数字属主翻成看得懂的说法。
/// 用数字而不是 `%U`：Unraid 上数据目录常是 99:100（nobody:users），而运行镜像里没有
/// uid 99 的 passwd 条目，`%U` 只会给 `UNKNOWN` —— 恰恰是把"容器身份与目录属主不一致"
/// 这个最关键的线索抹掉了。
fn owner_label(raw: Option<String>) -> String {
    match raw.as_deref() {
        Some("0") => "uid 0（root）".to_string(),
        Some(v) if v.bytes().all(|c| c.is_ascii_digit()) => format!("uid {v}"),
        _ => "未知（stat 没跑成，目录可能不存在）".to_string(),
    }
}

/// 探测结果里"确实写成功"的唯一判据。
fn probe_says_writable(stdout: &str) -> bool {
    parse_key_value_string(stdout, "WROTE").as_deref() == Some("ok")
}

fn disk_probe_command(workdir: &str) -> String {
    format!(
        "d={q}; while [ ! -d \"$d\" ] && [ \"$d\" != / ]; do d=$(dirname \"$d\"); done; \
         df -B1 --output=avail \"$d\" 2>/dev/null | tail -1 || df -B1 \"$d\" | awk 'NR==2{{print $4}}'",
        q = sh_quote(workdir)
    )
}

fn parse_avail_bytes(text: &str) -> Option<u64> {
    text.split_whitespace()
        .filter_map(|t| t.parse::<u64>().ok())
        .next_back()
}

/// 把 curl 的退出码翻译成人话。35 这一条是实测撞出来的：构建机出网走透明网关，
/// mirrors 域名的 TLS 会被掐，而原计划只分了 DNS/证书/超时三类，遇到 35 会被误判成证书坏了。
fn describe_curl_failure(rc: i64, extra: &str, url: &str) -> (String, String) {
    let (what, fix) = match rc {
        6 => (
            "解析不了域名（curl 6）：构建机 DNS 没配好，或这个域名根本没被网关放行",
            "在构建机上执行 getent hosts 看能不能解析；换 IWRT_DOWNLOAD_BASE 指向可达的镜像",
        ),
        7 => (
            "连不上下载站（curl 7）：网络到不了，或被防火墙挡",
            "确认构建机能出网；容器模式网络下检查宿主机转发",
        ),
        28 => (
            "下载站响应超时（curl 28）：链路太慢或被中途掐",
            "重试；持续超时就把 IWRT_DOWNLOAD_BASE 换成内网镜像",
        ),
        35 => (
            "TLS 握手被中间设备断开（curl 35）：常见于代理/网关拦了这个域名",
            "保持 IWRT_DOWNLOAD_BASE=https://downloads.immortalwrt.org（实测这个域名可达），不要换成 mirrors.* 域名",
        ),
        60 => (
            "证书链校验失败（curl 60）：CA 证书缺失或系统时间不对",
            "sudo apt-get install -y ca-certificates；并检查构建机时钟",
        ),
        22 => (
            "下载站返回了 HTTP 错误（curl 22）",
            "多半是这个版本目录不存在，确认页面上选的版本号在下拉里存在",
        ),
        _ => (
            "curl 报了未预期的退出码",
            "在构建机上手动跑一次这条命令看详细报错",
        ),
    };
    let tail = if extra.trim().is_empty() {
        String::new()
    } else {
        format!("；curl 输出：{}", extra.trim())
    };
    (
        format!("探测 {url} 失败：{what}{tail}（退出码 {rc}）"),
        fix.to_string(),
    )
}

/// 错误摘要：stderr 第一条非噪音行，没有就退回 stdout。
fn first_problem(out: &crate::runner::ExecOutput) -> String {
    out.first_problem_line()
}

/// 校验远端某个 ImageBuilder 目录是否完整（供工具链阶段与体检复用）。
pub fn ib_required_paths() -> &'static [&'static str] {
    &IB_REQUIRED_PATHS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::local::LocalRunner;
    use crate::runner::ssh::SshRunner;

    /// 第 9 项的 shell 探测在真目录上跑一遍：已解压组合的层数是 `<ib>/<key>/<源>-imagebuilder-…/`，
    /// 数错就永远报“0 个缓存”；残留包必须按官方清单比 —— 把官方自带的 libc/kernel 报成残留，
    /// 用户就会去删不该删的东西。
    ///
    /// 顺带钉住**按源统计**：目录里同时躺着两个源的缓存时，ImmortalWrt 的探测不该数到
    /// `openwrt-imagebuilder-…`。不这样做的话，OpenWrt 页的体检会说“缓存 3 个、残留 1 个”，
    /// 而那 3 个其实是 ImmortalWrt 的 —— 用户按提示去清缓存就会删错东西。
    #[tokio::test]
    async fn cache_probe_counts_combos_residue_and_repo_cache() {
        let base = std::env::temp_dir().join(format!("iwrt-envcheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ib = base.join("ib");
        let work = base.join("work");
        // 组合 1：有官方清单，packages/ 里多了一个上一轮被 kill 留下的第三方包
        // 缓存目录名带源 slug（`builds.ib_key` 同形），官方包体名不带
        let key1 = "immortalwrt-25.12.2-x86-64";
        let combo1 = "25.12.2-x86-64";
        let root1 = format!("{key1}/immortalwrt-imagebuilder-{combo1}.Linux-x86_64");
        let pkgs1 = ib.join(&root1).join("packages");
        std::fs::create_dir_all(&pkgs1).unwrap();
        for f in [
            "libc-5.15.180-r1.apk",
            "kernel-6.6.123-r1.apk",
            "mytool_1.0_x86_64.apk",
            "packages.adb",
        ] {
            std::fs::write(pkgs1.join(f), "x").unwrap();
        }
        std::fs::write(
            ib.join(key1).join(".wrt-ib-packages"),
            "libc-5.15.180-r1.apk\nkernel-6.6.123-r1.apk\nREADME.md\n",
        )
        .unwrap();
        std::fs::write(ib.join(key1).join(format!("immortalwrt-imagebuilder-{combo1}.Linux-x86_64.tar.zst")), "x")
            .unwrap();
        // 组合 2：本机制上线前的老缓存，没清单
        let key2 = "immortalwrt-24.10.7-ath79-generic";
        let combo2 = "24.10.7-ath79-generic";
        let pkgs2 = ib
            .join(format!("{key2}/immortalwrt-imagebuilder-{combo2}.Linux-x86_64"))
            .join("packages");
        std::fs::create_dir_all(&pkgs2).unwrap();
        std::fs::write(pkgs2.join("Packages"), "x").unwrap();
        // 另一个源的缓存：同一个版本号，不同站。ImmortalWrt 的探测不该数到它
        let key3 = "openwrt-24.10.7-ath79-generic";
        let pkgs3 = ib
            .join(format!("{key3}/openwrt-imagebuilder-{combo2}.Linux-x86_64"))
            .join("packages");
        std::fs::create_dir_all(&pkgs3).unwrap();
        std::fs::write(pkgs3.join("libc-5.15.180-r1.apk"), "x").unwrap();
        // 换源前的旧命名（不带源前缀）：不该被算进"本源已解压组合"，但要单独报出来
        let legacy_root = ib
            .join("23.05.5-ath79-generic/immortalwrt-imagebuilder-23.05.5-ath79-generic.Linux-x86_64")
            .join("packages");
        std::fs::create_dir_all(&legacy_root).unwrap();
        // 第三方包下载缓存：一个条目（一个目录 = 包文件 + .meta）
        let rc = work.join("repo-cache/ab12cd34ef56ab789012-app.ipk");
        std::fs::create_dir_all(&rc).unwrap();
        std::fs::write(rc.join("app.ipk"), "xxxx").unwrap();
        std::fs::write(rc.join(".meta"), "file=app.ipk\n").unwrap();
        // 上次没收尾留下的构建目录
        std::fs::create_dir_all(work.join("builds/b7")).unwrap();

        let out = LocalRunner::new()
            .exec(&cache_probe_cmd(Source::Immortalwrt, &ib.to_string_lossy(), &work.to_string_lossy()))
            .await
            .expect("探测命令该跑成")
            .stdout;
        let p = parse_cache_probe(&out);
        assert_eq!(p.ib, 2, "两个已解压组合：{out}");
        assert_eq!(p.legacy, 1, "旧命名（不带源前缀）的目录要单独数出来：{out}");
        // 同一个目录、换成 OpenWrt 的探测：只该看到 openwrt-imagebuilder-… 那一组
        let out2 = LocalRunner::new()
            .exec(&cache_probe_cmd(Source::Openwrt, &ib.to_string_lossy(), &work.to_string_lossy()))
            .await
            .expect("探测命令该跑成")
            .stdout;
        let p2 = parse_cache_probe(&out2);
        assert_eq!(p2.ib, 1, "OpenWrt 只看到自己那组：{out2}");
        // 下载包体与占用按整个 ib/ 目录统计（磁盘事实不分源），只有"已解压组合数"按源
        assert_eq!(p2.downloads, 1, "两个源各留了一个 .tar.zst，这里看的是整个目录：{out2}");
        assert_eq!(p2.residue, 0, "OpenWrt 那组只有一个官方 libc：{out2}");
        assert_eq!(p2.no_list, 1, "OpenWrt 那组也没清单：{out2}");
        assert_eq!(p.downloads, 1, "只留了一个 .tar.zst：{out}");
        assert_eq!(
            p.residue, 1,
            "只有 mytool 算残留（libc/kernel 在清单里、packages.adb 是索引）：{out}"
        );
        assert_eq!(p.no_list, 1, "24.10 那组没清单：{out}");
        assert_eq!(p.builds, 1, "{out}");
        assert_eq!(p.repo_cache_entries, 1, "{out}");
        assert!(p.ib_size > 0 && p.repo_cache > 0, "{out}");
        // 缺清单比“有残留”更值得挡一眼：那些残留不会自动消
        let (status, fix) = cache_verdict(&p);
        let fix_text = fix.expect("该给可操作的修法");
        assert_eq!(status, CheckStatus::Warn, "{}", cache_detail(Source::Immortalwrt, &p));
        assert!(fix_text.contains("重解压"), "{fix_text}");
        let detail = cache_detail(Source::Immortalwrt, &p);
        assert!(detail.contains("残留包"), "{detail}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 缓存目录还不存在（第一次体检）时，探测输出是空的 → 全 0，而不是“读不到”
    #[test]
    fn cache_probe_tolerates_empty_or_partial_output() {
        assert_eq!(parse_cache_probe(""), CacheProbe::default());
        assert_eq!(parse_cache_probe("IB=3\nEND").ib, 3);
        assert_eq!(parse_cache_probe("IB=3\nEND").residue, 0);
        assert_eq!(parse_cache_probe("IBSIZE=-1\nEND").ib_size, 0, "负数不能当大小用");
    }

    /// 缓存未超上限不该报成问题（上限默认 2 GB）
    #[test]
    fn repo_cache_check_only_warns_over_limit() {
        let p = CacheProbe {
            repo_cache: 64 * 1024 * 1024,
            repo_cache_entries: 4,
            ..Default::default()
        };
        assert_eq!(repo_cache_verdict(2, &p).0, CheckStatus::Info);
        let big = CacheProbe {
            repo_cache: 3 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let (st, fix) = repo_cache_verdict(2, &big);
        assert_eq!(st, CheckStatus::Warn);
        assert!(fix.expect("该给修法").contains("repo-cache"));
        assert!(repo_cache_detail("/data/builder/", 2, &p).contains("/data/builder/repo-cache"));
    }

    /// 探测命令里不得出现硬编码的索引名列表（只能从 `IB_INDEX_FILES` 生成），
    /// 否则改了那边、体检这边依旧报残留
    #[test]
    fn cache_probe_uses_the_shared_index_file_list() {
        let cmd = cache_probe_cmd(Source::Immortalwrt, "/data/builder/ib", "/data/builder");
        for f in crate::build::toolchain::IB_INDEX_FILES {
            assert!(cmd.contains(&format!("-e {f}")), "{f} 没写进探测命令：{cmd}");
        }
        assert!(cmd.contains(".wrt-ib-packages"), "{cmd}");
        assert!(cmd.contains("*/immortalwrt-imagebuilder-*/packages"), "{cmd}");
        assert!(cmd.contains("/data/builder/repo-cache"), "{cmd}");
        // 目录名前缀跟着源：换成 OpenWrt 就不能再出现 immortalwrt- 前缀，
        // 否则 OpenWrt 页的体检永远报「缓存 0 个」，提示用户去重下 100 MB
        let cmd2 = cache_probe_cmd(Source::Openwrt, "/data/builder/ib", "/data/builder");
        assert!(cmd2.contains("*/openwrt-imagebuilder-*/packages"), "{cmd2}");
        assert!(!cmd2.contains("immortalwrt-imagebuilder"), "探测里混进了另一个源的前缀：{cmd2}");
    }

    #[test]
    fn parses_key_values() {
        let text = "RC=0\nOUT=200\n";
        assert_eq!(parse_key_value_i32(text, "RC"), Some(0));
        assert_eq!(parse_key_value_string(text, "OUT").as_deref(), Some("200"));
        assert_eq!(parse_key_value_i32(text, "NOPE"), None);
        // curl 失败时 OUT 里是一整行报错，不能被当成数字
        let text = "RC=6\nOUT=curl: (6) Could not resolve host: x\n";
        assert_eq!(parse_key_value_i32(text, "RC"), Some(6));
        assert!(parse_key_value_string(text, "OUT")
            .unwrap()
            .contains("Could not resolve"));
    }

    #[test]
    fn parses_df_output() {
        assert_eq!(parse_avail_bytes("  1846619447296\n"), Some(1846619447296));
        assert_eq!(
            parse_avail_bytes("Filesystem 1B-blocks\n/dev/sda1 12345\n"),
            Some(12345)
        );
        assert_eq!(parse_avail_bytes("nope"), None);
    }

    #[test]
    fn curl_exit_codes_have_distinct_meanings() {
        for rc in [6i64, 7, 28, 35, 60, 22] {
            let (detail, fix) = describe_curl_failure(rc, "", "https://x/releases/");
            assert!(
                detail.contains(&format!("curl {rc}")),
                "rc={rc} 的文案要带退出码：{detail}"
            );
            assert!(!fix.is_empty(), "rc={rc} 必须给修法");
        }
        // 35 必须指向"别换 mirrors 域名"，这是实测出来的唯一解
        let (detail, fix) = describe_curl_failure(35, "", "https://x/");
        assert!(detail.contains("TLS"));
        assert!(fix.contains("downloads.immortalwrt.org"));
    }

    /// 新布局（workdir/ib_cache 由数据目录派生）的修法文案：
    /// 必须给**可直接抄的 mkdir/chown 命令**，且不得出现任何"这两个路径可以单独配"的暗示：
    /// 它们只能由数据目录派生，文案里除了数据目录那个键不许出现第二个键名。
    /// 第一次切 ssh 最容易撞的就是「构建机上没人预建目录」，文案要把它当场说破。
    #[test]
    fn fix_texts_give_copyable_commands_and_never_deleted_vars() {
        let mut cfg = Config::from_env();
        cfg.data_dir = "/data".into();
        cfg.derive_paths();
        cfg.ssh.user = "builder".into();

        let local = workdir_fix_text(&cfg, true);
        assert!(local.contains("mkdir -p /data/builder /data/ib_cache"), "{local}");
        assert!(local.contains("WRT_DATA_DIR"), "要说明路径从哪来：{local}");
        assert!(!local.contains("WORKDIR"), "已删除的变量不能再出现：{local}");

        let ssh = workdir_fix_text(&cfg, false);
        assert!(ssh.contains("构建机"), "{ssh}");
        assert!(ssh.contains("chown -R builder:builder /data"), "{ssh}");

        let ib = ib_cache_fix_text(&cfg, false);
        assert!(ib.contains("mkdir -p /data/builder /data/ib_cache"), "{ib}");
        let ib_local = ib_cache_fix_text(&cfg, true);
        assert!(!ib_local.contains("IB_CACHE_DIR"), "已删除的变量不能再出现：{ib_local}");
        assert!(ib_local.contains("mv"), "旧布局孤儿缓存要给出 mv 的出路：{ib_local}");
    }

    /// 探测命令的结论必须来自"真的写成功"，不能来自一个无条件打印的哨兵。
    /// 这条是补现网那个假绿：不可写的目录曾经被报成"可写（属主 未知）"。
    #[test]
    fn writability_probe_reports_denied_dirs_as_denied() {
        let run = |dir: &str| {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(writability_probe(dir))
                .output()
                .expect("跑 /bin/sh -c");
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let tmp = std::env::temp_dir().join(format!("wrt-probe-{}", std::process::id()));
        let tmp = tmp.to_string_lossy().to_string();
        let good = run(&tmp);
        assert!(probe_says_writable(&good), "可写的目录要判成可写：{good:?}");

        // /proc/1/… 非 root 建不出来（旧写法在这里照样会吐一个 WRITABLE）
        let bad = run("/proc/1/wrt-probe-should-fail");
        assert!(!probe_says_writable(&bad), "建不出来的目录不能判成可写，stdout={bad:?}");
        let _ = std::process::Command::new("/bin/rm").args(["-rf", &tmp]).output();
    }

    /// 属主必须显示成数字 uid：`stat -c %U` 在运行镜像里查不到 99 的名字，只会给 UNKNOWN。
    #[test]
    fn owner_label_keeps_the_number() {
        assert_eq!(owner_label(Some("99".into())), "uid 99");
        assert_eq!(owner_label(Some("0".into())), "uid 0（root）");
        assert_eq!(owner_label(Some("UNKNOWN".into())), "未知（stat 没跑成，目录可能不存在）");
        assert_eq!(owner_label(None), "未知（stat 没跑成，目录可能不存在）");
    }

    #[test]
    fn avail_parser_tolerates_whitespace_and_rejects_garbage() {
        assert_eq!(parse_avail_bytes("\n 1789526261760\n"), Some(1_789_526_261_760));
        assert_eq!(parse_avail_bytes(""), None);
        assert_eq!(parse_avail_bytes("df: no such file"), None);
    }

    /// 第一次部署时工作目录还没建：探测命令必须往上找到已存在的目录并给出数字，
    /// 否则磁盘这项只能报"读不到"，真磁盘满时也拦不住。
    #[test]
    fn disk_probe_works_when_workdir_does_not_exist_yet() {
        let cmd = disk_probe_command("/definitely/not/here/iwrt-workdir");
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&cmd)
            .output()
            .expect("跑 /bin/sh -c");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            parse_avail_bytes(&stdout).is_some(),
            "命令没能给出可用空间数字：cmd={cmd} 输出={stdout:?}"
        );
    }

    #[test]
    fn tools_probe_covers_every_hard_tool() {
        // wget 是实测补上的：`make image` 组镜像时 ImageBuilder 自己会调 wget 拉包
        // qemu-img/mkisofs/mcopy 是第 7 步镜像格式加的软工具（缺了警告，不当失败）
        for t in ["make", "wget", "flock", "tar", "sha256sum", "git", "file", "openssl", "qemu-img", "mkisofs", "mcopy"] {
            assert!(TOOLS_PROBE.contains(t), "探测命令里少了 {t}");
        }
        for t in SOFT_TOOLS {
            assert!(TOOLS_PROBE.contains(t), "软工具也得探：{t}");
        }
    }

    /// git 必须是**必需**工具（缺 → `missing_tool` error，构建在体检阶段就停）。
    /// 归进软工具的后果：只警告、照跑，3 分钟后挂在 `make image` 尾声的 profiles.json 那一步，
    /// 只留一段 Python traceback，看不出是环境缺东西。
    #[test]
    fn git_is_a_hard_tool_not_a_soft_one() {
        assert!(TOOLS_PROBE.contains("git"), "探测命令里少了 git");
        assert!(!SOFT_TOOLS.contains(&"git"), "git 不能进 SOFT_TOOLS：缺它必须拦下构建");
    }

    /// 缺必需工具时的 fix 要按模式给。本机模式给 `sudo apt-get install` 的后果很具体：
    /// 这个容器里没有 sudo，用户照抄只会得到 `bash: sudo: command not found`。
    #[test]
    fn hard_tool_fix_points_at_the_dockerfile_in_local_mode() {
        let local = hard_tools_fix_text(&["git", "flock"], true);
        assert!(local.contains("Dockerfile"), "本机模式要指向 Dockerfile：{local}");
        assert!(!local.contains("sudo apt-get install"), "本机模式不能给 sudo：{local}");
        // 工具名 ≠ apt 包名：抄下来必须能装（flock 属 util-linux）
        assert!(local.contains("util-linux"), "要给出 apt 包名：{local}");

        let ssh = hard_tools_fix_text(&["git", "flock"], false);
        assert!(ssh.contains("sudo apt-get install -y git util-linux"), "ssh 模式给可复制命令：{ssh}");
        assert!(ssh.contains("构建机"), "要说清是哪台机器：{ssh}");
        // 命令名 == 包名时不该多一句无关的解释（git 单独缺是最常见的情况）
        let only_git = hard_tools_fix_text(&["git"], false);
        assert_eq!(only_git, "在构建机上执行：sudo apt-get update && sudo apt-get install -y git", "{only_git}");
    }

    #[test]
    fn soft_tool_hint_maps_names_to_apt_packages() {
        // 照抄 apt 命令却报 "Unable to locate package" 是最劝退的提示错误
        assert_eq!(apt_pkg_for("qemu-img"), "qemu-utils");
        assert_eq!(apt_pkg_for("mkisofs"), "genisoimage");
        assert_eq!(apt_pkg_for("mcopy"), "mtools");
        assert_eq!(apt_pkg_for("openssl"), "openssl");
        // 必需工具那支也走这张表
        assert_eq!(apt_pkg_for("flock"), "util-linux");
        assert_eq!(apt_pkg_for("sha256sum"), "coreutils");
        assert_eq!(apt_pkg_for("git"), "git");
    }

    #[test]
    fn wording_follows_the_builder_mode() {
        assert_eq!(BuilderMode::where_label(BuilderMode::Ssh), "构建机");
        assert_eq!(BuilderMode::where_label(BuilderMode::Local), "本容器");
    }

    #[test]
    fn ssh_failure_codes_are_distinct() {
        let runner = SshRunner::new(ssh_config_stub());
        let (code, _) = classify_ssh_failure(
            &runner.display(),
            "构建机认证失败（用户 builder）：服务器拒绝了这个口令",
        );
        assert_eq!(code, "ssh_auth_failed");
        let (code, _) = classify_ssh_failure(
            &runner.display(),
            "连不上构建机 1.2.3.4:2224：端口无人监听（Connection refused）",
        );
        assert_eq!(code, "ssh_connect_failed");
        let (code, _) = classify_ssh_failure(&runner.display(), "构建机操作超时（20s）：连接构建机");
        assert_eq!(code, "ssh_timeout");
    }

    #[test]
    fn report_counts_and_ok_flag() {
        let started = Instant::now();
        let r = EnvReport {
            ok: false,
            checked_at: 0,
            duration_ms: 0,
            builder: "b@h:1".to_string(),
            workdir: "/tmp".to_string(),
            items: vec![
                item("a", "A", CheckStatus::Ok, None, "", None),
                item("b", "B", CheckStatus::Warn, None, "", None),
                item("c", "C", CheckStatus::Error, Some("x"), "", None),
                item("d", "D", CheckStatus::Info, None, "", None),
                item("e", "E", CheckStatus::Skipped, None, "", None),
                item("f", "F", CheckStatus::Fixed, None, "", None),
            ],
            summary: CheckSummary::default(),
        }
        .finish(started);
        assert_eq!((r.summary.ok, r.summary.warn, r.summary.error), (1, 1, 1));
        assert_eq!(
            (r.summary.fixed, r.summary.info, r.summary.skipped),
            (1, 1, 1)
        );
        // 有 error 就一定 ok=false，warn 不挡路
        assert!(!r.ok);
    }

    #[test]
    fn serde_shape_is_stable_for_frontend() {
        let r = EnvReport {
            ok: true,
            checked_at: 1,
            duration_ms: 2,
            builder: "b@h:1".to_string(),
            workdir: "/o".to_string(),
            items: vec![item("ssh", "SSH", CheckStatus::Ok, None, "已连上", None)],
            summary: CheckSummary::default(),
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["items"][0]["status"], "ok");
        assert!(v["items"][0]["code"].is_null());
        assert!(v["items"][0]["key"].is_string());
    }

    fn ssh_config_stub() -> crate::config::SshConfig {
        crate::config::SshConfig {
            host: "127.0.0.1".to_string(),
            port: 2223,
            user: "builder".to_string(),
            password: String::new(),
            connect_timeout_secs: 5,
        }
    }
}
