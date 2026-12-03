//! 解析回归测试：样本全部来自官方站真实抓取（2026-11-24 抓的），不是手写理想格式。
//!
//! 为什么单独放一个文件：这些 fixture 的价值在于"官方哪天改了格式，这里先红"。
//! 模块内的单测用的是精简样本，改代码时容易顺手把断言改松；真实样本 + 独立文件
//! 让人一眼看出是数据变了还是解析错了。
//!
//! fixture 来源：
//! - `releases-index.html`            `https://downloads.immortalwrt.org/releases/`
//! - `Packages.manifest.sample`       `releases/24.10.7/packages/mips_24kc/packages/Packages.manifest` 前 40 条
//! - `apk-index.sample.json`          `releases/25.12.2/packages/mips_24kc/packages/index.json` 前 12 条
//! - `profiles-ath79-generic.sample.json` `releases/24.10.7/targets/ath79/generic/profiles.json` 取 3 个 profile

use wrt_web_builder::meta::{pkgindex, profiles, versions};

const RELEASES_HTML: &str = include_str!("../fixtures/releases-index.html");
const MANIFEST: &str = include_str!("../fixtures/Packages.manifest.sample");
const APK_INDEX: &[u8] = include_bytes!("../fixtures/apk-index.sample.json");
const PROFILES: &str = include_str!("../fixtures/profiles-ath79-generic.sample.json");

const BASE: &str = "https://downloads.immortalwrt.org";

#[test]
fn fixture_keeps_the_trap_directories() {
    // 断言 fixture 没被"清洗"过：一旦有人重新抓样本却漏掉这些目录，下面的排除断言就失去意义了
    for needle in ["25.12-SNAPSHOT", "24.10-SNAPSHOT", "faillogs-24.10", "packages-25.12"] {
        assert!(RELEASES_HTML.contains(needle), "fixture 缺少数组 {needle}，请重新抓取真实目录页");
    }
}

#[test]
fn real_releases_index_yields_exactly_three() {
    let picked = versions::select_versions(RELEASES_HTML, BASE, 2);
    assert_eq!(picked.len(), 3, "结果必须恰好 3 条：{picked:?}");

    let nums: Vec<&str> = picked.iter().map(|v| v.version_number.as_str()).collect();
    assert!(nums.contains(&"snapshots"), "snapshots 必须在：{nums:?}");

    for v in &picked {
        // snapshots 之外的每一条都必须是 x.y.z，不能混进 -SNAPSHOT / -rc
        if v.version_number != "snapshots" {
            let plain = v.version_number.bytes().all(|c| c.is_ascii_digit() || c == b'.');
            assert!(plain, "版本号里混进了非法字符：{}", v.version_number);
            assert_eq!(v.version_number.split('.').count(), 3);
            assert_eq!(v.channel, "release");
            assert!(v.base_url.starts_with(BASE));
        }
    }
    // 两个正式版必须来自不同系列（否则"最新两系列"就退化成"同一系列的两个补丁"）
    let series: Vec<Option<String>> = picked.iter().map(|v| v.series.clone()).collect();
    let rel: Vec<String> = series.into_iter().flatten().collect();
    assert_eq!(rel.len(), 2, "应有两个正式版系列：{rel:?}");
    assert_ne!(rel[0], rel[1], "两个正式版落在同一系列了：{rel:?}");
}

#[test]
fn real_ipk_manifest_yields_name_and_version() {
    let rows = pkgindex::parse_manifest(MANIFEST);
    assert!(rows.len() >= 30, "样本 40 条，解析出 {}", rows.len());
    for (name, _ver) in &rows {
        assert!(!name.is_empty());
        assert!(!name.contains(' '), "包名里不该有空格：{name}");
    }
    // 抽查一个真实存在的包，防止"解析成功但什么都没拿到"这种假绿
    assert!(rows.iter().any(|(n, _)| n == "curl"), "样本里应有 curl：{rows:?}");
}

#[test]
fn real_apk_index_yields_name_and_version() {
    let rows = pkgindex::parse_index_json(APK_INDEX).expect("apk index 解析失败");
    assert!(!rows.is_empty());
    let mut sorted = rows.clone();
    sorted.sort();
    assert_eq!(rows, sorted, "apk 解析结果应已排序（前端下拉依赖稳定顺序）");
    assert!(rows.iter().all(|(_, v)| !v.is_empty()), "apk 索引每条都该带版本");
}

#[test]
fn real_profiles_flatten_into_rows() {
    let src: profiles::ProfilesFile = serde_json::from_str(PROFILES).expect("profiles.json 解析失败");
    assert_eq!(src.arch_packages, "mips_24kc");
    let rows = profiles::flatten(&src, 1_700_000_000);
    assert!(!rows.is_empty());

    let car = rows.iter().find(|r| r.profile_key == "8dev_carambola2").expect("样本里应有 8dev_carambola2");
    assert_eq!(car.vendor, "8devices");
    assert_eq!(car.arch_packages, "mips_24kc");
    // 搜索用的 blob 必须同时覆盖"机型名"和"厂商"两种查法
    assert!(car.search_blob.contains("carambola2"), "{}", car.search_blob);
    assert!(car.search_blob.contains("8devices"));
    // images 与 default_packages 存的是 JSON 字符串，入库前就该是合法 JSON
    serde_json::from_str::<serde_json::Value>(&car.images).expect("images 不是合法 JSON");
    serde_json::from_str::<Vec<String>>(&car.default_packages).expect("default_packages 不是合法 JSON");
    // 伪 profile（key=default）不该被当成机型入库
    assert!(!rows.iter().any(|r| r.profile_key == "default"));
}

#[test]
fn missing_packages_field_errors_instead_of_empty() {
    // apk index 少 packages 字段 → 明确报错，不能返回空表让前端显示"没有任何可选包"
    let err = pkgindex::parse_index_json(br#"{"version":1,"architecture":"x"}"#).unwrap_err();
    assert!(err.contains("packages"), "错误信息应指向缺失字段：{err}");
}
