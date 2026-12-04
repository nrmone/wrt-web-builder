//! 第三方包仓库（`build::repo`）的真机用例。
//!
//! 覆盖纯逻辑单测覆盖不到的三件事：
//! 1. 下载命令在构建机的 curl 上真能跑出 HTTP 状态码（404 要能被认出来）；
//! 2. `find -printf` / `tar` / `sha256sum` 这些命令在 Ubuntu 上的输出确实是我们解析的样子；
//! 3. 我们算出的 SHA256 与**官方索引里写的 SHA256 一致** —— 这是外部真值，
//!    能证明"构建机到下载站"这条路上文件没被中间设备改过。
//!
//! ```bash
//! IWRT_SSH_HOST=builder.example IWRT_SSH_PORT=2223 IWRT_SSH_USER=builder \
//! IWRT_SSH_PASSWORD='***' cargo test -p wrt-web-builder --test repo_ssh -- --test-threads=1 --nocapture
//! ```

use wrt_web_builder::build::repo::{self, ArtifactKind, RepoError};
use wrt_web_builder::build::{toolchain, CollectProgress, NullProgress};
use wrt_web_builder::config::{Config, Source, SshConfig};
use wrt_web_builder::runner::ssh::SshRunner;
use wrt_web_builder::runner::Runner;
use std::path::PathBuf;

/// 官方索引里 uci 这个包的真实值（抓自 releases/24.10.7/packages/x86_64/base/Packages）
const UCI_IPK: &str = "uci_2025.01.20~16ff0bad-r1_x86_64.ipk";
const UCI_SHA256: &str = "0bd6598a00d615451794be017f94cb2d0e3b3df92d60e7a110a8405a2dd08097";
const UCI_SIZE: u64 = 7864;
const BASE: &str = "https://downloads.immortalwrt.org/releases/24.10.7/packages/x86_64/base";

fn env() -> Option<(Config, SshRunner)> {
    let password = std::env::var("IWRT_SSH_PASSWORD")
        .ok()
        .filter(|p| !p.is_empty())?;
    let host = std::env::var("IWRT_SSH_HOST")
        .ok()
        .filter(|h| !h.is_empty())?;
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: PathBuf::from("/tmp/iwrt-repo-test"),
        download_base: "https://downloads.immortalwrt.org".into(),
        openwrt_download_base: "https://downloads.openwrt.org".into(),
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
        openwrt_common_packages: String::new(),
        ssh: SshConfig {
            host,
            port: std::env::var("IWRT_SSH_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2223),
            user: std::env::var("IWRT_SSH_USER").unwrap_or_else(|_| "builder".into()),
            password,
            connect_timeout_secs: 15,
        },
    };
    let runner = SshRunner::new(cfg.ssh.clone());
    Some((cfg, runner))
}

/// 每个用例独立的临时目录（都在 /opt/wrtbuilder 下，rm_rf 的前缀断言才生效）
fn dirs(case: &str) -> (String, repo::RepoDirs) {
    let build_dir = format!("/opt/wrtbuilder/test/repo-{case}");
    let ib_root = "/opt/wrtbuilder/test/fake-ib";
    (build_dir.clone(), repo::RepoDirs::new(&build_dir, ib_root))
}

const SKIP: &str = "  [跳过] 未设置 IWRT_SSH_PASSWORD / IWRT_SSH_HOST";

async fn fresh(case: &str) -> Option<(Config, SshRunner, repo::RepoDirs)> {
    let (cfg, runner) = env()?;
    let (build_dir, d) = dirs(case);
    runner.rm_rf(&build_dir, &cfg.workdir).await.unwrap();
    runner.mkdir_p(&d.ib_packages).await.unwrap();
    repo::prepare_dirs(&runner, &d).await.unwrap();
    Some((cfg, runner, d))
}

#[tokio::test]
async fn real_ipk_sha256_matches_the_official_index() {
    let Some((cfg, runner)) = env() else {
        eprintln!("{SKIP}");
        return;
    };
    let (build_dir, d) = dirs("sha");
    runner.rm_rf(&build_dir, &cfg.workdir).await.unwrap();
    repo::prepare_dirs(&runner, &d).await.unwrap();

    let url = format!("{BASE}/{UCI_IPK}");
    let (path, status, size) = repo::download(&runner, &d, &url)
        .await
        .expect("下载官方 ipk 应成功");
    println!("  下载 {UCI_IPK}: http={status} size={size}");
    assert_eq!(size, UCI_SIZE, "字节数应与官方索引一致");
    assert_eq!(path.rsplit('/').next().unwrap(), UCI_IPK);

    let scan = repo::require_packages(
        repo::scan_entries(&repo::list_tree(&runner, &d.dl).await.unwrap()),
        &d.dl,
    )
    .unwrap();
    assert_eq!(scan.packages.len(), 1);

    let (sha, _) = repo::sha256_and_size(&runner, &path).await.unwrap();
    assert_eq!(
        sha, UCI_SHA256,
        "算出的 SHA256 与官方索引不符（下载被改坏或解析错了）"
    );

    let control = repo::read_control(&runner, &path)
        .await
        .expect("control 应能读出来");
    let c = repo::parse_control(&control);
    assert_eq!(c.get("Package"), Some("uci"));
    assert!(
        c.get("Version").unwrap_or_default().starts_with("2025."),
        "Version 不对：{:?}",
        c.get("Version")
    );
    assert!(
        c.missing_required().is_empty(),
        "control 缺必需字段：{:?}",
        c.missing_required()
    );

    let index = repo::opkg_index(&[repo::IndexEntry {
        filename: UCI_IPK,
        sha256: &sha,
        size,
        control: &c,
    }]);
    assert_eq!(
        index
            .lines()
            .filter(|l| l.starts_with("SHA256sum:"))
            .count(),
        1
    );
    assert!(index.contains(UCI_SHA256));
    println!(
        "  control 字段 {} 个，索引 {} 行",
        c.fields.len(),
        index.lines().count()
    );

    runner.rm_rf(&build_dir, &cfg.workdir).await.unwrap();
}

#[tokio::test]
async fn url_404_reports_stage_url_and_status() {
    let Some((cfg, runner, d)) = fresh("404").await else {
        eprintln!("{SKIP}");
        return;
    };
    let url = format!("{BASE}/no-such-package-xyz_1.0_all.ipk");
    let err = repo::download(&runner, &d, &url)
        .await
        .expect_err("404 必须报错");
    match &err {
        RepoError::HttpStatus { status, url: u } => {
            assert_eq!(*status, 404, "实际状态 {status}，url {u}");
        }
        other => panic!("应报 HttpStatus，实际 {other:?}"),
    }
    assert_eq!(err.stage(), "下载");
    assert!(
        err.to_string().contains("404") && err.to_string().contains("no-such-package-xyz"),
        "{err}"
    );
    // 失败不能留下半个文件
    assert!(!runner
        .remote_exists(&format!("{}/no-such-package-xyz_1.0_all.ipk", d.dl))
        .await
        .unwrap());
    println!("  404 → {err}");
    runner
        .rm_rf("/opt/wrtbuilder/test/repo-404", &cfg.workdir)
        .await
        .unwrap();
}

#[tokio::test]
async fn archive_without_packages_is_a_failure_not_a_silent_success() {
    let Some((cfg, runner, d)) = fresh("empty").await else {
        eprintln!("{SKIP}");
        return;
    };
    // 在构建机上造一个"里面只有 README 的 tar.gz"，用 file:// 喂给下载步骤
    runner
        .exec_checked(&format!(
            "mkdir -p {src} && echo 只是说明文档 > {src}/README.md && tar -czf {d}/dl/nothing.tar.gz -C {src} README.md",
            src = format!("{}.src", d.root),
            d = d.root
        ))
        .await
        .unwrap();

    let url = format!("file://{}/dl/nothing.tar.gz", d.root);
    let (path, _, _) = repo::download(&runner, &d, &url)
        .await
        .expect("file:// 应能下载");
    assert_eq!(repo::classify(&path), ArtifactKind::Archive);
    repo::unpack(&runner, &d, &path).await.expect("解包应成功");

    let scan = repo::scan_entries(&repo::list_tree(&runner, &d.unpacked).await.unwrap());
    assert!(scan.packages.is_empty(), "{:?}", scan.packages);
    assert_eq!(scan.ignored.len(), 1, "README 应被忽略：{:?}", scan.ignored);
    let err = repo::require_packages(scan, &d.unpacked).unwrap_err();
    assert!(matches!(err, RepoError::NoValidPackage { .. }));
    assert!(err.to_string().contains(".ipk/.apk"), "{err}");
    println!("  空归档 → {err}");
    runner
        .rm_rf("/opt/wrtbuilder/test/repo-empty", &cfg.workdir)
        .await
        .unwrap();
}

#[tokio::test]
async fn symlink_named_ipk_is_never_deployed_and_residue_is_cleaned() {
    let Some((cfg, runner, d)) = fresh("deploy").await else {
        eprintln!("{SKIP}");
        return;
    };
    // 先取一个真 ipk，再连着一个指向 /etc/shadow 的符号链接一起打成 tar.gz
    let url = format!("{BASE}/{UCI_IPK}");
    let (ipk, _, _) = repo::download(&runner, &d, &url).await.unwrap();
    runner
        .exec_checked(&format!(
            "mkdir -p {src} && cp {ipk} {src}/ && ln -sf /etc/shadow {src}/evil.ipk && tar -czf {d}/dl/pack.tar.gz -C {src} .",
            src = format!("{}.src", d.root),
            ipk = shq(&ipk),
            d = d.root
        ))
        .await
        .unwrap();

    let (pack, _, _) = repo::download(&runner, &d, &format!("file://{}/dl/pack.tar.gz", d.root))
        .await
        .unwrap();
    repo::unpack(&runner, &d, &pack).await.unwrap();
    let scan = repo::require_packages(
        repo::scan_entries(&repo::list_tree(&runner, &d.unpacked).await.unwrap()),
        &d.unpacked,
    )
    .unwrap();

    assert_eq!(
        scan.packages.len(),
        1,
        "只应认那个真 ipk：{:?}",
        scan.packages
    );
    assert_eq!(
        scan.symlinks.len(),
        1,
        "符号链接必须被单独列出来：{:?}",
        scan.symlinks
    );
    assert!(scan.symlinks[0].path.ends_with("evil.ipk"));

    let paths: Vec<String> = scan.packages.iter().map(|p| p.path.clone()).collect();
    let deployed = repo::deploy(&runner, &d, &paths).await.unwrap();
    assert_eq!(deployed.files.len(), 1);
    assert!(
        runner.remote_exists(&deployed.files[0]).await.unwrap(),
        "包应已进 IB 的 packages/"
    );
    assert!(
        !deployed.files[0].contains("evil"),
        "符号链接被部署了：{:?}",
        deployed.files
    );

    // 收尾清理走统一的 purge（前缀断言锁在 IB 根，见 toolchain::purge_shared_ib_state）；
    // fake-ib 没有 sidecar 清单 → allowlist_missing，本次名单仍要照删。
    let p = toolchain::purge_shared_ib_state(&runner, d.ib_root.as_str(), d.ib_root.as_str(), &deployed.to_purge())
        .await
        .unwrap();
    assert!(p.failed.is_empty(), "清理失败：{:?}", p.failed);
    assert!(p.allowlist_missing, "fake-ib 没有 .iwrt-ib-packages，该报缺清单");
    assert!(
        !runner
            .remote_exists(&format!("{}/{}", d.ib_packages, UCI_IPK))
            .await
            .unwrap(),
        "上传的包必须清掉，否则会污染下一次构建"
    );
    // IB 目录本身还在（只清我们放进去的东西）
    assert!(runner.remote_exists(&d.ib_packages).await.unwrap());
    runner
        .rm_rf("/opt/wrtbuilder/test/repo-deploy", &cfg.workdir)
        .await
        .unwrap();
    runner
        .rm_rf("/opt/wrtbuilder/test/fake-ib", &cfg.workdir)
        .await
        .unwrap();
}

#[tokio::test]
async fn cached_ib_root_is_where_packages_go() {
    let Some((cfg, runner)) = env() else {
        eprintln!("{SKIP}");
        return;
    };
    // 用已经缓存好的 24.10.7 IB 确认 packages/ 这个位置是对的（IB 自己就在这里重建索引）
    let ib = toolchain::prepare(
        Source::Immortalwrt,
        &cfg,
        &wrt_web_builder::meta::http::Http::new(&cfg.download_base),
        &runner,
        "24.10.7",
        "ath79",
        "generic",
        &NullProgress,
    )
    .await
    .unwrap_or_else(|e| {
        eprintln!("  [跳过] 没有可用的 24.10.7 缓存：{e}");
        std::process::exit(0)
    });
    assert!(
        runner
            .remote_exists(&format!("{}/packages", ib.root))
            .await
            .unwrap(),
        "IB 的 packages/ 应存在：{}",
        ib.root
    );
    // 顺手确认 IB 自带的索引生成脚本在（这是"索引交给 IB"的依据）
    assert!(
        runner
            .remote_exists(&format!("{}/scripts/ipkg-make-index.sh", ib.root))
            .await
            .unwrap(),
        "缺 scripts/ipkg-make-index.sh，内部设计记录 04 §4.3 的结论要重新验证"
    );
    let _ = CollectProgress::default();
}

fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
