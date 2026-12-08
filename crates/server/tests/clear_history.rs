//! 「清除历史」的按源隔离契约。
//!
//! 要钉死三件事：
//! 1. 清 A 源**只**清 A 源：B 源的记录、产物文件、工具链缓存一条都不动；
//! 2. 清完不留孤儿：A 源的 `builds` / `build_events` / `artifacts` 三张表都清空
//!    （表之间没有外键约束，漏删哪张都会留下指向不存在构建的脏行）；
//! 3. 闸门只看本页：A 源有 queued/running 时不许清，B 源在跑不影响清 A。
//!
//! 用 `BuilderMode::Local` + 临时目录：`rm_rf` 的前缀断言、`du`/`find` 扫描
//! 都跑在真路径上，与部署时的本机模式同一条代码路径。

use std::path::{Path, PathBuf};

use wrt_web_builder::build::{artifact, retention};
use wrt_web_builder::config::{Config, SshConfig, Source};
use wrt_web_builder::db;
use wrt_web_builder::error::Code;
use wrt_web_builder::runner::local::LocalRunner;

/// 临时数据目录下的完整配置。`workdir` / `ib_cache_dir` 都落在临时目录里，
/// 这样 `rm_rf` 的前缀断言能通过，也绝不可能碰到仓库里真的 `data/`。
fn cfg(data: &Path) -> Config {
    let mut c = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: data.to_path_buf(),
        download_base: "https://downloads.immortalwrt.org".into(),
        openwrt_download_base: "https://downloads.openwrt.org".into(),
        auto_refresh: false,
        refresh_interval_hours: 6,
        snapshots_ttl_hours: 24,
        keep_build_artifacts: 10,
        ib_max_gb: 20,
        repo_cache_max_gb: 2,
        builder_mode: wrt_web_builder::config::BuilderMode::Local,
        workdir: String::new(),
        ib_cache_dir: String::new(),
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
    };
    c.derive_paths();
    c
}

fn tmp(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("iwrt-clear-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

/// 造一条构建：库一行 + 本地产物目录（2 个文件）+ 1 行产物 + 2 行日志。
async fn seed(db: &db::Db, c: &Config, id: &str, source: Source, created_at: i64, status: &str) {
    let dir = artifact::local_dir(c, id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}-sysupgrade.bin")), vec![7u8; 4096]).unwrap();
    std::fs::write(dir.join(format!("{id}.manifest")), b"base-files - 1\n").unwrap();
    let g = db.lock().await;
    g.execute(
        "INSERT INTO builds (id, source, created_at, started_at, finished_at, status, version, target, subtarget, profile_key, spec_json, queue_pos, artifacts_kept, summary)
         VALUES (?1,?2,?3,?3,?3,?4,'24.10.7','ath79','generic','8dev_carambola2','{}',?3,1,'{}')",
        rusqlite::params![id, source.slug(), created_at, status],
    )
    .unwrap();
    g.execute(
        "INSERT INTO artifacts (build_id,name,kind,filesystem,size,sha256,path,present) VALUES (?1,?2,'sysupgrade','squashfs',4096,'aa',?3,1)",
        rusqlite::params![id, format!("{id}-sysupgrade.bin"), format!("{}/out", dir.display())],
    )
    .unwrap();
    for seq in 1..=2i64 {
        g.execute(
            "INSERT INTO build_events (build_id,seq,ts,level,stage,line) VALUES (?1,?2,?3,'info','产物','日志一行')",
            rusqlite::params![id, seq, created_at],
        )
        .unwrap();
    }
}

/// 在 ib_cache 下造一个组合目录（里面放点内容，好让 `du` 量出非零字节）。
fn seed_ib(c: &Config, key: &str) {
    let dir = PathBuf::from(&c.ib_cache_dir).join(key);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("payload.bin"), vec![3u8; 8192]).unwrap();
}

/// 在构建机的 `<workdir>/builds/` 下造一个残留构建目录。
fn seed_remote_build(c: &Config, id: &str) {
    let dir = Path::new(&c.workdir).join("builds").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tmp.bin"), vec![1u8; 64]).unwrap();
}

async fn count(db: &db::Db, sql: &str, id: &str) -> i64 {
    let g = db.lock().await;
    g.query_row(sql, rusqlite::params![id], |r| r.get(0)).unwrap()
}

fn dir_exists(c: &Config, id: &str) -> bool {
    artifact::local_dir(c, id).exists()
}

fn remote_exists(c: &Config, id: &str) -> bool {
    Path::new(&c.workdir).join("builds").join(id).exists()
}

fn ib_exists(c: &Config, key: &str) -> bool {
    Path::new(&c.ib_cache_dir).join(key).exists()
}

/// `du -sb` 会把目录项自己的大小也算进去，而这个数跟文件系统有关
/// （tmpfs 上目录项 25 字节，ext4 上是 4096）。所以只断言下界，
/// 再用上界排除"把两个源的组合都算进来了"。
const IB_PAYLOAD: u64 = 8192;
fn assert_one_combo_bytes(got: u64, what: &str) {
    assert!(got >= IB_PAYLOAD, "{what}：至少要算上载荷 {IB_PAYLOAD} 字节，实际 {got}");
    assert!(got < IB_PAYLOAD * 2, "{what}：像是把两个源的组合都算进来了（{got}）");
}

/// 清 ImmortalWrt：它自己的三处全空，OpenWrt 的三处一条不动。
#[tokio::test]
async fn clearing_one_source_leaves_the_other_untouched() {
    let base = tmp("isolation");
    let c = cfg(&base);
    let d = db::open_memory().unwrap();
    let runner = LocalRunner::new();

    seed(&d, &c, "iw-1", Source::Immortalwrt, 1_700_000_001, "succeeded").await;
    seed(&d, &c, "iw-2", Source::Immortalwrt, 1_700_000_002, "failed").await;
    seed(&d, &c, "ow-1", Source::Openwrt, 1_700_000_003, "succeeded").await;

    seed_ib(&c, "immortalwrt-24.10.7-ath79-generic");
    seed_ib(&c, "openwrt-24.10.7-ath79-generic");
    seed_remote_build(&c, "iw-1");
    seed_remote_build(&c, "ow-1");

    // 预览：数字要与磁盘上真实存在的东西对得上
    let p = retention::clear_preview(&c, &d, &runner, Source::Immortalwrt).await.unwrap();
    assert_eq!(p.source, "immortalwrt");
    assert_eq!(p.label, "ImmortalWrt");
    assert_eq!(p.builds, 2, "预览里的记录条数不对：{p:?}");
    assert_eq!(p.artifact_builds, 2, "{p:?}");
    assert_eq!(p.artifact_files, 4, "2 条构建 × 2 个文件：{p:?}");
    assert_eq!(p.artifact_bytes, 2 * (4096 + 15), "{p:?}");
    assert_eq!(p.ib_dirs, 1, "只该认领带 immortalwrt- 前缀的组合：{p:?}");
    assert_one_combo_bytes(p.ib_bytes, "预览里的工具链字节数");
    assert!(!p.blocked, "没有排队/在跑的构建，不该被挡：{p:?}");

    let r = retention::clear_source(&c, &d, &runner, Source::Immortalwrt, true).await.unwrap();
    assert_eq!(r.source, "immortalwrt");
    assert_eq!(r.deleted_builds, 2, "{r:?}");
    assert_eq!(r.deleted_events, 4, "2 条 × 2 行日志：{r:?}");
    assert_eq!(r.deleted_artifact_rows, 2, "{r:?}");
    assert_eq!(r.artifact_dirs, 2, "{r:?}");
    assert_eq!(r.freed_bytes, 2 * (4096 + 15), "{r:?}");
    assert!(r.ib && r.ib_dirs == 1, "{r:?}");
    assert_one_combo_bytes(r.ib_freed_bytes, "释放的工具链字节数");
    assert_eq!(r.remote_build_dirs, vec!["iw-1".to_string()], "{r:?}");
    assert!(r.failed.is_empty(), "有路径没删干净：{r:?}");

    // ImmortalWrt：三处全空，且库里不留孤儿行
    for id in ["iw-1", "iw-2"] {
        assert!(!dir_exists(&c, id), "{id} 的产物目录还在");
        assert!(!remote_exists(&c, id), "{id} 的构建机残留目录还在");
        assert_eq!(count(&d, "SELECT COUNT(*) FROM builds WHERE id=?1", id).await, 0, "{id} 的记录还在");
        assert_eq!(count(&d, "SELECT COUNT(*) FROM build_events WHERE build_id=?1", id).await, 0, "{id} 的日志成了孤儿");
        assert_eq!(count(&d, "SELECT COUNT(*) FROM artifacts WHERE build_id=?1", id).await, 0, "{id} 的产物清单成了孤儿");
    }
    assert!(!ib_exists(&c, "immortalwrt-24.10.7-ath79-generic"), "该源的工具链缓存还在");

    // OpenWrt：三处一条不动
    assert!(dir_exists(&c, "ow-1"), "OpenWrt 的产物目录被误删了");
    assert!(remote_exists(&c, "ow-1"), "OpenWrt 的构建机目录被误删了");
    assert!(ib_exists(&c, "openwrt-24.10.7-ath79-generic"), "OpenWrt 的工具链缓存被误删了");
    assert_eq!(count(&d, "SELECT COUNT(*) FROM builds WHERE id=?1", "ow-1").await, 1, "OpenWrt 的记录被删了");
    assert_eq!(count(&d, "SELECT COUNT(*) FROM build_events WHERE build_id=?1", "ow-1").await, 2, "OpenWrt 的日志被删了");
    assert_eq!(count(&d, "SELECT COUNT(*) FROM artifacts WHERE build_id=?1", "ow-1").await, 1, "OpenWrt 的产物清单被删了");

    // 再清一次不该报错（幂等：没东西可删也是成功）
    let again = retention::clear_source(&c, &d, &runner, Source::Immortalwrt, true).await.unwrap();
    assert_eq!(again.deleted_builds, 0, "{again:?}");
    assert!(again.failed.is_empty(), "{again:?}");

    let _ = std::fs::remove_dir_all(&base);
}

/// 不勾"同时清除工具链缓存"时，缓存一个目录都不动 —— 下次构建不用重下 120 MB。
#[tokio::test]
async fn ib_cache_survives_when_not_requested() {
    let base = tmp("no-ib");
    let c = cfg(&base);
    let d = db::open_memory().unwrap();
    let runner = LocalRunner::new();

    seed(&d, &c, "iw-1", Source::Immortalwrt, 1_700_000_001, "succeeded").await;
    seed_ib(&c, "immortalwrt-24.10.7-ath79-generic");

    let r = retention::clear_source(&c, &d, &runner, Source::Immortalwrt, false).await.unwrap();
    assert!(!r.ib, "{r:?}");
    assert_eq!(r.ib_dirs, 0, "{r:?}");
    assert_eq!(r.ib_freed_bytes, 0, "{r:?}");
    assert!(ib_exists(&c, "immortalwrt-24.10.7-ath79-generic"), "没勾选却把工具链缓存删了");
    assert_eq!(count(&d, "SELECT COUNT(*) FROM builds WHERE id=?1", "iw-1").await, 0, "记录该删还是要删");

    let _ = std::fs::remove_dir_all(&base);
}

/// 闸门只看本页：本源有 queued/running 时回 409 `build_running`；
/// 另一源在跑**不该**挡住清理（它用的是另一批目录，与要删的东西没有交集）。
#[tokio::test]
async fn blocked_only_by_this_sources_own_running_build() {
    let base = tmp("gate");
    let c = cfg(&base);
    let d = db::open_memory().unwrap();
    let runner = LocalRunner::new();

    seed(&d, &c, "ow-run", Source::Openwrt, 1_700_000_001, "running").await;
    seed(&d, &c, "iw-1", Source::Immortalwrt, 1_700_000_002, "succeeded").await;
    seed_ib(&c, "immortalwrt-24.10.7-ath79-generic");

    // 另一源在跑：清 ImmortalWrt 应该放行
    let p = retention::clear_preview(&c, &d, &runner, Source::Immortalwrt).await.unwrap();
    assert!(!p.blocked, "另一源在跑不该挡住本页：{p:?}");
    let r = retention::clear_source(&c, &d, &runner, Source::Immortalwrt, false).await.unwrap();
    assert_eq!(r.deleted_builds, 1, "{r:?}");

    // 本源有在跑的：挡住，且要点名是哪几条。
    // 另造一条已完成的建设好现场 —— 上面那次清理已经把 iw-1 删掉了。
    seed(&d, &c, "iw-keep", Source::Immortalwrt, 1_700_000_009, "succeeded").await;
    seed(&d, &c, "iw-run", Source::Immortalwrt, 1_700_000_003, "running").await;
    seed(&d, &c, "iw-queued", Source::Immortalwrt, 1_700_000_004, "queued").await;
    let p2 = retention::clear_preview(&c, &d, &runner, Source::Immortalwrt).await.unwrap();
    assert!(p2.blocked, "本源有在跑的构建，预览要标 blocked：{p2:?}");
    let mut ids = p2.blocked_builds.clone();
    ids.sort();
    assert_eq!(ids, vec!["iw-queued".to_string(), "iw-run".to_string()], "{p2:?}");

    let err = retention::clear_source(&c, &d, &runner, Source::Immortalwrt, true).await.unwrap_err();
    assert!(matches!(err, wrt_web_builder::error::ApiError::Conflict { code: Code::BuildRunning, .. }), "应是 409 build_running，实际 {err:?}");
    // 被挡住时什么都不该删
    assert!(dir_exists(&c, "iw-keep"), "被挡住却删了产物目录");
    assert_eq!(count(&d, "SELECT COUNT(*) FROM builds WHERE id=?1", "iw-keep").await, 1, "被挡住却删了记录");
    assert!(ib_exists(&c, "immortalwrt-24.10.7-ath79-generic"), "被挡住却删了工具链缓存");

    let _ = std::fs::remove_dir_all(&base);
}

/// 没有源前缀的旧工具链目录谁都不认领：宁可留着占磁盘（LRU 上限照样管），
/// 也不要猜它是谁的然后删错另一源的缓存。
#[tokio::test]
async fn unprefixed_legacy_ib_dirs_are_claimed_by_nobody() {
    let base = tmp("legacy");
    let c = cfg(&base);
    let d = db::open_memory().unwrap();
    let runner = LocalRunner::new();

    seed(&d, &c, "iw-1", Source::Immortalwrt, 1_700_000_001, "succeeded").await;
    seed_ib(&c, "23.05.0-ath79-generic");
    seed_ib(&c, "immortalwrt-24.10.7-ath79-generic");

    let r = retention::clear_source(&c, &d, &runner, Source::Immortalwrt, true).await.unwrap();
    assert_eq!(r.ib_dirs, 1, "只该删带本源前缀的那一个：{r:?}");
    assert!(ib_exists(&c, "23.05.0-ath79-generic"), "没前缀的旧目录被误删了");

    let _ = std::fs::remove_dir_all(&base);
}
