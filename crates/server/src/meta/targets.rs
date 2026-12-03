//! target / subtarget 目录解析。
//!
//! `releases/<版本>/targets/` 下每个目录是一个 target，再下一层是 subtarget，实测 24.10.7 有 39 个 target。

use rusqlite::{params, Connection};

use super::dirindex::dir_names;
use crate::config::Source;

/// 解析 targets 目录 → target 名列表（去重、排序，保证前端顺序稳定）
pub fn parse_targets(index_html: &str) -> Vec<String> {
    let mut v: Vec<String> = dir_names(index_html);
    v.sort();
    v.dedup();
    v
}

/// 解析某个 target 目录 → subtarget 名列表
pub fn parse_subtargets(index_html: &str) -> Vec<String> {
    parse_targets(index_html)
}

/// 把一份 (target, subtarget) 列表写进 `meta_targets`，整版重建。
///
/// `arch_packages` / `profile_count` 从已入库的 `meta_devices` 派生，**不要写 NULL**：
/// `meta_targets.arch_packages` 是包搜索定位索引的唯一入口（`MetaService::arch_for`），
/// 而本函数会先 `DELETE` 整版。之前重插 NULL，就把抓 profiles.json 时写回的 arch 一并抹掉了；
/// profiles 有缓存不会重抓，于是 `/api/packages/search` 永久报“没有 arch 信息”
/// （25.12.2/ath79/generic 实测踩过：meta_devices 里 364 个机型都是 mips_24kc，那行却是 NULL）。
/// `meta_devices` 不受本次删除影响、且本来就是 arch 的出处，从它派生既不会再丢，
/// 也能把已经坏掉的历史行在下一次刷新时自动救回来。
pub fn store_subtargets(
    conn: &Connection,
    source: Source,
    version: &str,
    pairs: &[(String, String)],
    ts: i64,
) -> Result<usize, rusqlite::Error> {
    // 只重建**该源**的这份列表：删全版会把另一个源的 targets 一起抹掉
    conn.execute(
        "DELETE FROM meta_targets WHERE source = ?1 AND version = ?2",
        params![source.slug(), version],
    )?;
    for (target, subtarget) in pairs {
        conn.execute(
            "INSERT OR REPLACE INTO meta_targets(source,version,target,subtarget,arch_packages,profile_count,fetched_at)
             SELECT ?1, ?2, ?3, ?4,
                    (SELECT NULLIF(MAX(d.arch_packages), '') FROM meta_devices d
                      WHERE d.source = ?1 AND d.version = ?2 AND d.target = ?3 AND d.subtarget = ?4),
                    (SELECT NULLIF(COUNT(*), 0) FROM meta_devices d
                      WHERE d.source = ?1 AND d.version = ?2 AND d.target = ?3 AND d.subtarget = ?4),
                    ?5",
            params![source.slug(), version, target, subtarget, ts],
        )?;
    }
    Ok(pairs.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    const ATH79: &str = r#"<html>
      <a href="../">..</a>
      <a href="generic/">generic</a>/
      <a href="mikrotik/">mikrotik</a>/
      <a href="nand/">nand</a>/
      <a href="tiny/">tiny</a>/
    </html>"#;

    const TARGETS: &str = r#"<html>
      <a href="../">..</a>
      <a href="ath79/">ath79</a>/ <a href="armsr/">armsr</a>/ <a href="ramips/">ramips</a>/
      <a href="x86/">x86</a>/ <a href="qualcommax/">qualcommax</a>/
      <a href="openwrt.css">css 文件不该被当成 target</a>
    </html>"#;

    #[test]
    fn parses_subtargets_in_stable_order() {
        assert_eq!(parse_subtargets(ATH79), vec!["generic", "mikrotik", "nand", "tiny"]);
    }

    #[test]
    fn ignores_files_and_parent() {
        let t = parse_targets(TARGETS);
        assert_eq!(t, vec!["armsr", "ath79", "qualcommax", "ramips", "x86"]);
        assert!(!t.iter().any(|x| x.contains(".css")));
    }
}
