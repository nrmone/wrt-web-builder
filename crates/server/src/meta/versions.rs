//! 版本列表：从官方 `/releases/` 目录里挑出"最新两个系列的最新补丁版"，再加 snapshots。
//!
//! 规则为什么这样定（内部决策记录 05 Q5）：官方发 26.x 后下拉自动换成 26.x + 25.12.x，不需要改代码；
//! 副作用是官方发 24.10.8 时下拉里的 24.10.7 会自己变成 24.10.8。

use serde::Serialize;

use super::dirindex::{dir_names, release_tuple, series_of};

/// 一个可选版本。`version_number` 是后端内部主键，`display` 只给前端看。
#[derive(Debug, Clone, Serialize)]
pub struct VersionEntry {
    /// `snapshots` | `release`
    pub channel: &'static str,
    pub display: String,
    pub version_number: String,
    /// snapshots 为 None
    pub series: Option<String>,
    pub base_url: String,
}

/// 从目录索引 HTML 里挑版本。纯函数，不碰网络，方便单测。
///
/// `keep_series`：保留最新的几个大系列（本项目固定 2）。
pub fn select_versions(index_html: &str, download_base: &str, keep_series: usize) -> Vec<VersionEntry> {
    let mut releases: Vec<(u32, u32, u32, String)> = dir_names(index_html)
        .into_iter()
        .filter_map(|name| release_tuple(&name).map(|t| (t.0, t.1, t.2, name)))
        .collect();
    // 大→小、同大比小、同小比补丁，全部数值比较（字典序会把 24.10.x 排到 24.9.10 前面）
    releases.sort_by_key(|a| std::cmp::Reverse((a.0, a.1, a.2)));

    // 每个系列只留补丁号最大的那个（列表已降序，第一次见到的就是最新的）
    let mut per_series: Vec<((u32, u32), String)> = Vec::new();
    for (maj, min, _patch, name) in releases {
        let key = (maj, min);
        if !per_series.iter().any(|(k, _)| *k == key) {
            per_series.push((key, name));
        }
    }
    per_series.truncate(keep_series.max(1));

    let mut out = Vec::new();
    if let Some(snap) = snapshots_entry(download_base) {
        out.push(snap);
    }
    for ((maj, min), name) in per_series {
        out.push(VersionEntry {
            channel: "release",
            display: format!("{name}（{maj}.{min} 系列最新）"),
            version_number: name.clone(),
            series: series_of(&name).or(Some(format!("{maj}.{min}"))),
            base_url: base_url_for(download_base, &name),
        });
    }
    out
}

fn snapshots_entry(download_base: &str) -> Option<VersionEntry> {
    Some(VersionEntry {
        channel: "snapshots",
        display: "snapshots（master 开发主线）".to_string(),
        version_number: "snapshots".to_string(),
        series: None,
        base_url: base_url_for(download_base, "snapshots"),
    })
}

/// 版本 → 该版本元数据根地址。
///
/// 这里是**算出来**而不是查库：配方里可能存着已经掉出下拉的版本（例如 24.10.6），
/// 只要官方目录还在，就该能继续取它的机型数据。
pub fn base_url_for(download_base: &str, version_number: &str) -> String {
    let base = download_base.trim_end_matches('/');
    format!("{base}/{}", base_path_for(version_number).trim_end_matches('/'))
}

/// `base_url_for` 的"相对 download_base"形式，**带结尾斜杠**，便于后面直接拼子路径。
///
/// snapshots 不在 `releases/` 下（实测 `releases/snapshots/` 是 404，`snapshots/` 才是 200），
/// 这个差别写死在一处，免得 P2 的工具链阶段又拼出一个 404。
pub fn base_path_for(version_number: &str) -> String {
    if version_number == "snapshots" {
        "snapshots/".to_string()
    } else {
        format!("releases/{version_number}/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<html>
      <a href="/">root</a> <a href="/releases/">releases</a>
      <a href="18.06-SNAPSHOT/">18.06-SNAPSHOT</a>
      <a href="21.02.7/">21.02.7</a>
      <a href="23.05.7/">23.05.7</a>
      <a href="24.10-SNAPSHOT/">24.10-SNAPSHOT</a>
      <a href="24.10.0/">24.10.0</a>
      <a href="24.10.7/">24.10.7</a>
      <a href="25.12-SNAPSHOT/">25.12-SNAPSHOT</a>
      <a href="25.12.0/">25.12.0</a>
      <a href="25.12.2/">25.12.2</a>
      <a href="faillogs-24.10/">faillogs-24.10</a>
      <a href="packages-25.12/">packages-25.12</a>
      <a href="24.9.10/">24.9.10</a>
      <a href="24.10.7-rc1/">24.10.7-rc1</a>
      <a href="../">..</a>
    </html>"#;

    #[test]
    fn exactly_three_entries_snapshots_plus_two_latest() {
        let v = select_versions(SAMPLE, "https://dl.invalid", 2);
        let nums: Vec<&str> = v.iter().map(|e| e.version_number.as_str()).collect();
        assert_eq!(nums, vec!["snapshots", "25.12.2", "24.10.7"], "实际：{nums:?}");
        assert_eq!(v[0].channel, "snapshots");
        assert_eq!(v[1].channel, "release");
    }

    #[test]
    fn excludes_snapshot_rc_and_non_version_dirs() {
        let v = select_versions(SAMPLE, "https://dl.invalid", 9);
        let nums: Vec<String> = v.iter().map(|e| e.version_number.clone()).collect();
        for banned in [
            "25.12-SNAPSHOT",
            "24.10-SNAPSHOT",
            "18.06-SNAPSHOT",
            "24.10.7-rc1",
            "faillogs-24.10",
            "packages-25.12",
        ] {
            assert!(!nums.iter().any(|n| n == banned), "{banned} 不该出现在版本列表：{nums:?}");
        }
    }

    #[test]
    fn patch_release_replaces_older_in_dropdown() {
        // 模拟官方发布 24.10.8：同一系列只显示最新补丁
        let html = SAMPLE.replace("24.10.7/", "24.10.8/");
        let v = select_versions(&html, "https://dl.invalid", 2);
        let nums: Vec<&str> = v.iter().map(|e| e.version_number.as_str()).collect();
        assert_eq!(nums, vec!["snapshots", "25.12.2", "24.10.8"]);
    }

    #[test]
    fn new_series_takes_over_oldest_slot() {
        // 模拟 26.06 发布：24.10 被挤出下拉
        let html = SAMPLE.replace("25.12.2/", "25.12.2/\" /><a href=\"26.06.0/");
        let v = select_versions(&html, "https://dl.invalid", 2);
        let nums: Vec<&str> = v.iter().map(|e| e.version_number.as_str()).collect();
        assert_eq!(nums, vec!["snapshots", "26.06.0", "25.12.2"]);
    }

    #[test]
    fn base_url_matches_official_layout() {
        assert_eq!(base_url_for("https://dl.invalid", "snapshots"), "https://dl.invalid/snapshots");
        assert_eq!(
            base_url_for("https://dl.invalid/", "24.10.7"),
            "https://dl.invalid/releases/24.10.7"
        );
    }

    #[test]
    fn empty_index_does_not_panic() {
        let v = select_versions("", "https://dl.invalid", 2);
        assert_eq!(v.len(), 1, "只剩 snapshots");
        assert_eq!(v[0].version_number, "snapshots");
    }
}
