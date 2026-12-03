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
/// 当前 schema 版本；以后加迁移就追加常量 + 一条 `if current < N` 分支。
/// 注意分支要**逐级**跑（不能一次跳到最新版），否则从 v1 升上来会漏掉中间的 ALTER。
const SCHEMA_VERSION: i32 = 6;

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
            "recipes",
            "settings",
            "thirdparty_packages",
        ] {
            assert!(tables.iter().any(|t| t == want), "缺少表 {want}，实际：{tables:?}");
        }
    }

    #[test]
    fn old_database_upgrades_to_settings_table() {
        // 模拟一个停在 v5 的旧库：user_version 写 5，settings 表不存在。
        // 升级必须只补 006，且不报「库比程序新」。
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        migrate(&conn).unwrap();
        conn.pragma_update(None, "user_version", 5).unwrap();
        conn.execute_batch("DROP TABLE settings;").unwrap();
        assert!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='settings'", [], |r| r.get::<_, i64>(0)).unwrap() == 0);
        migrate(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0)).unwrap(), SCHEMA_VERSION);
        assert!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='settings'", [], |r| r.get::<_, i64>(0)).unwrap() == 1);
    }

    #[test]
    fn recipes_name_is_unique() {
        let conn = Connection::open_in_memory().unwrap();
        init_conn(&conn).unwrap();
        migrate(&conn).unwrap();
        let t = now_ts();
        let ins = |name: &str| {
            conn.execute(
                "INSERT INTO recipes(id,name,note,spec_json,version,target,subtarget,profile_key,secret_flags,created_at,updated_at)
                 VALUES(?1,?2,'','{}','24.10.7','ath79','generic','p','{}',?3,?3)",
                rusqlite::params![format!("id-{name}"), name, t],
            )
        };
        assert!(ins("同一个名字").is_ok());
        assert!(ins("同一个名字").is_err(), "同名配方必须被 UNIQUE 挡住");
    }
}
