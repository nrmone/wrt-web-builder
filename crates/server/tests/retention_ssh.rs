//! 构建机 `ib/` 缓存的 LRU 淘汰（task-2.8 契约：总量超上限删整个组合目录）。
//!
//! 真连构建机，但**只在自己造的沙箱目录里动手**（`<workdir>/test-ib-retention`）：
//! 直接在 `/opt/wrtbuilder/ib` 上做"删到 4 GB"会把真缓存删掉，下一次构建就得重下 100 MB，
//! 而这里要验的是"命令本身对不对、LRU 选得对不对、越界会不会被挡住"，沙箱足够。
//!
//! ```bash
//! IWRT_SSH_HOST=builder.example IWRT_SSH_PORT=2223 \
//! IWRT_SSH_USER=builder IWRT_SSH_PASSWORD='***' \
//!   cargo test --test retention_ssh -- --nocapture --test-threads=1
//! ```

use wrt_web_builder::build::retention;
use wrt_web_builder::config::{Config, SshConfig};
use wrt_web_builder::runner::ssh::SshRunner;
use wrt_web_builder::runner::Runner;

const MB: u64 = 1024 * 1024;

fn env() -> Option<(Config, SshRunner)> {
    let password = std::env::var("IWRT_SSH_PASSWORD").ok().filter(|p| !p.is_empty())?;
    let host = std::env::var("IWRT_SSH_HOST").ok().filter(|h| !h.is_empty())?;
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: std::env::temp_dir().join("iwrt-retention-ssh"),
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
            port: std::env::var("IWRT_SSH_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(2223),
            user: std::env::var("IWRT_SSH_USER").unwrap_or_else(|_| "builder".into()),
            password,
            connect_timeout_secs: 20,
        },
    };
    let runner = SshRunner::new(cfg.ssh.clone());
    Some((cfg, runner))
}

/// 造一个假组合：`blob` 若干 MB + `.iwrt-ib` 标记（mtime 就是 LRU 的排序键）。
async fn fake_combo(runner: &SshRunner, sandbox: &str, name: &str, mega: u64, days_ago: u64) {
    let dir = format!("{sandbox}/{name}");
    let cmd = format!(
        "mkdir -p {d} && dd if=/dev/zero of={d}/blob bs=1M count={m} status=none && touch {d}/.iwrt-ib && touch -d '{g} days ago' {d}/.iwrt-ib",
        d = wrt_web_builder::spec::sh_quote(&dir),
        m = mega,
        g = days_ago
    );
    runner.exec_checked(&cmd).await.expect("造假组合失败");
}

#[tokio::test]
async fn ib_cache_evicts_whole_combo_least_recently_used_first() {
    let Some((cfg, runner)) = env() else {
        eprintln!("跳过 retention_ssh（没设 IWRT_SSH_PASSWORD）");
        return;
    };
    let sandbox = format!("{}/test-ib-retention", cfg.workdir);
    runner.exec_checked(&format!("rm -rf {sandbox} && mkdir -p {sandbox}")).await.unwrap();

    fake_combo(&runner, &sandbox, "24.10.7-ath79-generic", 2, 3).await;
    fake_combo(&runner, &sandbox, "25.12.2-ath79-generic", 2, 2).await;
    fake_combo(&runner, &sandbox, "snapshots-armvirt-64", 2, 0).await;

    let (total, entries) = retention::ib_usage(&runner, &sandbox).await.unwrap();
    println!("沙箱用量 {}，条目 {} 个", wrt_web_builder::runner::human_bytes(total), entries.len());
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert!(total >= 6 * MB, "三个 2 MB 组合至少 6 MB，实际 {total}");
    // 排序键必须是"标记文件的 mtime"，不是"目录创建时间"（三个目录是同一秒建的）
    let mut by_age: Vec<&str> = entries.iter().map(|e| e.path.rsplit('/').next().unwrap()).collect();
    by_age.sort();
    assert_eq!(
        by_age,
        vec!["24.10.7-ath79-generic", "25.12.2-ath79-generic", "snapshots-armvirt-64"],
        "{entries:?}"
    );
    let oldest = entries.iter().find(|e| e.path.ends_with("24.10.7-ath79-generic")).expect("找不到最老的那个");
    let newest = entries.iter().find(|e| e.path.ends_with("snapshots-armvirt-64")).expect("找不到最新的");
    assert!(oldest.last_used < newest.last_used, "3 天前的标记应该比刚刚的旧：{oldest:?} vs {newest:?}");

    // 上限 = 两个较新组合之和 → 只该删最老的那个
    let limit = total - oldest.bytes;
    let (deleted, freed) = retention::evict_ib(&runner, &sandbox, limit).await.unwrap();
    println!("淘汰：{:?}（释放 {}）", deleted, wrt_web_builder::runner::human_bytes(freed));
    assert_eq!(deleted.len(), 1, "只删一个就该回到限内：{deleted:?}");
    assert!(deleted[0].ends_with("24.10.7-ath79-generic"), "该删最没用的：{deleted:?}");
    assert!(freed >= 2 * MB, "{freed}");
    assert!(!runner.remote_exists(&deleted[0]).await.unwrap(), "整个组合目录要一起消失");
    assert!(runner.remote_exists(&format!("{sandbox}/snapshots-armvirt-64")).await.unwrap(), "刚用过的不该动");

    // 上限 0 → 全删（宁可下次重下，也别让磁盘写满：写满的现象是 make 随机失败）
    let (all, _) = retention::evict_ib(&runner, &sandbox, 0).await.unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    let (total2, entries2) = retention::ib_usage(&runner, &sandbox).await.unwrap();
    assert_eq!(total2, 0, "沙箱该空了：{entries2:?}");

    // rm_rf 的前缀断言：给了沙箱前缀就不许删沙箱外的东西（真实 ib/ 缓存必须活着）
    let escaped = runner.rm_rf(&cfg.ib_cache_dir, &sandbox).await;
    assert!(escaped.is_err(), "越界删除必须被拒：{escaped:?}");
    let still = runner.exec(&format!("ls -d {}/24.10.7-ath79-generic 2>&1", cfg.ib_cache_dir)).await.unwrap();
    assert_eq!(still.code, 0, "真实 ib/ 缓存被动到了：{}", still.stdout);

    runner.exec_checked(&format!("rm -rf {sandbox}")).await.unwrap();
    println!("沙箱已清理，真实 ib/ 缓存完好");
}

/// 空目录 / 只有散文件的 ib/ 不该让探针炸掉，也不该删散文件。
#[tokio::test]
async fn stray_files_and_empty_dir_are_left_alone() {
    let Some((cfg, runner)) = env() else {
        eprintln!("跳过");
        return;
    };
    let sandbox = format!("{}/test-ib-retention2", cfg.workdir);
    runner.exec_checked(&format!("rm -rf {sandbox} && mkdir -p {sandbox} && dd if=/dev/zero of={sandbox}/stray.tar.zst bs=1M count=1 status=none", sandbox = sandbox)).await.unwrap();

    let (total, entries) = retention::ib_usage(&runner, &sandbox).await.unwrap();
    assert_eq!(entries.len(), 0, "散着的文件不算组合：{entries:?}");
    assert_eq!(total, 0, "{total}");
    let (deleted, _) = retention::evict_ib(&runner, &sandbox, 1).await.unwrap();
    assert!(deleted.is_empty(), "{deleted:?}");
    let out = runner.exec(&format!("ls {sandbox}")).await.unwrap();
    assert!(out.stdout.contains("stray.tar.zst"), "别人的文件不该动：{}", out.stdout);
    runner.exec_checked(&format!("rm -rf {sandbox}")).await.unwrap();
}

/// 被 SIGKILL 打断的构建会在构建机上永久留下 `builds/<id>`（收尾不会跑），
/// 每次构建收尾要顺手把这种目录扫掉 —— 但活构建（queued/running）的目录绝不能碰。
#[tokio::test]
async fn sweeps_remote_build_dirs_left_by_dead_processes() {
    let Some((cfg, runner)) = env() else {
        eprintln!("未设置 IWRT_SSH_* ，跳过");
        return;
    };
    // 沙箱 workdir：rm_rf 的前缀断言用的是同一个值，所以只会在沙箱里动手
    let sb = format!("{}/test-builds-sweep", cfg.workdir);
    runner.exec_checked(&format!("rm -rf {sb} && mkdir -p {sb}/builds")).await.unwrap();

    let db = wrt_web_builder::db::open_memory().unwrap();
    let now = wrt_web_builder::db::now_ts();
    {
        let g = db.lock().await;
        // id 是写死的测试串，直接拼进 SQL；这里不想为了 params! 把 rusqlite 变成 dev-dependency
        for (id, status) in [("zz-live-queued", "queued"), ("zz-live-running", "running")] {
            g.execute(
                &format!("INSERT INTO builds (id, created_at, status, spec_json) VALUES ('{id}', {now}, '{status}', '{{}}')"),
                [],
            )
            .unwrap();
        }
    }
    // 造三个目录：两个对应活构建、一个是死掉进程留下的（库里根本没有这条）
    for name in ["zz-live-queued", "zz-live-running", "zz-dead-overkill"] {
        runner.exec_checked(&format!("mkdir -p {sb}/builds/{name} && touch {sb}/builds/{name}/junk")).await.unwrap();
    }

    let removed = retention::sweep_stale_remote_builds(&db, &runner, &sb, "zz-current").await;
    assert_eq!(removed, vec!["zz-dead-overkill".to_string()], "只该删已经没有活构建的那个：{removed:?}");
    let left = runner.exec(&format!("ls {sb}/builds")).await.unwrap().stdout;
    assert!(left.contains("zz-live-queued") && left.contains("zz-live-running"), "活构建的目录被误删了：{left}");
    assert!(!left.contains("zz-dead-overkill"), "残留目录没删掉：{left}");

    // 本次构建自己的目录也不该被这里删（常规收尾负责它），确认 current 被排除
    runner.exec_checked(&format!("mkdir -p {sb}/builds/zz-current")).await.unwrap();
    let again = retention::sweep_stale_remote_builds(&db, &runner, &sb, "zz-current").await;
    assert!(again.is_empty(), "第二次跑不该再删东西：{again:?}");

    runner.exec_checked(&format!("rm -rf {sb}")).await.ok();
}
