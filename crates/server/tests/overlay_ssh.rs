//! root 口令哈希（`overlay::hash_root_password`）的真机用例。
//!
//! 这条路径上唯一"错了会静默"的地方是明文泄漏：命令行参数在构建机上 `ps` 可见，
//! 所以口令走 0600 临时文件 + `openssl passwd -6 -stdin`，读完立刻删。
//! 这里验三件事：哈希真的是 `$6$`、临时文件真的没留下、哈希能直接嵌进脚本不改义。
//!
//! ```bash
//! IWRT_SSH_HOST=builder.example IWRT_SSH_PORT=2223 IWRT_SSH_USER=builder \
//! IWRT_SSH_PASSWORD='***' cargo test -p wrt-web-builder --test overlay_ssh -- --test-threads=1
//! ```

use wrt_web_builder::build::overlay;
use wrt_web_builder::config::{Config, SshConfig};
use wrt_web_builder::runner::ssh::SshRunner;
use wrt_web_builder::runner::Runner;
use wrt_web_builder::spec::BuildSpec;
use std::path::PathBuf;

fn runner() -> Option<(Config, SshRunner)> {
    let password = std::env::var("IWRT_SSH_PASSWORD")
        .ok()
        .filter(|p| !p.is_empty())?;
    let host = std::env::var("IWRT_SSH_HOST")
        .ok()
        .filter(|h| !h.is_empty())?;
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: PathBuf::from("/tmp/iwrt-overlay-test"),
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

#[tokio::test]
async fn root_password_is_hashed_on_the_builder_and_leaves_no_plaintext() {
    let Some((cfg, runner)) = runner() else {
        eprintln!("  [跳过] 未设置 IWRT_SSH_PASSWORD / IWRT_SSH_HOST");
        return;
    };
    let dir = format!(
        "{}/test/overlay-hash",
        cfg.workdir.trim_end_matches('/')
    );
    // 需求验收里的那类口令：带 $ 和 '
    let plain = "Adm$in'Pw";
    let hash = overlay::hash_root_password(&runner, &dir, plain)
        .await
        .expect("构建机上算哈希应成功");
    println!(
        "  哈希前缀 {}…（长度 {}）",
        &hash[..4.min(hash.len())],
        hash.len()
    );
    assert!(hash.starts_with("$6$"), "应是 sha512-crypt：{hash}");
    assert!(hash.len() > 40, "哈希短得可疑：{}", hash.len());

    // 临时文件必须已经删掉
    let tmp = overlay::pw_tmp_path(&dir);
    assert!(
        !runner.remote_exists(&tmp).await.unwrap(),
        "明文临时文件没删：{tmp}"
    );

    // 同一个口令两次算出的哈希不同（随机盐）——顺带证明我们没在本地缓存/复用
    let hash2 = overlay::hash_root_password(&runner, &dir, plain)
        .await
        .unwrap();
    assert_ne!(
        hash, hash2,
        "sha512-crypt 应带随机盐，两次一样说明哈希来自别处"
    );
    assert_eq!(
        hash2.split('$').count(),
        hash.split('$').count(),
        "形状不一致：{hash} vs {hash2}"
    );

    // 嵌进脚本后不能出现引号问题：脚本里除哈希外不含明文
    let spec = BuildSpec {
        root_password: plain.into(),
        ..Default::default()
    };
    let o = overlay::render(&spec, Some(&hash));
    assert!(!overlay::leaks_root_password(&o.script, &spec));
    assert!(o.script.contains(&format!("root:{hash}")));

    // 配方脱敏这条路径也不该留下明文
    let (clean, flags) = spec.sanitized_for_recipe();
    assert!(
        flags.root_password && !flags.pppoe_password,
        "脱敏标记不对：{flags:?}"
    );
    assert!(clean.root_password.is_empty());

    runner.rm_rf(&dir, &cfg.workdir).await.unwrap();
}
