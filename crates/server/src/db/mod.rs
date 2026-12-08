use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use tokio::sync::Mutex;

use crate::error::ApiError;

/// 全局唯一连接 + tokio Mutex。
///
/// 单用户场景写入量极小，不值得引入连接池或 sqlx；`rusqlite::Connection` 是 `Send` 但不是 `Sync`，
/// 所以包在 `tokio::sync::Mutex` 里正好（跨 await 持有锁也安全）。
pub type Db = Arc<Mutex<Connection>>;

const MIGRATION_001: &str = include_str!("migrations/001_init.sql");
const MIGRATION_002: &str = include_str!("migrations/002_build_summary.sql");
const MIGRATION_003: &str = include_str!("migrations/003_build_secret_flags.sql");
const MIGRATION_004: &str = include_str!("migrations/004_artifact_origin.sql");
const MIGRATION_005: &str = include_str!("migrations/005_artifact_note.sql");
const MIGRATION_006: &str = include_str!("migrations/006_settings.sql");
const MIGRATION_007: &str = include_str!("migrations/007_source.sql");
const MIGRATION_008: &str = include_str!("migrations/008_common_packages.sql");
const MIGRATION_009: &str = include_str!("migrations/009_scope_packages.sql");
const MIGRATION_010: &str = include_str!("migrations/010_pkg_i18n.sql");
/// 当前 schema 版本；以后加迁移就追加常量 + 一条 `if current < N` 分支。
/// 注意分支要**逐级**跑（不能一次跳到最新版），否则从 v1 升上来会漏掉中间的 ALTER。
///
/// 8 = 008 常用包两列；9 = 009 包索引加 scope（feed / target / kmods）；
/// 10 = 010 包名中文显示（pkg_i18n 三张表，只增表不动旧表）。
const SCHEMA_VERSION: i32 = 10;

pub async fn open_shared(path: &Path) -> Result<Db, ApiError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(path)
        .map_err(|e| ApiError::internal(format!("打开数据库失败 {}：{e}", path.display())))?;
    init_conn(&conn)?;
    migrate(&conn)?;
    Ok(Arc::new(Mutex::new(conn)))
}

/// 给测试用的内存库
pub fn open_memory() -> Result<Db, ApiError> {
    let conn = Connection::open_in_memory().map_err(|e| ApiError::internal(format!("内存库打开失败：{e}")))?;
    init_conn(&conn)?;
    migrate(&conn)?;
    Ok(Arc::new(Mutex::new(conn)))
}

fn init_conn(conn: &Connection) -> Result<(), ApiError> {
    // WAL：崩溃后不丢已提交数据，读写不互相阻塞
    conn.pragma_update(None, "journal_mode", "WAL").ok();
    conn.pragma_update(None, "synchronous", "NORMAL").ok();
    conn.pragma_update(None, "foreign_keys", "ON").ok();
    // 万一将来真出现并发写，等 5 秒而不是立刻报 SQLITE_BUSY
    conn.busy_timeout(std::time::Duration::from_millis(5000))
        .map_err(|e| ApiError::internal(format!("设置 busy_timeout 失败：{e}")))?;
    Ok(())
}

fn migrate(conn: &Connection) -> Result<(), ApiError> {
    let current: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);

    if current > SCHEMA_VERSION {
        // 库比程序新（例如回滚了二进制）：不动它，只报清楚，避免把新列当不存在写坏数据
        return Err(ApiError::internal(format!(
            "数据库 schema 版本 {current} 比本程序（{SCHEMA_VERSION}）还新，请升级程序后再启动"
        )));
    }
    for (target, name, sql) in [
        (1, "001_init.sql", MIGRATION_001),
        (2, "002_build_summary.sql", MIGRATION_002),
        (3, "003_build_secret_flags.sql", MIGRATION_003),
        (4, "004_artifact_origin.sql", MIGRATION_004),
        (5, "005_artifact_note.sql", MIGRATION_005),
        (6, "006_settings.sql", MIGRATION_006),
        (7, "007_source.sql", MIGRATION_007),
        (8, "008_common_packages.sql", MIGRATION_008),
        (9, "009_scope_packages.sql", MIGRATION_009),
        (10, "010_pkg_i18n.sql", MIGRATION_010),
    ] {
        if current < target {
            conn.execute_batch("BEGIN;")
                .and_then(|_| conn.execute_batch(sql))
                .map_err(|e| ApiError::internal(format!("执行迁移 {name} 失败：{e}")))?;
            conn.execute_batch("COMMIT;").ok();
            conn.pragma_update(None, "user_version", target)
                .map_err(|e| ApiError::internal(format!("写入 schema 版本失败：{e}")))?;
            tracing::info!(file = name, version = target, "已应用迁移");
        }
    }
    Ok(())
}

/// Unix 秒时间戳（SQLite 里所有时间字段统一用它，前端自己格式化）
pub fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn migrate_creates_all_tables_and_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap(); // 第二次必须静默通过

        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap();
        let tables: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect();

        for want in [
            "artifacts",
            "build_events",
            "builds",
            "meta_devices",
            "meta_packages",
            "meta_status",
            "meta_targets",
            "meta_versions",
            "pkg_i18n",
            "pkg_i18n_alias",
            "pkg_i18n_meta",
            "recipes",
            "settings",
            "thirdparty_packages",
        ] {
            assert!(tables.iter().any(|t| t == want), "缺少表 {want}，实际：{tables:?}");
        }
    }

    #[test]
    fn old_database_upgrades_to_settings_table() {
        // 模拟一个停在 v5 的旧库：只跑 001..005，settings 表不存在。
        // 升级必须逐级补上 006 与 007，且不报「库比程序新」。
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        for sql in [MIGRATION_001, MIGRATION_002, MIGRATION_003, MIGRATION_004, MIGRATION_005] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        assert!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='settings'", [], |r| r.get::<_, i64>(0)).unwrap() == 0);
        migrate(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0)).unwrap(), SCHEMA_VERSION);
        assert!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='settings'", [], |r| r.get::<_, i64>(0)).unwrap() == 1);
        // 007 也在这一轮里跑过了：meta 表带上了 source
        let sql: String = conn
            .query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='meta_versions'", [], |r| r.get(0))
            .unwrap();
        assert!(sql.contains("source"), "006→007 必须逐级跑完：{sql}");
    }

    #[test]
    fn recipes_name_is_unique_per_source() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        migrate(&conn).unwrap();
        let t = now_ts();
        let ins = |source: &str, name: &str| {
            conn.execute(
                "INSERT INTO recipes(id,source,name,note,spec_json,version,target,subtarget,profile_key,secret_flags,created_at,updated_at)
                 VALUES(?1,?2,?3,'','{}','24.10.7','ath79','generic','p','{}',?4,?4)",
                rusqlite::params![format!("id-{source}-{name}"), source, name, t],
            )
        };
        assert!(ins("immortalwrt", "ath79 常用").is_ok());
        assert!(ins("immortalwrt", "ath79 常用").is_err(), "同源同名必须被 UNIQUE 挡住");
        // 两个页面各存一条「ath79 常用」是正常用法，不该撞 recipe_name_conflict
        assert!(ins("openwrt", "ath79 常用").is_ok(), "跨源同名必须共存");
    }

    /// 007 迁移的钉子：在**已经停在 v6 的库**上升级，老行必须原样在、且一律标成 immortalwrt；
    /// 升级后同一版本号可以在两个源并存（这正是双源要解决的问题）。
    /// 只在内存库里现建一版是不够的 —— 那等于测"新库"，测不到"老库带着数据升上来"。
    #[test]
    fn v6_database_upgrades_to_source_columns_without_losing_rows() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        // 手建一个 v6 库：001..006 逐个跑（跳过 007），并塞进 ImmortalWrt 的真实形状数据
        for sql in [
            MIGRATION_001, MIGRATION_002, MIGRATION_003, MIGRATION_004, MIGRATION_005, MIGRATION_006,
        ] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
        let t = now_ts();
        conn.execute(
            "INSERT INTO meta_versions(channel,display,version_number,series,base_url,fetched_at)
             VALUES('release','24.10.7（24.10 系列最新）','24.10.7','24.10','https://downloads.immortalwrt.org/releases/24.10.7',?1)",
            params![t],
        ).unwrap();
        conn.execute(
            "INSERT INTO meta_targets(version,target,subtarget,arch_packages,profile_count,fetched_at)
             VALUES('24.10.7','ath79','generic','mips_24kc',360,?1)",
            params![t],
        ).unwrap();
        conn.execute(
            "INSERT INTO meta_devices(version,target,subtarget,profile_key,model,image_prefix,arch_packages,fetched_at)
             VALUES('24.10.7','ath79','generic','8dev_carambola2','8dev Carambola2','immortalwrt-24.10.7-ath79-generic','mips_24kc',?1)",
            params![t],
        ).unwrap();
        conn.execute(
            "INSERT INTO meta_packages(version,arch,feed,name,version_str)
             VALUES('24.10.7','mips_24kc','packages','curl','8.23.0-r1')",
                params![],
            )
            .unwrap();
        conn.execute(
            "INSERT INTO meta_status(version,kind,data,updated_at) VALUES('24.10.7','targets','{\"count\":94}',?1)",
            params![t],
        ).unwrap();
        conn.execute(
            "INSERT INTO recipes(id,name,spec_json,version,target,subtarget,profile_key,created_at,updated_at)
             VALUES('r1','ath79 常用','{}','24.10.7','ath79','generic','8dev_carambola2',?1,?1)",
            params![t],
        ).unwrap();
        conn.execute(
            "INSERT INTO builds(id,created_at,status,spec_json,ib_key) VALUES('b1',?1,'succeeded','{}','24.10.7-ath79-generic')",
            params![t],
        ).unwrap();
        // 老库的硬约束：同名配方、同版本号跨源都进不来（升级后要放开）
        assert!(conn
            .execute(
                "INSERT INTO meta_versions(channel,display,version_number,base_url,fetched_at) VALUES('release','x','24.10.7','u',?1)",
                params![t]
            )
            .is_err());

        migrate(&conn).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0)).unwrap(),
            SCHEMA_VERSION
        );

        // 行数不变、老行全部标成 immortalwrt
        for table in ["meta_versions", "meta_targets", "meta_devices", "meta_packages", "meta_status", "recipes", "builds"] {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "{table} 的数据在升级后必须原样还在");
            let iwrt: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table} WHERE source='immortalwrt'"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(iwrt, 1, "{table} 的老数据必须标成 immortalwrt（升级前只有这一个源）");
        }
        // 关键列没在"建新表 + 拷数据"里丢
        let prefix: String = conn
            .query_row("SELECT image_prefix FROM meta_devices WHERE source='immortalwrt'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(prefix, "immortalwrt-24.10.7-ath79-generic");
        let name: String = conn
            .query_row("SELECT name FROM recipes WHERE source='immortalwrt'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "ath79 常用");
        let ib_key: String = conn
            .query_row("SELECT ib_key FROM builds WHERE source='immortalwrt'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ib_key, "24.10.7-ath79-generic", "builds.source 是新加的列，ib_key 不能被顺手改写");

        // 升级后：同版本号可以在两个源并存（不放开这条，OpenWrt 页一抓就主键冲突）
        conn.execute(
            // 必须显式带 source：列默认值是 'immortalwrt'，不写就等于再插一条 ImmortalWrt 的同号版本
            "INSERT INTO meta_versions(source,channel,display,version_number,base_url,fetched_at)
             VALUES('openwrt','release','24.10.7（24.10 系列最新）','24.10.7','https://downloads.openwrt.org/releases/24.10.7',?1)",
            params![t],
        )
        .expect("同版本号跨源必须能共存");
        // 跨源同名配方也要能存
        conn.execute(
            "INSERT INTO recipes(id,source,name,spec_json,version,target,subtarget,profile_key,created_at,updated_at)
             VALUES('r2','openwrt','ath79 常用','{}','24.10.7','ath79','generic','8dev_carambola2',?1,?1)",
            params![t],
        )
        .expect("跨源同名配方必须能共存");
        // 索引跟着重建了（按源查历史走的是 idx_builds_source）
        let idx: i64 = conn
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN ('idx_devices_scope','idx_recipes_source','idx_builds_source')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(idx, 3, "007 重建的索引必须都在");
    }

    /// 五张 meta 表的主键**第一列**必须是 source：只要主键不带源，
    /// 两个源的同名版本/机型就会互相覆盖（页面看起来都在，数据却是串源的）。
    #[test]
    fn meta_tables_pk_leads_with_source() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        migrate(&conn).unwrap();
        for table in ["meta_versions", "meta_targets", "meta_devices", "meta_packages", "meta_status"] {
            let sql: String = conn
                .query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name=?1", params![table], |r| r.get(0))
                .unwrap();
            assert!(sql.contains("source"), "{table} 的建表语句里没有 source 列：{sql}");
        }
        // meta_versions 的 UNIQUE 也要带源（它不是 INTEGER PRIMARY KEY 表）
        let v: String = conn
            .query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='meta_versions'", [], |r| r.get(0))
            .unwrap();
        assert!(v.contains("UNIQUE (source, version_number)") || v.replace(' ', "").contains("UNIQUE(source,version_number)"), "meta_versions 的 UNIQUE 必须带源：{v}");
    }

    /// 008 的三态落点：两列必须允许 NULL。NULL = 从没设过（取 `.env`），`''` = 明确清空。
    /// 写成 `NOT NULL DEFAULT ''` 的话这两个状态就压成一个，现象是
    /// 「在设置页清空了清单，构建页的常用包区还是 .env 里那 58 个」，且没有任何地方能分辨。
    #[test]
    fn common_package_columns_are_nullable() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        migrate(&conn).unwrap();
        for col in ["iwrt_common_packages", "openwrt_common_packages"] {
            let sql: String = conn
                .query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='settings'", [], |r| r.get(0))
                .unwrap();
            assert!(sql.contains(col), "settings 缺列 {col}：{sql}");
        }
        // 只带 id 的一行：两列都必须是 NULL，而不是 ''（'' 会被当成"用户清空过"）
        conn.execute("INSERT INTO settings(id,builder_mode,updated_at) VALUES(1,'local',?1)", params![now_ts()]).unwrap();
        for col in ["iwrt_common_packages", "openwrt_common_packages"] {
            let v: Option<String> = conn
                .query_row(&format!("SELECT {col} FROM settings WHERE id=1"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(v, None, "{col} 新行必须是 NULL（从没设过），不是空串");
        }
        // '' 必须存得进去（= 明确清空）
        conn.execute("UPDATE settings SET iwrt_common_packages='' WHERE id=1", []).unwrap();
        let v: Option<String> = conn
            .query_row("SELECT iwrt_common_packages FROM settings WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v.as_deref(), Some(""), "空串是有效值，不能被折叠成 NULL");
    }

    /// 009 的两条钉子：① 旧 feed 行搬成 scope='feed'、target/subtarget 为 ''；
    /// ② 主键带 subtarget —— ramips 的 mt7620 与 mt7621 **同为 mipsel_24kc**，
    /// 不带 subtarget 就会后抓的覆盖先抓的（现象：先选 mt7620 再选 mt7621，
    /// mt7620 的 kmod 全报「不存在」，重抓一次又好了）。
    #[test]
    fn v8_database_upgrades_package_scope() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        for sql in [MIGRATION_001, MIGRATION_002, MIGRATION_003, MIGRATION_004, MIGRATION_005, MIGRATION_006, MIGRATION_007, MIGRATION_008] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 8).unwrap();
        conn.execute(
            "INSERT INTO meta_packages(source,version,arch,feed,name,version_str) VALUES('immortalwrt','25.12.2','mips_24kc','packages','curl','8.23.0-r1')",
            [],
        )
        .unwrap();

        migrate(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0)).unwrap(), SCHEMA_VERSION);

        let row: (String, String, String, String) = conn
            .query_row(
                "SELECT scope, feed, target, subtarget FROM meta_packages WHERE name='curl'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, ("feed".to_string(), "packages".to_string(), String::new(), String::new()), "旧 feed 行必须原样搬成 scope='feed'：{row:?}");

        let pk_sql: String = conn
            .query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='meta_packages'", [], |r| r.get(0))
            .unwrap();
        for col in ["scope", "target", "subtarget"] {
            assert!(pk_sql.contains(col), "meta_packages 主键缺列 {col}：{pk_sql}");
        }
        // 同 arch、同版本、同 scope、同名字，只换 subtarget：必须能共存
        for sub in ["mt7620", "mt7621"] {
            conn.execute(
                "INSERT INTO meta_packages(source,version,arch,target,subtarget,scope,feed,name,version_str)
                 VALUES('immortalwrt','snapshots','mipsel_24kc','ramips',?1,'kmods','','kmod-mt76','1-r1')",
                params![sub],
            )
            .unwrap_or_else(|e| panic!("主键必须带 subtarget，{sub} 插不进：{e}"));
        }
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM meta_packages WHERE scope='kmods'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2, "mt7620 与 mt7621 的 kmods 索引必须互不覆盖");

        // 建新表的路子必须在失败时也不留下 _new 残表（正常路径跑完就该没有）
        let leftover: i64 = conn
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%_new'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leftover, 0, "升级后不该残留 *_new 表/索引");
    }

    /// 010 的钉子：在**已经停在 v9 且带数据**的库上升级，旧表数据原样在，
    /// 三张新表建出来且是空的（第一次抓取前界面回英文，不能读出半截数据）。
    /// 只在内存库里现建一版新库测不到「老库带着数据升上来」这条。
    #[test]
    fn v9_database_upgrades_pkg_i18n_without_losing_rows() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        for sql in [
            MIGRATION_001, MIGRATION_002, MIGRATION_003, MIGRATION_004, MIGRATION_005, MIGRATION_006, MIGRATION_007,
            MIGRATION_008, MIGRATION_009,
        ] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 9).unwrap();
        let t = now_ts();
        conn.execute(
            "INSERT INTO meta_packages(source,version,arch,feed,name,version_str) VALUES('immortalwrt','25.12.2','mips_24kc','packages','curl','8.23.0-r1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO recipes(id,source,name,spec_json,version,target,subtarget,profile_key,secret_flags,created_at,updated_at)
             VALUES('r1','immortalwrt','ath79 常用','{}','25.12.2','ath79','generic','p','{}',?1,?1)",
            params![t],
        )
        .unwrap();

        migrate(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0)).unwrap(), SCHEMA_VERSION);

        // 旧数据一行没丢
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM meta_packages", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "meta_packages 的数据必须原样还在");
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM recipes", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "recipes 的数据必须原样还在");

        // 三张新表都在，且都是空的（meta 表连默认行都没有：状态读取要能区分「从没抓过」）
        for table in ["pkg_i18n", "pkg_i18n_alias", "pkg_i18n_meta"] {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap_or_else(|e| panic!("{table} 必须建得出来：{e}"));
            assert_eq!(n, 0, "{table} 升级后必须是空表");
        }
    }
}
