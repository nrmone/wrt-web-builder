//! target / subtarget 目录解析。
//!
//! `releases/<版本>/targets/` 下每个目录是一个 target，再下一层是 subtarget，实测 24.10.7 有 39 个 target。

use super::dirindex::dir_names;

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
