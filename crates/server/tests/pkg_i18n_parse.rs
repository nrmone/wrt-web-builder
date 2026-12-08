//! 包名中文显示：TSV 解析 + 4/5 步回退的集成测试（plans/feat-pkg-i18n-cn-display.md §Verification）。
//!
//! 用真实上游数据裁剪出的 fixtures（`crates/server/fixtures/*.sample.tsv`）跑完整管线：
//! 解析 → 建索引 → 逐条验证回退规则。这些用例必须能对上上游 `tools/check.py --self-test`。

use wrt_web_builder::i18n::parse::{parse_alias_tsv, parse_packages_tsv, PkgI18nTables, ResolveRule};

const PACKAGES_TSV: &str = include_str!("../fixtures/packages.sample.tsv");
const ALIAS_TSV: &str = include_str!("../fixtures/alias.sample.tsv");

fn tables() -> PkgI18nTables {
    let rep = parse_packages_tsv(PACKAGES_TSV.as_bytes()).expect("packages.sample.tsv 解析失败");
    assert_eq!(rep.skipped, 0, "fixtures 不该有坏行");
    let alias = parse_alias_tsv(ALIAS_TSV.as_bytes()).expect("alias.sample.tsv 解析失败");
    PkgI18nTables::build(rep.rows, alias)
}

#[test]
fn fixtures_parse_into_expected_rows() {
    let rep = parse_packages_tsv(PACKAGES_TSV.as_bytes()).unwrap();
    assert_eq!(rep.rows.len(), 5, "fixtures 主表应有 5 行");
    assert_eq!(rep.skipped, 0);
    // 大小写原文必须保留（第 1 步精确匹配与第 5 步兜底都依赖它）
    assert!(rep.rows.iter().any(|r| r.pkg == "luci-app-LingTiGameAcc"));
    let alias = parse_alias_tsv(ALIAS_TSV.as_bytes()).unwrap();
    assert_eq!(alias.len(), 2);
}

#[test]
fn rule1_exact_match() {
    let t = tables();
    let (row, rule) = t.resolve("luci-app-ttyd").expect("luci-app-ttyd 应在主表");
    assert_eq!(row.zh, "ttyd 网页终端");
    assert_eq!(rule, ResolveRule::Exact);
}

#[test]
fn rule2_i18n_strip_to_app() {
    let t = tables();
    // luci-i18n-ttyd-zh-cn → 剥出 ttyd → 改试 luci-app-ttyd（在主表）
    let (row, rule) = t.resolve("luci-i18n-ttyd-zh-cn").expect("i18n 剥离应命中 luci-app-ttyd");
    assert_eq!(row.zh, "ttyd 网页终端");
    assert_eq!(rule, ResolveRule::I18nStrip);
}

#[test]
fn rule3_alias_to_main_table() {
    let t = tables();
    // Tailscale → alias → luci-app-tailscale-community（在主表）
    let (row, rule) = t.resolve("Tailscale").expect("alias Tailscale 应命中");
    assert_eq!(row.zh, "Tailscale（社区版）");
    assert_eq!(rule, ResolveRule::Alias);
}

#[test]
fn rule3_alias_target_missing_returns_none() {
    let t = tables();
    // luci-i18n-base-zh-cn → 剥离 base → alias base → luci-base **不在主表** → 空（不能瞎猜）
    assert!(
        t.resolve("luci-i18n-base-zh-cn").is_none(),
        "alias 目标不在主表必须返回空，而不是显示一个猜的中文名"
    );
}

#[test]
fn rule5_case_insensitive_fallback() {
    let t = tables();
    // 库里存的是小写（normalize 转过），上游主表是混合大小写 → 第 5 步大小写不敏感命中
    let (row, rule) = t
        .resolve("luci-app-lingtigameacc")
        .expect("第 5 步应把小写名字映射回 luci-app-LingTiGameAcc");
    assert_eq!(row.zh, "灵缇加速器");
    assert_eq!(rule, ResolveRule::CaseInsensitive);
    // 同一名字的大写原文走第 1 步精确匹配
    let (row2, rule2) = t.resolve("luci-app-LingTiGameAcc").unwrap();
    assert_eq!(row2.zh, "灵缇加速器");
    assert_eq!(rule2, ResolveRule::Exact);
}

#[test]
fn unknown_pkg_returns_none() {
    let t = tables();
    assert!(t.resolve("definitely-not-a-real-package").is_none());
    assert!(t.resolve("").is_none());
}
