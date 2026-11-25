//! 构建机体检（`GET /api/env-check`）。
//!
//! 为什么要单独做一件事：构建流水线里最贵的失败是"跑到第 5 步才发现构建机没装 zstd"
//! —— 用户已经等了 7 分钟下载工具链。体检在构建开始前（以及页面上手动点一次）把
//! 这些前提条件一次问清，并把每一项的**修法**写出来。
//!
//! 每一项都带机器可读的 `code`，前端按 code 分支、不要按文案分支。
//! 检查项清单与阈值来自 `内部设计记录 04` §5，实测补充见 `内部设计记录 04` §4.3。

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::Config;
use crate::runner::ssh::SshRunner;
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

/// 跑完整套体检。永不返回 Err：连不上构建机本身也是报告里的一项，
/// 这样前端永远能拿到一份结构化结果，而不是一个 HTTP 502。
pub async fn run(cfg: &Config, runner: &SshRunner) -> EnvReport {
    let started = Instant::now();
    let mut report = EnvReport {
        ok: false,
        checked_at: crate::db::now_ts(),
        duration_ms: 0,
        builder: format!("{}@{}:{}", cfg.ssh.user, cfg.ssh.host, cfg.ssh.port),
        workdir: cfg.ssh.workdir.clone(),
        items: Vec::new(),
        summary: CheckSummary::default(),
    };

    // ---- 1. SSH 可达 + 认证 ----
    let ssh = match tokio::time::timeout(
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

    if let Err(reason) = ssh {
        let (code, fix) = classify_ssh_failure(runner, &reason);
        report.items.push(item(
            "ssh",
            "SSH 可连接并通过密码认证",
            CheckStatus::Error,
            Some(code),
            reason.clone(),
            Some(fix),
        ));
        // 后面的项全都要在构建机上跑命令，逐个试只会把一份报告拖成 8 条同样的错
        for (key, title) in [
            ("outbound", "构建机能访问官方下载站"),
            ("toolchain_tools", "curl 与 CA 证书"),
            ("arch", "构建机架构是 x86_64"),
            ("disk", "工作区磁盘空间"),
            ("zstd", "zstd（解压 ImageBuilder 必需）"),
            ("tools", "make/flock/tar/sha256sum 等构建依赖"),
            ("workdir", "工作目录可写"),
            ("cache", "ImageBuilder 缓存与上次残留"),
        ] {
            report.items.push(item(
                key,
                title,
                CheckStatus::Skipped,
                Some("not_checked"),
                "SSH 没通，跳过这一项",
                None,
            ));
        }
        return report.finish(started);
    }

    report.items.push(item(
        "ssh",
        "SSH 可连接并通过密码认证",
        CheckStatus::Ok,
        None,
        format!("已连上 {}", runner.addr_display()),
        None,
    ));

    // ---- 2. 出网（工具链是在构建机上下载的，这项不过就一步都动不了）----
    let probe_url = format!("{}/releases/", cfg.download_base.trim_end_matches('/'));
    let out = runner
        .exec(&format!(
            "out=$(curl -sS --max-time 20 -o /dev/null -w '%{{http_code}}' {} 2>&1); rc=$?; echo \"RC=$rc\"; echo \"OUT=$out\"",
            sh_quote(&probe_url)
        ))
        .await;
    match out {
        Err(err) => report.items.push(item(
            "outbound",
            "构建机能访问官方下载站",
            CheckStatus::Error,
            Some("curl_missing_or_blocked"),
            format!("连跑探测命令都失败：{err}"),
            Some("确认构建机上有 curl，并且 SSH 通道正常".into()),
        )),
        Ok(o) => {
            let rc = parse_key_value_i32(&o.stdout, "RC").unwrap_or(-1);
            let body = parse_key_value_string(&o.stdout, "OUT").unwrap_or_default();
            if rc == 0 {
                report.items.push(item(
                    "outbound",
                    "构建机能访问官方下载站",
                    CheckStatus::Ok,
                    None,
                    format!("{probe_url} 可达（HTTP {body}）"),
                    None,
                ));
            } else {
                let (detail, fix) = describe_curl_failure(rc, &body, &probe_url);
                report.items.push(item(
                    "outbound",
                    "构建机能访问官方下载站",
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
            "构建机架构是 x86_64",
            CheckStatus::Ok,
            None,
            "x86_64".to_string(),
            None,
        )),
        Ok(o) => report.items.push(item(
            "arch",
            "构建机架构是 x86_64",
            CheckStatus::Error,
            Some("wrong_arch"),
            format!(
                "实际是 {}，官方只提供 Linux-x86_64 的 ImageBuilder",
                o.stdout.trim()
            ),
            Some("换一台 x86_64 的构建机".into()),
        )),
        Err(err) => report.items.push(item(
            "arch",
            "构建机架构是 x86_64",
            CheckStatus::Error,
            Some("check_failed"),
            format!("uname -m 没跑成：{err}"),
            None,
        )),
    }

    // ---- 5. 磁盘 ----
    let out = runner
        .exec(&format!(
            "df -B1 --output=avail {} 2>/dev/null | tail -1 || df -B1 {} | awk 'NR==2{{print $4}}'",
            sh_quote(&cfg.ssh.workdir),
            sh_quote(&cfg.ssh.workdir)
        ))
        .await;
    match out.and_then(|o| {
        parse_avail_bytes(&o.stdout).ok_or_else(|| crate::runner::RunError::Sftp {
            reason: format!("解析不了 df 输出：{}", o.stdout.trim()),
        })
    }) {
        Err(err) => report.items.push(item(
            "disk",
            "工作区磁盘空间",
            CheckStatus::Warn,
            Some("check_failed"),
            format!("读不到 {} 所在分区的可用空间：{err}", cfg.ssh.workdir),
            None,
        )),
        Ok(avail) => {
            let gib = avail / 1024 / 1024 / 1024;
            let text = format!(
                "{} 剩余 {}（解压 ImageBuilder 约需 1.4 GB，构建再吃约 1 GB）",
                cfg.ssh.workdir,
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
                        cfg.ssh.workdir, cfg.ssh.ib_cache_dir, DISK_WARN_GB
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
    match ensure_zstd(runner).await {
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
    let probe = "for t in make flock tar sha256sum file openssl; do command -v $t >/dev/null 2>&1 || echo MISS $t; done; echo DONE";
    match runner.exec(probe).await {
        Err(err) => report.items.push(item(
            "tools",
            "make/flock/tar/sha256sum 等构建依赖",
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
                    "make flock tar sha256sum file openssl 全在".to_string(),
                    None,
                ));
            } else if !hard.is_empty() {
                report.items.push(item(
                    "tools",
                    "make/flock/tar/sha256sum 等构建依赖",
                    CheckStatus::Error,
                    Some("missing_tool"),
                    format!("缺少必需工具：{}", hard.join(" ")),
                    Some(format!("sudo apt-get install -y {}", hard.join(" "))),
                ));
            } else {
                report.items.push(item(
                    "tools",
                    "make/flock/tar/sha256sum 等构建依赖",
                    CheckStatus::Warn,
                    Some("missing_optional_tool"),
                    format!("缺少可选工具：{}", soft.join(" ")),
                    Some(format!(
                        "sudo apt-get install -y {}（缺 openssl 时 root 密码改走设备端设置，固件里会短暂出现明文哈希的生成过程）",
                        soft.join(" ")
                    )),
                ));
            }
        }
    }

    // ---- 8. 工作目录可写 ----
    let probe = format!(
        "mkdir -p {} && touch {} && rm -f {} && echo WRITABLE",
        sh_quote(&cfg.ssh.workdir),
        sh_quote(&format!("{}/.iwrt-probe", cfg.ssh.workdir)),
        sh_quote(&format!("{}/.iwrt-probe", cfg.ssh.workdir))
    );
    match runner.exec(&probe).await {
        Ok(o) if o.stdout.contains("WRITABLE") => report.items.push(item(
            "workdir",
            "工作目录可写",
            CheckStatus::Ok,
            None,
            format!("{} 可写（属主 {}）", cfg.ssh.workdir, cfg.ssh.user),
            None,
        )),
        Ok(o) => report.items.push(item(
            "workdir",
            "工作目录可写",
            CheckStatus::Error,
            Some("workdir_not_writable"),
            format!("{} 建不出文件：{}", cfg.ssh.workdir, first_problem(&o)),
            Some(format!(
                "chown -R {} {} 或改 IWRT_SSH_WORKDIR",
                cfg.ssh.user, cfg.ssh.workdir
            )),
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

    // ---- 9. 缓存与上次残留（只报不删；删除在构建流程里做）----
    let probe = format!(
        "cd {} 2>/dev/null || exit 0; printf 'IB='; ls -d immortalwrt-imagebuilder-*/ 2>/dev/null | wc -l; printf 'IBSIZE='; du -sx --block-size=1 . 2>/dev/null | awk '{{print $1}}'; printf 'DOWNLOADS='; ls -1 *.tar.zst 2>/dev/null | wc -l; printf 'BUILDS='; ls {}/builds 2>/dev/null | wc -l; echo END",
        sh_quote(&cfg.ssh.ib_cache_dir),
        sh_quote(&cfg.ssh.workdir)
    );
    match runner.exec(&probe).await {
        Ok(o) => {
            let ib = parse_key_value_i32(&o.stdout, "IB").unwrap_or(0);
            let ib_size = parse_key_value_i32(&o.stdout, "IBSIZE").unwrap_or(0).max(0) as u64;
            let builds = parse_key_value_i32(&o.stdout, "BUILDS").unwrap_or(0);
            let downloads = parse_key_value_i32(&o.stdout, "DOWNLOADS").unwrap_or(0);
            let mut detail = format!(
                "ImageBuilder 缓存 {ib} 个已解压组合（含 {downloads} 个下载包，共 {}）",
                crate::runner::human_bytes(ib_size)
            );
            if builds > 0 {
                detail.push_str(&format!(
                    "；{}/builds 下还有 {builds} 个上次构建的目录 —— 正常应该在构建结束时被删掉，如果构建没跑完过就会留在这里",
                    cfg.ssh.workdir
                ));
            }
            let status = if ib_size > IB_LRU_BYTES {
                CheckStatus::Warn
            } else {
                CheckStatus::Info
            };
            let fix = if ib_size > IB_LRU_BYTES {
                Some(format!(
                    "缓存超过 {}，构建流程会按最久未用删整组合；也可以现在手动删 {}/<旧组合>",
                    crate::runner::human_bytes(IB_LRU_BYTES),
                    cfg.ssh.ib_cache_dir
                ))
            } else {
                None
            };
            report.items.push(item(
                "cache",
                "ImageBuilder 缓存与上次残留",
                status,
                None,
                detail,
                fix,
            ));
        }
        Err(err) => report.items.push(item(
            "cache",
            "ImageBuilder 缓存与上次残留",
            CheckStatus::Info,
            None,
            format!("读不到缓存目录：{err}"),
            None,
        )),
    }

    report.finish(started)
}

/// 缺了会让构建直接失败的工具 vs 只影响功能的工具（见 `内部设计记录 04` §5）
const SOFT_TOOLS: [&str; 2] = ["file", "openssl"];
/// `ib/` 缓存超过这个量就提示按 LRU 清（约 8 个组合）
const IB_LRU_BYTES: u64 = 20 * 1024 * 1024 * 1024;

enum ZstdState {
    Present,
    Installed(String),
    Failed(String),
}

/// 缺 zstd 就自动补一次。
///
/// 这里有个真实的坑：镜像里的 apt 包索引是空的，直接 `apt-get install zstd` 会报
/// `E: Unable to locate package zstd`，看起来像"没有权限/没有这个包"，实际上只是
/// 没跑 `apt-get update`（见 `内部设计记录 04` §4.3 ①）。所以顺序固定为 update → install → 复查。
async fn ensure_zstd(runner: &SshRunner) -> ZstdState {
    if let Ok(out) = runner.exec("command -v zstd").await {
        if out.ok() && !out.stdout.trim().is_empty() {
            return ZstdState::Present;
        }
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
fn classify_ssh_failure(runner: &SshRunner, reason: &str) -> (&'static str, String) {
    let lower = reason.to_lowercase();
    if lower.contains("认证") || lower.contains("auth") || lower.contains("permission denied") {
        return (
            "ssh_auth_failed",
            format!(
                "确认 IWRT_SSH_PASSWORD 是否与构建机 {} 上 {} 账号的口令一致。容器重建后口令会回到 compose 的 .env 值",
                runner.addr_display(),
                runner.user()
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
            "检查构建机是否在跑、{} 端口是否映射对（docker compose ps / nc -zv）",
            runner.addr_display()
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

    #[test]
    fn ssh_failure_codes_are_distinct() {
        let runner = SshRunner::new(ssh_config_stub());
        let (code, _) = classify_ssh_failure(
            &runner,
            "构建机认证失败（用户 builder）：服务器拒绝了这个口令",
        );
        assert_eq!(code, "ssh_auth_failed");
        let (code, _) = classify_ssh_failure(
            &runner,
            "连不上构建机 1.2.3.4:2224：端口无人监听（Connection refused）",
        );
        assert_eq!(code, "ssh_connect_failed");
        let (code, _) = classify_ssh_failure(&runner, "构建机操作超时（20s）：连接构建机");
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
            workdir: "/opt/wrtbuilder".to_string(),
            ib_cache_dir: "/opt/wrtbuilder/ib".to_string(),
            connect_timeout_secs: 5,
        }
    }
}
