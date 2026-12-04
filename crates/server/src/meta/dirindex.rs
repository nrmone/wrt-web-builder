//! 官方下载站的目录索引（dir-index.cgi 生成的 HTML）解析 + 参数安全校验。
//!
//! 不引 regex crate：这里只需要"取 href"和"逐段比数字"，手写扫描更直白，也少一个依赖。

/// 抽出所有 href 值（不解码除 `&amp;` 以外的实体——官方目录名里只会出现这些）
pub fn hrefs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = html[from..].find("href=\"") {
        let start = from + rel + "href=\"".len();
        let Some(end_rel) = html[start..].find('"') else { break };
        let end = start + end_rel;
        let raw = &html[start..end];
        from = end + 1;
        if raw.is_empty() {
            continue;
        }
        out.push(raw.replace("&amp;", "&"));
    }
    out
}

/// 目录条目（只要"子目录"），已去掉结尾斜杠、面包屑、绝对链接、上级目录
pub fn dir_names(html: &str) -> Vec<String> {
    hrefs(html)
        .into_iter()
        .filter(|h| h.ends_with('/'))
        .map(|h| h.trim_end_matches('/').to_string())
        .filter(|h| {
            !h.is_empty()
                && !h.contains("//")
                && !h.contains("://")
                && !h.contains('?')
                && !h.contains('#')
                && !h.starts_with('/')
                && h != ".."
                && h != "."
                && !h.ends_with("/..")
        })
        // 面包屑里会出现父路径（如 `releases/24.10.7` 被拆成两段），只保留最后一段
        .map(|h| h.rsplit('/').next().unwrap_or("").to_string())
        .filter(|h| !h.is_empty())
        .collect()
}

/// 是不是 `x.y.z` 形式的正式版目录名。
/// 这一条规则同时挡掉了 `25.12-SNAPSHOT`、`24.10.7-rc1`、`faillogs-24.10`、`packages-25.12`。
pub fn is_release_dir_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `(major, minor, patch)`，用于比较大小
pub fn release_tuple(name: &str) -> Option<(u32, u32, u32)> {
    if !is_release_dir_name(name) {
        return None;
    }
    let mut it = name.split('.');
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// `24.10.7` → `24.10`（snapshots 没有系列）
/// 取系列（前两段），**保留原文**：`23.05.7` → `23.05`，不是 `23.5`。
/// 把数字重新拼一遍会丢前导零，给用户看“系列 23.5”时完全对不上官网目录名。
pub fn series_of(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    if parts.iter().any(|p| p.is_empty() || !p.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    Some(format!("{}.{}", parts[0], parts[1]))
}

/// 白名单校验：所有会拼进路径/SQL/远端命令的坐标参数都先过这一关。
///
/// 不这样做的后果：`?version=../../../../etc` 这种输入会被拼进 URL 与 SQL，
/// 轻则 404 一堆看不懂的上游错误，重则在远端命令里拼出越界路径。
pub fn is_safe_component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != ".."
        && s != "."
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// 版本标识：`snapshots` 或 `x.y.z`
pub fn is_valid_version(v: &str) -> bool {
    v == "snapshots" || is_release_dir_name(v)
}

/// kmods 下有多个内核版本目录时挑哪一个：**开头那串数字数值最大**的那个（决策 15）。
/// 一个都挑不出来（空列表 / 全是非法名字）返回 `None`，调用方按"上游结构变了"处理。
///
/// 为什么不能直接字典序：目录名实测形如 `6.12.103-1-0413601b…`（版本号 + 构建序号 + 构建哈希），
/// 字典序会把 `6.6.159-1` 排在 `6.12.103-1-…` **后面**（第 3 个字符 '6' > '1'）。
/// 那样的后果是 snapshots 上一直用着一个旧内核的 kmod 清单：界面把其实装得上的
/// `kmod-*` 标成「不存在」，把已经不在那个内核里的标成「存在」，
/// 而真正构建时 `make image` 用的是新内核 —— 用户看到的是"页面说的和装出来的不一致"。
pub fn pick_kernel_dir(names: &[String]) -> Option<String> {
    names
        .iter()
        .filter(|n| is_safe_component(n))
        .max_by(|a, b| kernel_dir_key(a).cmp(&kernel_dir_key(b)))
        .cloned()
}

/// 排序键：开头连续的数字段（`6.12.103-1-x` → `[6,12,103]`），再带上整个目录名当次级键。
/// `Vec<u64>` 的比较就是逐段比数值，`[6,12,103] > [6,6,159]`（第二段 12 > 6）——
/// 这正是内核版本号该有的语义。取不出任何数字段的目录排最后（次级键仍能保证结果稳定）。
fn kernel_dir_key(name: &str) -> (Vec<u64>, &str) {
    let head: String = name.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let nums = head
        .split('.')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().unwrap_or(u64::MAX))
        .collect();
    (nums, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实抓取的 releases 目录索引节选（含面包屑、CSS、上级、非版本目录）
    const SAMPLE: &str = r#"<html><head><link rel='stylesheet' href='/openwrt.css' /></head><body>
    <h1>Index of <a href="/">root</a> / <a href="/releases/">releases</a> / </h1>
    <tr><td class="n"><a href="24.10.7/">24.10.7</a>/</td></tr>
    <tr><td class="n"><a href="25.12.2/">25.12.2</a>/</td></tr>
    <tr><td class="n"><a href="25.12-SNAPSHOT/">25.12-SNAPSHOT</a>/</td></tr>
    <tr><td class="n"><a href="24.10-SNAPSHOT/">24.10-SNAPSHOT</a>/</td></tr>
    <tr><td class="n"><a href="23.05.7/">23.05.7</a>/</td></tr>
    <tr><td class="n"><a href="24.10.7-rc1/">24.10.7-rc1</a>/</td></tr>
    <tr><td class="n"><a href="faillogs-24.10/">faillogs-24.10</a>/</td></tr>
    <tr><td class="n"><a href="packages-25.12/">packages-25.12</a>/</td></tr>
    <tr><td class="n"><a href="../">..</a>/</td></tr>
    <tr><td class="n"><a href="18.06-k5.4-SNAPSHOT/">18.06-k5.4-SNAPSHOT</a>/</td></tr>
    </body></html>"#;

    #[test]
    fn dir_names_strips_breadcrumb_and_parent() {
        let names = dir_names(SAMPLE);
        assert!(names.contains(&"24.10.7".to_string()));
        assert!(!names.iter().any(|n| n.contains('/')));
        assert!(!names.iter().any(|n| n == ".."));
        // 面包屑里的 root / releases 不是目录条目（href 是绝对路径或带层级）
        assert!(!names.iter().any(|n| n == "root"));
    }

    #[test]
    fn only_plain_semver_passes() {
        for ok in ["24.10.7", "25.12.2", "23.05.7"] {
            assert!(is_release_dir_name(ok), "{ok} 应当通过");
        }
        for bad in [
            "25.12-SNAPSHOT",
            "24.10-SNAPSHOT",
            "24.10.7-rc1",
            "faillogs-24.10",
            "packages-25.12",
            "18.06-k5.4-SNAPSHOT",
            "24.10",
            "24.10.7.1",
            "",
        ] {
            assert!(!is_release_dir_name(bad), "{bad} 必须被拒绝");
        }
    }

    #[test]
    fn tuple_sorts_numerically_not_lexically() {
        let mut v = vec!["24.9.10", "24.10.2", "24.10.7", "25.12.0"];
        v.sort_by_key(|s| release_tuple(s).unwrap());
        assert_eq!(v, vec!["24.9.10", "24.10.2", "24.10.7", "25.12.0"]);
        // 字典序会把 24.10.x 排到 24.9.10 前面，这是要避开的坑
        assert_ne!(release_tuple("24.10.2").unwrap(), release_tuple("24.9.10").unwrap());
    }

    #[test]
    fn path_traversal_is_rejected() {
        for bad in ["../../etc", "..", ".", "a b", "a/b", "a;rm -rf", "a$(id)", "ath79/../x86"] {
            assert!(!is_safe_component(bad), "{bad} 必须被拒绝");
        }
        for ok in ["ath79", "generic", "8dev_carambola2", "tplink_archer-c7-v2", "snapshots", "24.10.7"] {
            assert!(is_safe_component(ok), "{ok} 应当通过");
        }
    }

    #[test]
    fn version_accepts_snapshots_and_semver_only() {
        assert!(is_valid_version("snapshots"));
        assert!(is_valid_version("24.10.7"));
        assert!(!is_valid_version("25.12-SNAPSHOT"));
        assert!(!is_valid_version("../24.10.7"));
    }

    #[test]
    fn series_keeps_leading_zero() {
        // 23.05 这种前导零必须保留，否则报错文案里的“系列”跟官网目录名对不上
        assert_eq!(series_of("23.05.7").as_deref(), Some("23.05"));
        assert_eq!(series_of("24.10.7").as_deref(), Some("24.10"));
        assert_eq!(series_of("snapshots"), None);
        assert_eq!(series_of("24.10"), None);
        assert_eq!(series_of("24.10.7-rc1"), None);
    }

    /// 内核目录挑法。名字取自实测目录（24.10.7 x86/64 是 `6.6.159-1`，
    /// 25.12.2 x86/64 是 `6.12.103-1-0413601b…`）。
    #[test]
    fn kernel_dir_picks_by_number_not_lexical_order() {
        let pick = |names: &[&str]| pick_kernel_dir(&names.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        // 字典序会选 6.6.159，数值序必须选 6.12.103
        assert_eq!(pick(&["6.6.159-1", "6.12.103-1-0413601b"]).as_deref(), Some("6.12.103-1-0413601b"));
        // 同版本号比构建序号（-1 → -2），靠名字尾部的次级键
        assert_eq!(pick(&["6.12.103-1-aaa", "6.12.103-2-bbb"]).as_deref(), Some("6.12.103-2-bbb"));
        // 两位数与三位数：103 > 99
        assert_eq!(pick(&["6.12.99-1", "6.12.103-1"]).as_deref(), Some("6.12.103-1"));
        // 没有数字段的目录不能压过有版本号的那个，但单独出现时仍会被选中（别返回 None 卡死）
        assert_eq!(pick(&["no-version", "6.6.1-1"]).as_deref(), Some("6.6.1-1"));
        assert_eq!(pick(&["no-version"]).as_deref(), Some("no-version"));
        // 空列表与非法名字（路径穿越）：None，调用方按结构变了处理
        assert_eq!(pick(&[]).as_deref(), None);
        assert_eq!(pick(&["../etc"]).as_deref(), None);
    }
}
