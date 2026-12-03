//! `meta_targets` 刷新不能把 arch / 机型数擦掉。
//!
//! 起因（2026-11-25 实测）：`refresh_targets` 先 `DELETE` 整版再插 NULL，
//! 于是抓 profiles.json 时写回的 `arch_packages` 被抹掉；而 profiles 有缓存不会重抓，
//! `/api/packages/search` 就永久报"25.12.2 的 ath79/generic 没有 arch 信息"，
//! 前端"加可选包"整条路走不下去（`meta_devices` 里 364 个机型明明都是 mips_24kc）。

use rusqlite::params;

use wrt_web_builder::config::Source;
use wrt_web_builder::db::{self, now_ts};
use wrt_web_builder::meta::targets::store_subtargets;

const VER: &str = "25.12.2";

type Row = (String, Option<String>, Option<i64>);

async fn rows(db: &db::Db) -> Vec<Row> {
    let c = db.lock().await;
    let mut stmt = c
        .prepare(
            "SELECT subtarget, arch_packages, profile_count FROM meta_targets
             WHERE version = ?1 ORDER BY subtarget",
        )
        .unwrap();
    stmt.query_map(params![VER], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .filter_map(Result::ok)
        .collect()
}

fn ath79_pairs() -> Vec<(String, String)> {
    vec![
        ("ath79".to_string(), "generic".to_string()),
        ("ath79".to_string(), "tiny".to_string()),
    ]
}

fn pick(rows: &[Row], subtarget: &str) -> Row {
    rows.iter()
        .find(|(s, ..)| s == subtarget)
        .unwrap_or_else(|| panic!("没有 {subtarget} 这行，实际：{rows:?}"))
        .clone()
}

#[tokio::test]
async fn refresh_derives_arch_from_loaded_devices() {
    let db = db::open_memory().expect("内存库");
    let ts = now_ts();
    {
        let c = db.lock().await;
        for key in ["8dev_carambola2", "openwrt_one"] {
            c.execute(
                "INSERT INTO meta_devices(version,target,subtarget,profile_key,arch_packages,fetched_at)
                 VALUES(?1,'ath79','generic',?2,'mips_24kc',?3)",
                params![VER, key, ts],
            )
            .unwrap();
        }
    }

    store_subtargets(&*db.lock().await, Source::Immortalwrt, VER, &ath79_pairs(), ts).expect("写入失败");

    let got = rows(&db).await;
    assert_eq!(
        pick(&got, "generic"),
        ("generic".to_string(), Some("mips_24kc".to_string()), Some(2)),
        "已抓机型的子目标，arch/机型数要从 meta_devices 带上，不能是 NULL"
    );
    assert_eq!(
        pick(&got, "tiny"),
        ("tiny".to_string(), None, None),
        "没抓机型的子目标不能编出 arch，也不能显示 0 机型（0 会被前端当成“已加载但没有机型”）"
    );
}

#[tokio::test]
async fn second_refresh_does_not_wipe_arch() {
    let db = db::open_memory().expect("内存库");
    let ts = now_ts();
    {
        let c = db.lock().await;
        c.execute(
            "INSERT INTO meta_devices(version,target,subtarget,profile_key,arch_packages,fetched_at)
             VALUES(?1,'ath79','generic','8dev_carambola2','mips_24kc',?2)",
            params![VER, ts],
        )
        .unwrap();
    }

    store_subtargets(&*db.lock().await, Source::Immortalwrt, VER, &ath79_pairs(), ts).expect("第一次写入失败");
    // 真实触发路径：用户在前端点"刷新 target 列表"。原实现在这里把 arch 抹回 NULL。
    store_subtargets(&*db.lock().await, Source::Immortalwrt, VER, &ath79_pairs(), ts + 3600).expect("第二次写入失败");

    let got = rows(&db).await;
    assert_eq!(
        pick(&got, "generic").1.as_deref(),
        Some("mips_24kc"),
        "这就是原 bug 的复现点：第二次刷新后 arch 变回 NULL，包搜索随即 404"
    );
    assert_eq!(pick(&got, "generic").2, Some(1));
    assert_eq!(pick(&got, "generic").0, "generic");
}

#[tokio::test]
async fn refresh_only_touches_its_own_version() {
    let db = db::open_memory().expect("内存库");
    let ts = now_ts();
    {
        let c = db.lock().await;
        c.execute(
            "INSERT INTO meta_targets(version,target,subtarget,arch_packages,profile_count,fetched_at)
             VALUES('24.10.7','ath79','generic','mips_24kc',360,?1)",
            params![ts],
        )
        .unwrap();
    }

    store_subtargets(&*db.lock().await, Source::Immortalwrt, VER, &ath79_pairs(), ts).expect("写入失败");

    let other = {
        let c = db.lock().await;
        c.query_row(
            "SELECT arch_packages, profile_count FROM meta_targets WHERE version='24.10.7'",
            [],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(
        other,
        (Some("mips_24kc".to_string()), Some(360)),
        "刷 25.12.2 不能顺手把 24.10.7 的行也清了"
    );
}

/// 同一版本号在两个源**各自有一份**（24.10.7 两边都有，实测 target 数还不同：
/// OpenWrt ath79 有 372 个机型、ImmortalWrt 360 个）。
/// 刷一个源的列表绝不能删掉另一源同版本的行 —— 删掉的直接后果是另一页的
/// 包搜索找不到 arch（`arch_for` 读的就是这行），报"没有 arch 信息"。
#[tokio::test]
async fn refresh_only_touches_its_own_source() {
    let db = db::open_memory().expect("内存库");
    let ts = now_ts();
    {
        let c = db.lock().await;
        c.execute(
            "INSERT INTO meta_targets(source,version,target,subtarget,arch_packages,profile_count,fetched_at)
             VALUES('openwrt',?1,'ath79','generic','mips_24kc',372,?2)",
            params![VER, ts],
        )
        .unwrap();
    }

    store_subtargets(&*db.lock().await, Source::Immortalwrt, VER, &ath79_pairs(), ts).expect("写入失败");

    let owrt = {
        let c = db.lock().await;
        c.query_row(
            "SELECT arch_packages, profile_count FROM meta_targets WHERE source='openwrt' AND version=?1",
            params![VER],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(owrt, (Some("mips_24kc".to_string()), Some(372)), "另一源同版本的行被删了/被改写了");

    let mine: i64 = {
        let c = db.lock().await;
        c.query_row(
            "SELECT COUNT(*) FROM meta_targets WHERE source='immortalwrt' AND version=?1",
            params![VER],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(mine, 2, "本源的两行该写进去");
}
