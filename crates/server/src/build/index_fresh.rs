//! 官方**包索引**新鲜度预检（只针对 `snapshots`）。
//!
//! 为什么需要这一项：ImageBuilder 装包时同时用两组索引 ——
//! `targets/<t>/<s>/packages/`（机型相关）与 `packages/<arch>/{base,packages,luci,...}`（按 CPU 架构）。
//! 两组的更新节奏**不一样**：官方 build farm 可能只重建了 target 那一侧。
//! 一旦 target 侧比 arch 侧新，新包依赖的库（带日期后缀的 ABI 包，如 `libubox20261103`）
//! 在旧的 arch 索引里就不存在，apk 直接报 `ERROR: unable to select packages: ... (no such package)`。
//!
//! 实测 2026-11-30（构建 b20261130-205632-338ccf，snapshots / airoha / an7583）：
//! target 索引 `Last-Modified: 2026-11-17`，arch（aarch64_cortex-a53）五个 feed **全是** `2026-10-26`；
//! 于是 11-17 的 `procd-ujail` / `mtd` 要 `libubox20261103`，而 arch 索引里只有 `libubox20260721` → 装包必挂。
//! 换镜像源没用：nju / pku / zju / kyarucloud 上同一文件的 `Last-Modified` 一模一样。
//! ath79/generic 也是同样情形（target 11-18 / mips_24kc base 10-26），所以**当天任何 snapshots 组合都会挂**。
//!
//! 这一项只做**警告**（不拦构建）：依赖不一定真的对不上，拦太死会把本来能出固件的构建挡掉。
//! 两个 HEAD 的成本约 1 秒，却能省掉一次 40+ 分钟的 ImageBuilder 下载 + 一轮失败。

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::meta::http::Http;

/// 两侧索引的 `Last-Modified` 相差超过这个天数就警告。
/// 定 3 天的理由：官方正常状态是同一次全量构建（实测差 0~1 天）；
/// 而实测出问题的那次差 22 天。3 天既不会误报，也不会等到差三周才发现。
pub const SKEW_WARN_DAYS: i64 = 3;

/// 偏差超过阈值就该警告。判定只写这一处：139 行的 `skewed`、下面的文案、以及测试
/// 都用它，免得测试里另抄一份 `> 3` 而阈值改了它却不报警。
fn skew_needs_warn(days: i64) -> bool {
    days.abs() > SKEW_WARN_DAYS
}

/// 一次预检的结果。`skewed=true` 只在**确认**差值超阈值时为真；
/// 拿不到日期（镜像站不给 `Last-Modified`）时 `unknown=true`，这时不下结论。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Freshness {
    pub target_url: String,
    pub arch_url: String,
    /// 形如 `2026-11-17`；拿不到为 None
    pub target_date: Option<String>,
    pub arch_date: Option<String>,
    /// target 侧减 arch 侧的天数（正数=target 更新）
    pub skew_days: Option<i64>,
    pub skewed: bool,
    pub unknown: bool,
    /// 给人看的结论（进体检 detail、日志与失败文案，三处共用一份）
    pub detail: String,
}

impl Freshness {
    /// 失败文案里要补的那一句；没问题或没数据就什么都不加。
    pub fn conclusion(&self) -> Option<String> {
        if self.skewed {
            Some(format!(
                "已核对官方包索引：{}。本项本次已在『体检』阶段警告过（repo_index_skew）。",
                self.detail.trim_end_matches('。')
            ))
        } else {
            None
        }
    }

    /// 体检项的“修法”。上游的事，本机改不了，所以给的是“怎么确认追平了”而不是“改这里”。
    pub fn fix(&self) -> Option<String> {
        if !self.skewed {
            return None;
        }
        let (td, ad) = (
            self.target_date.clone().unwrap_or_else(|| "?".into()),
            self.arch_date.clone().unwrap_or_else(|| "?".into()),
        );
        Some(format!(
            "这不是你能改的配置（要上游重建索引才会变）。两条路：\
             ① 等两侧追平：现在是 target {td} / arch {ad}，要让 arch 侧追平 target 侧。\
             自己确认：curl -sI {t} | grep -i last-modified 与 curl -sI {a} | grep -i last-modified 两个日期一致即可。\
             ② 改用一个两侧同期的正式版版本（机型只在 snapshots 有就走不了这条）。",
            t = self.target_url,
            a = self.arch_url,
        ))
    }
}

/// 两侧索引所在的目录（不带索引文件名）。必须带版本前缀：
/// `snapshots` 不在 `releases/` 下，正式版则是 `releases/<v>/…`。
/// 拼漏了不会报错，只会 HEAD 404 → “拿不到日期” → 整项预检默默失效，
/// 所以单独做成纯函数测死（实测错过一次：现场只报 info、不报 skew）。
pub fn index_dirs(version: &str, target: &str, subtarget: &str, arch: &str) -> (String, String) {
    let root = crate::meta::targets_root(version);
    (
        format!("{root}/targets/{target}/{subtarget}/packages"),
        format!("{root}/packages/{arch}/base"),
    )
}

/// 索引文件名：25.12 与 snapshots 用 apk（`packages.adb`），24.10 还是 opkg（`Packages.gz`）。
/// 不猜版本号，直接两个都试一次 HEAD —— 多一次 200 请求，换"不用从版本号推格式"。
const INDEX_NAMES: [&str; 2] = ["packages.adb", "Packages.gz"];

/// 取一个目录里索引文件的 `Last-Modified`。
async fn index_mtime(http: &Http, dir: &str) -> Option<(DateTime<Utc>, String)> {
    for name in INDEX_NAMES {
        let path = format!("{dir}/{name}");
        if let Some(t) = http.head_modified(&path).await {
            return Some((t, path));
        }
    }
    None
}

/// 给体检与流水线用的入口：把坐标→`arch_packages`（元数据里已有）接上，再跑 [`check`]。
/// 坐标不齐、或查不到 arch，就返回 None（调用方跳过这一项，不当成错误）。
pub async fn probe(
    meta: &crate::meta::MetaService,
    source: crate::config::Source,
    cfg: &crate::config::Config,
    version: &str,
    target: &str,
    subtarget: &str,
) -> Option<Freshness> {
    if version.is_empty() || target.is_empty() || subtarget.is_empty() {
        return None;
    }
    // 两个源的 arch 名字可能一样（mips_24kc），但索引在各自的站上，
    // 所以 arch 与后面的 mtime 都必须来自**这一条构建的源**
    let arch = meta.arch_for(source, version, target, subtarget).await.ok()?;
    let http = Http::for_base(source.base_in(cfg));
    Some(check(&http, version, target, subtarget, &arch).await)
}

/// 跑一次预检。`arch` 是 `arch_packages`（如 `aarch64_cortex-a53`），从元数据拿。
pub async fn check(http: &Http, version: &str, target: &str, subtarget: &str, arch: &str) -> Freshness {
    let (target_dir, arch_dir) = index_dirs(version, target, subtarget, arch);

    let t = index_mtime(http, &target_dir).await;
    let a = index_mtime(http, &arch_dir).await;

    let target_url = http.url(t.as_ref().map(|(_, p)| p.as_str()).unwrap_or(&target_dir));
    let arch_url = http.url(a.as_ref().map(|(_, p)| p.as_str()).unwrap_or(&arch_dir));
    let target_date = t.as_ref().map(|(d, _)| fmt(d));
    let arch_date = a.as_ref().map(|(d, _)| fmt(d));
    let skew = skew_days(t.as_ref().map(|(d, _)| *d), a.as_ref().map(|(d, _)| *d));

    let detail = match &skew {
        None => format!(
            "{}（实际查的是 {} 与 {}）",
            describe(version, skew, &target_date, &arch_date, arch),
            target_url,
            arch_url
        ),
        Some(_) => describe(version, skew, &target_date, &arch_date, arch),
    };
    Freshness {
        skewed: version == "snapshots" && skew.is_some_and(skew_needs_warn),
        unknown: skew.is_none(),
        target_url,
        arch_url,
        target_date,
        arch_date,
        skew_days: skew,
        detail,
    }
}

/// target 侧减 arch 侧的天数。任一侧缺日期就 None（不猜）。
/// 按**日历日**算（先截到当天 00:00）：直接 `num_days()` 会截断时刻差，
/// 11-17 14:36 减 10-26 17:11 会得到 21，而用户看的日历上是 22 天。
pub fn skew_days(target: Option<DateTime<Utc>>, arch: Option<DateTime<Utc>>) -> Option<i64> {
    let (t, a) = (target?, arch?);
    Some((t.date_naive() - a.date_naive()).num_days())
}

fn fmt(d: &DateTime<Utc>) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// 三态结论：正式版不比（目录不可变）、日期拿不到、差值超/不超阈值。
pub fn describe(version: &str, skew: Option<i64>, target_date: &Option<String>, arch_date: &Option<String>, arch: &str) -> String {
    if version != "snapshots" {
        return format!("正式版目录不可变，target 与 arch 索引必然出自同一次构建，跳过（{arch}）");
    }
    let (Some(d), Some(td), Some(ad)) = (skew, target_date.clone(), arch_date.clone()) else {
        // 不统一说“官方没给”：只有一侧缺头（典型是 arch 拼错、或镜像站只给了一侧）
        // 时，这么说会把人引向“官网坏了”，而真正要查的是我们自己拼的路径。
        let which = match (target_date.as_ref(), arch_date.as_ref()) {
            (None, None) => "两侧索引都没给 Last-Modified",
            (None, Some(_)) => "target 索引没给 Last-Modified",
            (Some(_), None) => "arch 索引没给 Last-Modified",
            (Some(_), Some(_)) => "拿到了日期但算不出差值",
        };
        return format!("{which}，无法判断两侧是否同期（不下结论）");
    };
    if skew_needs_warn(d) {
        let side = if d > 0 { "target 比 arch 新" } else { "arch 比 target 新" };
        return format!(
            "两侧包索引不是同一次构建：target 索引 {td}，arch（{arch}）索引 {ad}，差 {} 天（{side}）。 \
             新的一侧依赖的库可能在旧索引里不存在，装包会挂在依赖上（实测挂在 procd-ujail/mtd 缺 libubox20261103）。 \
             这是官方 snapshots 当前的状态，不是你的配置问题；等两侧日期追平后原样重跑即可。",
            d.abs()
        );
    }
    format!("两侧包索引同期：target {td}，arch（{arch}）{ad}，差 {} 天", d.abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::http::parse_http_date;

    fn d(s: &str) -> Option<DateTime<Utc>> {
        parse_http_date(s)
    }

    /// 实测 2026-11-30 那两个真实表头日期：必须判成"错位"，且天数对得上（11-17 减 10-26 = 22 天）。
    #[test]
    fn measured_skew_is_detected() {
        let t = d("Tue, 17 Nov 2026 14:36:39 GMT");
        let a = d("Mon, 26 Oct 2026 17:11:39 GMT");
        assert!(t.is_some() && a.is_some(), "两个真实表头日期解析失败");
        let skew = skew_days(t, a).expect("算不出差值");
        assert_eq!(skew, 22, "{skew}");
        let text = describe("snapshots", Some(skew), &Some("2026-11-17".into()), &Some("2026-10-26".into()), "aarch64_cortex-a53");
        assert!(text.contains("差 22 天"), "{text}");
        assert!(text.contains("不是你的配置问题"), "{text}");
    }

    /// 官方正常状态：同一次全量构建，实测差 0~1 天，不该报警。
    #[test]
    fn same_build_is_not_flagged() {
        let skew = skew_days(
            d("Wed, 18 Nov 2026 09:48:14 GMT"),
            d("Tue, 17 Nov 2026 22:00:00 GMT"),
        );
        assert_eq!(skew, Some(1), "{skew:?}"); // 日历上差一天，不报
        let text = describe("snapshots", skew, &Some("2026-11-18".into()), &Some("2026-11-17".into()), "mips_24kc");
        assert!(text.contains("同期"), "{text}");
    }

    #[test]
    fn threshold_is_three_days() {
        // 固定日期，不用 now()：now() 调两次会差出微秒，把整天削掉
        let base = d("Wed, 18 Nov 2026 09:48:14 GMT").unwrap();
        let days = |n: i64| base - chrono::Duration::days(n);
        assert_eq!(skew_days(Some(base), Some(days(3))), Some(3));
        assert_eq!(skew_days(Some(base), Some(days(4))), Some(4));
        assert_eq!(SKEW_WARN_DAYS, 3, "阈值改了就同步改这里的用例");
        assert!(!skew_needs_warn(3), "3 天不该报");
        assert!(skew_needs_warn(4), "4 天该报");
    }

    /// 拿不到日期时不下结论 —— 宁可跳过，也不要凭猜的日期警告用户。
    #[test]
    fn missing_dates_stay_silent() {
        assert_eq!(skew_days(None, d("Mon, 26 Oct 2026 17:11:39 GMT")), None);
        let text = describe("snapshots", None, &None, &None, "aarch64_cortex-a53");
        assert!(text.contains("无法判断"), "{text}");
    }

    /// 正式版不比：目录不可变，比了也是白比（且会更慢）。
    #[test]
    fn releases_are_skipped() {
        let text = describe("25.12.2", Some(90), &Some("2026-09-01".into()), &Some("2026-06-01".into()), "mips_24kc");
        assert!(text.contains("跳过"), "{text}");
    }

    /// arch 侧更新而 target 侧旧，同样要报（方向反过来也是不一致）。
    #[test]
    fn skew_works_both_directions() {
        let text = describe("snapshots", Some(-12), &Some("2026-10-26".into()), &Some("2026-11-07".into()), "aarch64_cortex-a53");
        assert!(text.contains("arch 比 target 新"), "{text}");
    }

    #[test]
    fn urls_point_at_the_two_indexes_we_compared() {
        // 路径本身带版本前缀（拼漏就是 404，预检会默默变成“拿不到日期”）
        let (t, a) = index_dirs("snapshots", "airoha", "an7583", "aarch64_cortex-a53");
        assert_eq!(t, "snapshots/targets/airoha/an7583/packages");
        assert_eq!(a, "snapshots/packages/aarch64_cortex-a53/base");
        let (t, a) = index_dirs("24.10.7", "ath79", "generic", "mips_24kc");
        assert_eq!(t, "releases/24.10.7/targets/ath79/generic/packages");
        assert_eq!(a, "releases/24.10.7/packages/mips_24kc/base");

        let http = Http::new("https://downloads.immortalwrt.org");
        assert_eq!(
            http.url(&format!("{t}/packages.adb")),
            "https://downloads.immortalwrt.org/releases/24.10.7/targets/ath79/generic/packages/packages.adb"
        );
        assert_eq!(
            http.url(&format!("{a}/Packages.gz")),
            "https://downloads.immortalwrt.org/releases/24.10.7/packages/mips_24kc/base/Packages.gz"
        );
    }
}
