//! 本地产物保留策略（task-2.8 契约：超出保留个数的删文件、留记录与日志）。
//!
//! 不需要构建机 —— 这一层只碰 `data/builds/` 与 SQLite。构建机侧的 ib/ LRU 在 `retention_ssh.rs`。

use std::path::{Path, PathBuf};

use wrt_web_builder::build::{artifact, retention};
use wrt_web_builder::config::{Config, SshConfig};
use wrt_web_builder::db;

fn cfg(data: &Path, keep: usize) -> Config {
    Config {
        listen: "127.0.0.1:0".into(),
        data_dir: data.to_path_buf(),
        download_base: "https://downloads.immortalwrt.org".into(),
        openwrt_download_base: "https://downloads.openwrt.org".into(),
        auto_refresh: false,
        refresh_interval_hours: 6,
        snapshots_ttl_hours: 24,
        keep_build_artifacts: keep,
        ib_max_gb: 20,
        repo_cache_max_gb: 2,
        builder_mode: wrt_web_builder::config::BuilderMode::Ssh,
        workdir: "/opt/wrtbuilder".into(),
        ib_cache_dir: "/opt/wrtbuilder/ib".into(),
        build_jobs: None,
        iwrt_common_packages: String::new(),
        openwrt_common_packages: String::new(),
        ssh: SshConfig {
            host: "127.0.0.1".into(),
            port: 2223,
            user: "builder".into(),
            password: String::new(),
            connect_timeout_secs: 5,
        },
    }
}

/// 造一条"构建成功且有产物"的记录：库里一行 + 本地目录里 2 个文件 + 一行日志。
async fn seed(db: &db::Db, cfg: &Config, id: &str, created_at: i64) {
    let dir = artifact::local_dir(cfg, id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}-sysupgrade.bin")), vec![7u8; 4096]).unwrap();
    std::fs::write(dir.join(format!("{id}.manifest")), b"base-files - 1\n").unwrap();
    let g = db.lock().await;
    g.execute(
        "INSERT INTO builds (id, created_at, started_at, finished_at, status, version, target, subtarget, profile_key, spec_json, queue_pos, artifacts_kept, summary)
         VALUES (?1,?2,?2,?2,'succeeded','24.10.7','ath79','generic','8dev_carambola2','{}',?3,1,'{}')",
        rusqlite::params![id, created_at, created_at],
    )
    .unwrap();
    g.execute(
        "INSERT INTO artifacts (build_id,name,kind,filesystem,size,sha256,path,present) VALUES (?1,?2,'sysupgrade','squashfs',4096,'aa',?3,1)",
        rusqlite::params![id, format!("{id}-sysupgrade.bin"), format!("{}/out", dir.display())],
    )
    .unwrap();
    g.execute(
        "INSERT INTO build_events (build_id,seq,ts,level,stage,line) VALUES (?1,1,?2,'info','产物','这是历史日志')",
        rusqlite::params![id, created_at],
    )
    .unwrap();
}

async fn kept(db: &db::Db, id: &str) -> bool {
    db.lock()
        .await
        .query_row("SELECT artifacts_kept FROM builds WHERE id=?1", rusqlite::params![id], |r| r.get::<_, i64>(0))
        .unwrap()
        != 0
}

async fn event_count(db: &db::Db, id: &str) -> i64 {
    db.lock()
        .await
        .query_row("SELECT COUNT(*) FROM build_events WHERE build_id=?1", rusqlite::params![id], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn keeps_newest_artifacts_and_holds_the_records() {
    let base = std::env::temp_dir().join(format!("iwrt-retention-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let c = cfg(&base, 2);
    let d = db::open_memory().unwrap();

    for i in 1..=4 {
        seed(&d, &c, &format!("b{i}"), 1_700_000_000 + i).await;
    }
    let r = retention::prune_local(&c, &d, 2).await.unwrap();
    // 留 b4、b3（新的在前），删 b2、b1
    assert_eq!(r.deleted, vec!["b2".to_string(), "b1".to_string()], "{r:?}");
    // 释放量 = 两个被删目录删前的大小（固件 4096 + manifest 15 字节）×2
    assert_eq!(r.freed, 2 * (4096 + 15), "按删前目录大小算：{r:?}");
    assert!(r.failed.is_empty(), "{r:?}");

    for id in ["b1", "b2"] {
        assert!(!artifact::local_dir(&c, id).exists(), "{id} 的产物目录应已删除");
        assert!(!kept(&d, id).await, "{id} 应标成 artifacts_kept=0");
        // 关键：记录与日志都还在
        assert_eq!(event_count(&d, id).await, 1, "{id} 的日志被一起删了");
        let n: i64 = d.lock().await.query_row("SELECT COUNT(*) FROM builds WHERE id=?1", rusqlite::params![id], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "{id} 的构建记录被删了");
        let a: i64 = d.lock().await.query_row("SELECT COUNT(*) FROM artifacts WHERE build_id=?1", rusqlite::params![id], |r| r.get(0)).unwrap();
        assert_eq!(a, 1, "{id} 的产物记录（含 sha256）应保留");
    }
    for id in ["b3", "b4"] {
        assert!(artifact::local_dir(&c, id).exists(), "{id} 应保留");
        assert!(kept(&d, id).await, "{id} 应保持 artifacts_kept=1");
    }

    // 再跑一次不该有事（幂等：已经标 0 的不会被再次统计/再报"删了几个"）
    let again = retention::prune_local(&c, &d, 2).await.unwrap();
    assert!(again.deleted.is_empty(), "第二次跑不该重复删：{again:?}");

    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn keep_zero_prunes_all_and_keep_large_prunes_none() {
    let base = std::env::temp_dir().join(format!("iwrt-retention-0-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let c = cfg(&base, 0);
    let d = db::open_memory().unwrap();
    for i in 1..=3 {
        seed(&d, &c, &format!("z{i}"), 1_700_000_000 + i).await;
    }
    // keep=0 是"一个都不留"（有人就想只留日志），不是"全部保留"
    let r = retention::prune_local(&c, &d, 0).await.unwrap();
    assert_eq!(r.deleted.len(), 3, "{r:?}");

    let r2 = retention::prune_local(&c, &d, 10).await.unwrap();
    assert!(r2.deleted.is_empty(), "{r2:?}");
    std::fs::remove_dir_all(&base).unwrap();
}

/// 没产出固件的构建（失败、或被判定不可下载）**不占保留名额**。
/// 否则跑挂五次就把五次成功构建的固件全清了。
#[tokio::test]
async fn failed_builds_do_not_consume_slots() {
    let base = std::env::temp_dir().join(format!("iwrt-retention-f-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let c = cfg(&base, 1);
    let d = db::open_memory().unwrap();
    seed(&d, &c, "ok-old", 1_700_000_001).await;
    seed(&d, &c, "ok-new", 1_700_000_002).await;
    // 最新的一条其实是失败的：库里 present=0
    {
        let g = d.lock().await;
        g.execute(
            "INSERT INTO builds (id, created_at, status, spec_json, artifacts_kept) VALUES ('failed-newest',?1,'failed','{}',1)",
            rusqlite::params![1_700_000_003],
        )
        .unwrap();
        g.execute(
            "INSERT INTO artifacts (build_id,name,kind,filesystem,size,sha256,path,present) VALUES ('failed-newest','x.bin','other','',0,'','/x',0)",
            [],
        )
        .unwrap();
    }
    let r = retention::prune_local(&c, &d, 1).await.unwrap();
    assert_eq!(r.deleted, vec!["ok-old".to_string()], "只该删最老的那个成功构建：{r:?}");
    assert!(kept(&d, "failed-newest").await, "失败构建压根没产物，不必动");
    std::fs::remove_dir_all(&base).unwrap();
}

/// 目录已经被手工删掉（或压根没落盘）时，只补标记，不算失败。
#[tokio::test]
async fn missing_directory_is_marked_not_failed() {
    let base = std::env::temp_dir().join(format!("iwrt-retention-m-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let c = cfg(&base, 0);
    let d = db::open_memory().unwrap();
    seed(&d, &c, "gone", 1_700_000_001).await;
    std::fs::remove_dir_all(artifact::local_dir(&c, "gone")).unwrap();
    let r = retention::prune_local(&c, &d, 0).await.unwrap();
    assert_eq!(r.deleted, vec!["gone".to_string()], "{r:?}");
    assert!(r.failed.is_empty() && r.freed == 0, "{r:?}");
    assert!(!kept(&d, "gone").await);
    let p: PathBuf = artifact::local_dir(&c, "gone");
    assert!(!p.exists());
    std::fs::remove_dir_all(&base).unwrap();
}

/// 造一条指定**源**的成功构建记录（`seed()` 不写 source，走的是库默认值 immortalwrt）。
async fn seed_src(db: &db::Db, cfg: &Config, id: &str, source: &str, created_at: i64) {
    let dir = artifact::local_dir(cfg, id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}-sysupgrade.bin")), vec![7u8; 4096]).unwrap();
    let g = db.lock().await;
    g.execute(
        "INSERT INTO builds (id, source, created_at, started_at, finished_at, status, version, target, subtarget, profile_key, spec_json, queue_pos, artifacts_kept, summary)
         VALUES (?1,?2,?3,?3,?3,'succeeded','24.10.7','ath79','generic','8dev_carambola2','{}',?3,1,'{}')",
        rusqlite::params![id, source, created_at],
    )
    .unwrap();
    g.execute(
        "INSERT INTO artifacts (build_id,name,kind,filesystem,size,sha256,path,present) VALUES (?1,?2,'sysupgrade','squashfs',4096,'aa',?3,1)",
        rusqlite::params![id, format!("{id}-sysupgrade.bin"), format!("{}/out", dir.display())],
    )
    .unwrap();
}

/// **保留名额按源各算一份**：在 OpenWrt 页连着构建 N 次，不能把 ImmortalWrt 页的产物删光。
///
/// 这条是事故回归：两源合着数的时候，用户在 ImmortalWrt 页只会看到
/// 一堆"产物已清理"，而他在 OpenWrt 页的操作看起来完全正常 —— 最难往
/// "是保留策略干的"上想。所以这里不只断言数量，还断言**另一源的目录还在**。
#[tokio::test]
async fn keep_quota_is_per_source() {
    let base = std::env::temp_dir().join(format!("iwrt-retention-src-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let c = cfg(&base, 1);
    let d = db::open_memory().unwrap();

    // ImmortalWrt 两条、OpenWrt 三条，keep=1 → 每源各留最新一个
    seed_src(&d, &c, "iw-old", "immortalwrt", 1_700_000_001).await;
    seed_src(&d, &c, "iw-new", "immortalwrt", 1_700_000_002).await;
    seed_src(&d, &c, "ow-old", "openwrt", 1_700_000_003).await;
    seed_src(&d, &c, "ow-mid", "openwrt", 1_700_000_004).await;
    seed_src(&d, &c, "ow-new", "openwrt", 1_700_000_005).await;

    let r = retention::prune_local(&c, &d, 1).await.unwrap();
    // 被删的是两源各自较老的那些，与"全库 newest-1"的结果不同
    let mut deleted = r.deleted.clone();
    deleted.sort();
    assert_eq!(deleted, vec!["iw-old", "ow-mid", "ow-old"], "{r:?}");
    assert!(r.failed.is_empty(), "{r:?}");

    // 每源最新的产物目录都还在（这就是事故的那一半：另一页的固件被误删）
    for id in ["iw-new", "ow-new"] {
        assert!(artifact::local_dir(&c, id).exists(), "{id} 的产物被误删了");
        assert!(kept(&d, id).await, "{id} 应保持 artifacts_kept=1");
    }
    // 记录与日志一律不动（保留策略只删文件）
    for id in ["iw-old", "ow-old", "ow-mid"] {
        let n: i64 = d.lock().await.query_row("SELECT COUNT(*) FROM builds WHERE id=?1", rusqlite::params![id], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "{id} 的构建记录不该被删");
        assert!(!kept(&d, id).await, "{id} 应标成 artifacts_kept=0");
    }
    std::fs::remove_dir_all(&base).unwrap();
}
