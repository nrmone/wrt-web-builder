//! 工具链阶段（`build::toolchain`）的真机集成测试。
//!
//! 与 `runner_ssh.rs` 同样：没配 `WRT_SSH_PASSWORD` 时逐个跳过。
//! 会在构建机的 `/opt/wrtbuilder/ib/<key>/` 下留下真实的 ImageBuilder —— 这是**故意**的，
//! 后面端到端构建要复用同一份缓存（成功标准第 5 条）。
//!
//! ```bash
//! WRT_SSH_HOST=builder.example WRT_SSH_PORT=2223 \
//! WRT_SSH_USER=builder WRT_SSH_PASSWORD='***' \
//!   cargo test -p wrt-web-builder --test toolchain_ssh -- --nocapture --test-threads=1
//! ```

use std::path::PathBuf;
use std::time::{Duration, Instant};

use wrt_web_builder::build::toolchain::{self, ToolError};
use wrt_web_builder::build::{CollectProgress, Level};
use wrt_web_builder::config::{Config, Source, SshConfig};
use wrt_web_builder::meta::http::Http;
use wrt_web_builder::runner::ssh::SshRunner;
use wrt_web_builder::runner::{human_bytes, Runner};

fn env_cfg() -> Option<(Config, SshRunner)> {
    let password = std::env::var("WRT_SSH_PASSWORD")
        .ok()
        .filter(|p| !p.is_empty())?;
    let host = std::env::var("WRT_SSH_HOST")
        .ok()
        .filter(|h| !h.is_empty())?;
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: PathBuf::from("/tmp/iwrt-toolchain-test"),
        iwrt_download_base: std::env::var("IWRT_DOWNLOAD_BASE")
            .unwrap_or_else(|_| "https://downloads.immortalwrt.org".into()),
        owrt_download_base: std::env::var("OWRT_DOWNLOAD_BASE")
            .unwrap_or_else(|_| "https://downloads.openwrt.org".into()),
        auto_refresh: false,
        refresh_interval_hours: 6,
        snapshots_ttl_hours: 24,
        keep_build_artifacts: 10,
        ib_max_gb: 20,
        repo_cache_max_gb: 2,
        builder_mode: wrt_web_builder::config::BuilderMode::Ssh,
        workdir: "/opt/wrtbuilder".into(),
        ib_cache_dir: "/opt/wrtbuilder/ib".into(),
        build_jobs: None,
        iwrt_common_packages: String::new(),
        owrt_common_packages: String::new(),
        ssh: SshConfig {
            host,
            port: std::env::var("WRT_SSH_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2223),
            user: std::env::var("WRT_SSH_USER").unwrap_or_else(|_| "builder".into()),
            password,
            connect_timeout_secs: 15,
        },
    };
    let runner = SshRunner::new(cfg.ssh.clone());
    Some((cfg, runner))
}

macro_rules! skip_if_no_builder {
    () => {
        match env_cfg() {
            Some(v) => v,
            None => {
                eprintln!("  [跳过] 未设置 WRT_SSH_PASSWORD / WRT_SSH_HOST");
                return;
            }
        }
    };
}

#[tokio::test]
async fn prepares_2410_then_reuses_cache() {
    let (cfg, runner) = skip_if_no_builder!();
    let http = Http::new(&cfg.iwrt_download_base);

    // ---- 第一次：可能要真下载（实测最慢 ~440s） ----
    let first = CollectProgress::default();
    let t0 = Instant::now();
    let ib = toolchain::prepare(Source::Immortalwrt, &cfg, &http, &runner, "24.10.7", "ath79", "generic", &first)
        .await
        .expect("工具链准备应当成功");
    let cold = t0.elapsed();
    println!(
        "第一次 reused={} 耗时 {:.0}s root={}",
        ib.reused,
        cold.as_secs_f64(),
        ib.root
    );

    assert_ib_usable(&runner, &ib).await;

    // 下载过程必须留下进度事件（成功标准第 5 条要的就是这个）
    let events = first.progress_events();
    if !ib.reused {
        assert!(!events.is_empty(), "首次下载没有任何进度事件");
        let mut last = 0u64;
        for (done, total, rate, what) in &events {
            assert!(*done >= last, "进度倒退 {last} -> {done}");
            last = *done;
            assert_eq!(what, "下载 ImageBuilder");
            assert!(*rate < 200 * 1024 * 1024, "速率异常：{rate}");
            if let Some(t) = total {
                assert!(*t > 1_000_000, "content-length 不合理：{t}");
            }
        }
        let last_ev = events.last().unwrap();
        let total = last_ev.1.expect("官方有 content-length，进度就该带总长");
        assert_eq!(last, total, "末条进度应等于总长，否则前端进度条停在 99%");
        println!(
            "  进度事件 {} 条，末条 {} / {}（平均速率 {}/s）",
            events.len(),
            human_bytes(last),
            human_bytes(total),
            human_bytes(last_ev.2),
        );
    }

    // ---- 第二次：必须命中缓存，不下载不解压 ----
    let second = CollectProgress::default();
    let t1 = Instant::now();
    let ib2 = toolchain::prepare(Source::Immortalwrt, &cfg, &http, &runner, "24.10.7", "ath79", "generic", &second)
        .await
        .expect("第二次准备应当成功");
    let warm = t1.elapsed();
    assert!(
        ib2.reused,
        "第二次没命中缓存，说明 .wrt-ib 标记或完整性校验有问题"
    );
    assert_eq!(ib2.root, ib.root);
    assert!(
        warm < Duration::from_secs(10),
        "命中缓存却要 {warm:?}，不像只做了两次检查"
    );
    let joined = second.joined();
    assert!(
        joined.contains("复用 ib/24.10.7-ath79-generic"),
        "日志要写明复用了哪个组合：{joined}"
    );
    assert!(
        second.progress_events().is_empty(),
        "复用路径不该再发下载进度"
    );
    println!("第二次 reused=true 耗时 {:.2}s", warm.as_secs_f64());

    // 复用标记内容正确（下次换版本/换文件时必须失效）
    let marker = toolchain::read_ready(&runner, &ib.dir)
        .await
        .unwrap()
        .expect("就绪标记必须存在");
    assert_eq!(marker.sha256, ib.sha256);
    assert_eq!(marker.root, ib.root);
    assert!(marker.file.ends_with(".tar.zst"));
}

/// 解压出来的目录必须真能用：`make help` 与 `make info`（后者会用到 staging_dir 里的工具链）
async fn assert_ib_usable(runner: &SshRunner, ib: &toolchain::IbRef) {
    let help = runner
        .exec_checked(&format!("cd '{}' && make help 2>&1", ib.root))
        .await
        .expect("解压出来的 IB 应该能 make help");
    assert!(
        help.stdout.contains("Available Commands"),
        "make help 输出异常：{}",
        help.stdout
    );
    let info = runner
        .exec_checked(&format!("cd '{}' && make info 2>&1", ib.root))
        .await
        .expect("make info 应当可用");
    assert!(
        info.stdout.contains("carambola2"),
        "make info 应列出 carambola2，实际：{}",
        info.stdout
    );
}

#[tokio::test]
async fn cold_download_reports_mb_percent_then_second_call_reuses() {
    let (cfg, runner) = skip_if_no_builder!();
    let http = Http::new(&cfg.iwrt_download_base);
    // 删掉本组合缓存，强制走"真下载"路径 —— 成功标准 5 要看的就是这条
    let dir = format!(
        "{}/{}",
        cfg.ib_cache_dir,
        toolchain::ib_key(Source::Immortalwrt, "25.12.2", "ath79", "generic")
    );
    runner.rm_rf(&dir, &cfg.workdir).await.unwrap();

    let first = CollectProgress::default();
    let t0 = Instant::now();
    let ib = toolchain::prepare(Source::Immortalwrt, &cfg, &http, &runner, "25.12.2", "ath79", "generic", &first)
        .await
        .expect("25.12.2 工具链准备应当成功");
    assert!(!ib.reused, "刚删掉缓存，这次必须是真下载");
    assert_ib_usable(&runner, &ib).await;

    let events = first.progress_events();
    assert!(
        !events.is_empty(),
        "首次下载没有任何进度事件（SSE 会一片空白）"
    );
    let mut last = 0u64;
    for (done, total, rate, what) in &events {
        assert!(*done >= last, "进度倒退 {last} -> {done}");
        last = *done;
        assert_eq!(what, "下载 ImageBuilder");
        assert!(*rate < 200 * 1024 * 1024, "速率异常：{rate}");
        if let Some(t) = total {
            assert!(*t > 1_000_000, "content-length 不合理：{t}");
        }
    }
    let last_ev = events.last().unwrap();
    let total = last_ev.1.expect("官方有 content-length，进度就该带总长");
    assert_eq!(last, total, "末条进度应等于总长，否则前端进度条会停在 99%");
    println!(
        "冷启动：{} 用时 {:.0}s，进度事件 {} 条（{} / {}，平均 {}/s）",
        ib.key,
        t0.elapsed().as_secs_f64(),
        events.len(),
        human_bytes(last),
        human_bytes(total),
        human_bytes(last_ev.2),
    );
    let lines = first.texts();
    assert!(
        lines.iter().any(|l| l.contains("校验通过")),
        "要说明 sha256 过了：{lines:?}"
    );

    // 同组合第二次：命中缓存
    let second = CollectProgress::default();
    let t1 = Instant::now();
    let ib2 = toolchain::prepare(Source::Immortalwrt, &cfg, &http, &runner, "25.12.2", "ath79", "generic", &second)
        .await
        .unwrap();
    assert!(ib2.reused && ib2.root == ib.root);
    assert!(
        t1.elapsed() < Duration::from_secs(10),
        "复用耗时 {:?}",
        t1.elapsed()
    );
    assert!(
        second.progress_events().is_empty(),
        "复用路径不该再发下载进度"
    );
    assert!(
        second.joined().contains("复用 ib/25.12.2-ath79-generic"),
        "日志要写明复用了哪个组合：{}",
        second.joined()
    );
    println!("第二次 reused=true 耗时 {:.2}s", t1.elapsed().as_secs_f64());
}

#[tokio::test]
async fn wrong_sha_deletes_the_partial_file() {
    let (cfg, runner) = skip_if_no_builder!();
    let http = Http::new(&cfg.iwrt_download_base);
    let dir = "/opt/wrtbuilder/test/tc-sha";
    let rel = "releases/24.10.7/targets/ath79/generic/sha256sums";
    let url = http.url(rel);
    let tar = format!("{dir}/probe.bin");
    runner.mkdir_p(dir).await.unwrap();
    let progress = CollectProgress::default();

    // 故意给一个错的期望值：必须报 ShaMismatch，而且不能把文件留下
    let err = toolchain::download(&runner, dir, &tar, &url, &"0".repeat(64), None, &progress)
        .await
        .expect_err("sha256 不符必须报错");
    assert!(
        matches!(err, ToolError::ShaMismatch { .. }),
        "错误类型应是 ShaMismatch，实际：{err:?}"
    );
    assert!(
        err.to_string().contains("坏包已删除"),
        "文案要说明已清理：{err}"
    );
    assert!(
        !runner.remote_exists(&format!("{tar}.part")).await.unwrap(),
        "半成品 .part 没删"
    );
    assert!(
        !runner.remote_exists(&tar).await.unwrap(),
        "坏包不能留在缓存里"
    );
    println!("  sha 不符 → {err}");

    // 期望值给对：同一条路径要能成功，证明不是"永远失败"
    let real_sha = http.text(rel).await.unwrap();
    let digest = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(real_sha.as_bytes());
        h.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    toolchain::download(&runner, dir, &tar, &url, &digest, None, &progress)
        .await
        .expect("正确 sha256 下应当成功");
    assert!(runner.remote_exists(&tar).await.unwrap());
    runner.rm_rf(dir, "/opt/wrtbuilder").await.unwrap();
}

#[tokio::test]
async fn missing_version_reports_the_official_url() {
    let (cfg, runner) = skip_if_no_builder!();
    let http = Http::new(&cfg.iwrt_download_base);
    let progress = CollectProgress::default();
    let err = toolchain::prepare(
        Source::Immortalwrt,
        &cfg, &http, &runner, "99.99.9", "ath79", "generic", &progress,
    )
    .await
    .expect_err("不存在的版本必须报错");
    let text = err.to_string();
    assert!(
        text.contains("99.99.9") && text.contains("sha256sums"),
        "报错要带上被 404 的官方 URL，否则用户无从判断：{text}"
    );
    assert!(
        progress.joined().contains("校验清单"),
        "应先说明在读校验清单：{}",
        progress.joined()
    );
    println!("  不存在的版本 → {text}");
}

#[tokio::test]
async fn completeness_probe_reports_missing_paths() {
    let (_cfg, runner) = skip_if_no_builder!();
    // 引号与循环拼在一起的探测命令，最容易在转义上出问题，单独钉一下
    assert!(!toolchain::root_ok(&runner, "/opt/wrtbuilder")
        .await
        .unwrap());
    let missing = toolchain::missing_paths(&runner, "/opt/wrtbuilder")
        .await
        .unwrap();
    // 五项全缺：四个固定路径 + build_dir 里预置的 libc/kernel（glob 那一项）
    assert_eq!(missing.len(), 5, "{missing:?}");
    for want in ["Makefile", "scripts", "staging_dir", "target", "build_dir/*/linux-*"] {
        assert!(missing.iter().any(|m| m.starts_with(want)), "{want} 没报出来：{missing:?}");
    }
}

#[tokio::test]
async fn warn_level_used_when_cache_points_at_another_package() {
    let (cfg, runner) = skip_if_no_builder!();
    let http = Http::new(&cfg.iwrt_download_base);
    let progress = CollectProgress::default();
    // 先正常准备一次，再把标记里的 sha256 改成别的值，模拟"官方换了包"
    let ib = toolchain::prepare(
        Source::Immortalwrt,
        &cfg, &http, &runner, "24.10.7", "ath79", "generic", &progress,
    )
    .await
    .unwrap();
    let marker_path = format!("{}/.wrt-ib", ib.dir);
    let bad = runner
        .exec_checked(&format!(
            "sed 's/^sha256=.*/sha256={}/' {}",
            "f".repeat(64),
            shquote(&marker_path)
        ))
        .await
        .unwrap();
    runner.write_text(&marker_path, &bad.stdout).await.unwrap();

    let again = CollectProgress::default();
    let t = Instant::now();
    let ib2 = toolchain::prepare(Source::Immortalwrt,
&cfg, &http, &runner, "24.10.7", "ath79", "generic", &again)
        .await
        .unwrap();
    assert!(!ib2.reused, "标记里的 sha256 被改过，必须当作缓存失效重下");
    assert!(
        again.has_level(Level::Warn),
        "要说明为什么不能复用：{}",
        again.joined()
    );
    assert!(
        again.joined().contains("不能复用"),
        "文案：{}",
        again.joined()
    );
    println!("  标记不匹配 → 重下（{:.0}s）", t.elapsed().as_secs_f64());
}

fn shquote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
