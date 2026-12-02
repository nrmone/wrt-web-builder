//! 告警分级：把"构建里值得告诉用户但不至于失败"的事，变成有 code 的结构化消息。
//!
//! 为什么要 code 而不是只写中文句子：前端与 CLI 要按 code 决定颜色、位置和"能不能一键复制修复命令"；
//! 句子改一个字就会把前端的选择器打断。句子给人看，code 给机器看，两者一起给。
//!
//! 三档语义（与 `build_events.level`、SSE 一一对应）：
//! - [`Level::Info`]：正常但有信息量（用了哪个 arch、索引什么时候抓的、复用了哪份缓存）
//! - [`Level::Warn`]：不阻塞构建，但结果可能不符合用户预期（格式不匹配、产物被 IB 略过、磁盘吃紧）
//! - [`Level::Error`]：这一步没成，或者产物明显不对（出厂包被剔）

use serde::Serialize;

use crate::build::Level;
use crate::build::repo::RepoWarning;

/// 磁盘告警阈值（构建机 `/opt/wrtbuilder` 可用空间）
pub const DISK_WARN_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// 低于这个连 ImageBuilder 都放不下，直接 error
pub const DISK_ERROR_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    /// 稳定的机器可读标识，前端按它出颜色与操作按钮
    pub code: &'static str,
    pub level: Level,
    /// 阶段名（与流水线里的 stage 一致，便于分组显示）
    pub stage: &'static str,
    /// 给人看的中文说明
    pub message: String,
    /// 可选的下一步建议（能一句话说清"该干什么"才给）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl Warning {
    fn new(code: &'static str, level: Level, stage: &'static str, message: impl Into<String>) -> Self {
        Self { code, level, stage, message: message.into(), hint: None }
    }
    fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// 官方 `images[]` 里有、但 ImageBuilder 不产出的项（实测 `initramfs-kernel.bin` 就是）。
/// 这是**已知情况**，算 info/warn，绝不能算失败。
pub fn ib_does_not_produce(image: &str) -> Warning {
    Warning::new(
        "ib_does_not_produce",
        Level::Warn,
        "产物",
        format!("官方镜像列表里的 {image} 这次 ImageBuilder 没有产出（IB 不重编内核，这类文件本来就由官方 buildbot 做）；回传阶段会补一份官方原件并标注\"官方原件\"，里面没有本次加的包和配置"),
    )
}

/// 出厂包在最终 manifest 里不见了。
///
/// 出厂包少了吗。
///
/// 级别怎么定（少一个包未必是同一件事）：
/// - 少了 **Web UI / WiFi / 首刷默认设置** 这一类 → error：现象是"刷完机没界面、连不上"，
///   而构建过程一句错都没有，必须喊；
/// - 其它默认包没对上 → warn：多半是官方改了包名（加 ABI 后缀之类），人工瞄一眼就行。
///   名字层面本来就有对不上的情况，见 `pipeline::provides`。
pub fn factory_packages_missing(missing: &[String], total: usize) -> Option<Warning> {
    if missing.is_empty() {
        return None;
    }
    // 这几样缺了，固件基本等于"刷进去没法用/没法管"
    const CRITICAL: &[&str] = &["luci", "wpad", "hostapd", "default-settings", "uhttpd", "firewall", "dropbear", "netifd", "dnsmasq"];
    let critical = missing.iter().any(|m| CRITICAL.iter().any(|c| m.starts_with(c)));
    let level = if critical { Level::Error } else { Level::Warn };
    Some(Warning {
        code: "factory_packages_missing",
        level,
        stage: "产物校验",
        message: format!("manifest 里少了 {}/{} 个出厂包：{}", missing.len(), total, missing.join(", ")),
        hint: Some(if critical {
            "重点看第三方包是否和官方包同名冲突，或从 PACKAGES 里去掉可疑项再试一次；刷进去大概率没有 Web UI".to_string()
        } else {
            "官方包名可能带了 ABI 后缀（libgcc → libgcc1），构建不因此失败；若确实缺了请对照官方镜像的包列表".to_string()
        }),
    })
}

/// manifest 里出现了预期之外的第三方包（上一次构建的残留没清干净）
pub fn unexpected_packages(found: &[String]) -> Option<Warning> {
    if found.is_empty() {
        return None;
    }
    Some(Warning::new(
        "unexpected_packages",
        Level::Warn,
        "产物校验",
        format!("manifest 里有 {}/{} 个本次没指定的包：{}", found.len(), found.len(), found.join(", ")),
    ).with_hint("通常说明 ImageBuilder 缓存里残留了上一次构建的包文件，本工具应在每次构建结束时删除；若反复出现请把 ib 缓存目录删掉重建"))
}

/// 磁盘剩余空间告警。`free=None` 表示压根没查到（挂载点异常），也给 warn。
pub fn disk_space(free: Option<u64>, path: &str) -> Option<Warning> {
    let Some(free) = free else {
        return Some(Warning::new("disk_unknown", Level::Warn, "体检", format!("查不到 {path} 的可用空间，无法预判这次构建够不够放")));
    };
    let human = crate::runner::human_bytes(free);
    if free < DISK_ERROR_BYTES {
        Some(Warning::new("disk_critical", Level::Error, "体检", format!("{path} 只剩 {human}，放不下 ImageBuilder（单版本约 1.5 GB）")).with_hint("清理 /opt/wrtbuilder/builds 下的旧产物或换更大的挂载点"))
    } else if free < DISK_WARN_BYTES {
        Some(Warning::new("disk_low", Level::Warn, "体检", format!("{path} 只剩 {human}，多个版本/多机型并发缓存可能不够")))
    } else {
        None
    }
}

/// 包索引信息：把 arch 与抓取时间打出来。
///
/// 为什么值得单独一条 info：`Package xxx not found` 这种报错十有八九是
/// "索引 arch 选错"或"索引过期"，不打出这两项，用户（和我们）只能猜。
pub fn package_index_info(arch: &str, fetched_at: Option<i64>, packages: usize) -> Warning {
    let when = fetched_at
        .map(|t| chrono::DateTime::<chrono::Utc>::from_timestamp(t, 0).map(|d| d.format("%Y-%m-%d %H:%M:%S UTC").to_string()).unwrap_or_else(|| t.to_string()))
        .unwrap_or_else(|| "未知（本次构建现抓）".to_string());
    Warning::new(
        "package_index_info",
        Level::Info,
        "包索引",
        format!("用 arch={arch} 的包索引（抓取于 {when}，共 {packages} 个包）"),
    )
}

/// 第三方包走了"首次开机安装"（路线 B）时的显式标记。
///
/// 这条必须是 warn 且 message 里写清"构建期没校验"：否则用户以为包里已经装好了，
/// 结果设备第一次开机没网 → 包没装上 → 他以为是我们漏了。
pub fn first_boot_install(names: &[String]) -> Warning {
    Warning::new(
        "first_boot_install",
        Level::Warn,
        "第三方包",
        format!("{} 个第三方包改为首次开机安装：{}；构建期不校验能否安装，设备需能访问下载地址", names.len(), names.join(", ")),
    )
}

/// 残留清理失败。不阻塞（产物已经拿到了），但必须留痕，
/// 否则下一个用同一缓存组合的构建会莫名其妙多出一个包。
pub fn residue_left(what: &str) -> Warning {
    Warning::new("residue_left", Level::Warn, "清理", format!("没能清理 {what}，请手动删除，否则可能污染下一次构建"))
}

/// 把 [`crate::build::repo`] 的结构化告警映射成事件（格式不匹配只 warn，不失败）。
pub fn from_repo_warnings(list: &[RepoWarning]) -> Vec<Warning> {
    list.iter()
        .map(|w| match w {
            RepoWarning::FormatMismatch { name, format: pkg_fmt, version, expected: want } => Warning::new(
                "package_format_mismatch",
                Level::Warn,
                "第三方包",
                format!("{name} 是 {pkg_fmt} 包，但版本 {version} 用的是 {want}；放进仓库了，装不上时这是第一嫌疑"),
            )
            .with_hint(format!("换成 {want} 格式的包，或者选与包格式匹配的版本")),
            RepoWarning::PackageTooLarge { name, size } => Warning::new(
                "package_too_large",
                Level::Warn,
                "第三方包",
                format!("{name} 有 {}，超过 200 MB 上限，已跳过", crate::runner::human_bytes(*size)),
            ),
            RepoWarning::SymlinkSkipped { name } => Warning::new(
                "symlink_skipped",
                Level::Warn,
                "第三方包",
                format!("{name} 是符号链接，出于安全没跟（不部署）"),
            ),
            RepoWarning::UnknownVersionFormat { version } => Warning::new(
                "unknown_version_format",
                Level::Info,
                "第三方包",
                format!("认不出版本 {version} 该用 ipk 还是 apk，没做格式校验"),
            ),
            // 归档里多个包全装的提醒。为什么必须把名单打全：互斥包（实测 nikki 归档里的
            // mihomo-alpha / mihomo-meta）要到 make image 装包那步才会失败，
            // 不列名单的话用户根本不知道该去滛哪一个。
            RepoWarning::AllPackagesSelected { names } => Warning::new(
                "repo_all_packages_selected",
                Level::Warn,
                "第三方包",
                format!("没填「包名」，这个来源扫到的 {} 个包会全部烘进固件：{}", names.len(), names.join("、")),
            )
            .with_hint(
                "这几个包如果互相冲突（典型：都提供同一个虚拟包、又互相 conflicts），装包那步会直接无解失败；\
                 在第三方包的「包名」框里只留要装的那几个（空格或逗号分隔），没选中的包仍会留在本地仓库供依赖解析",
            ),
        })
        .collect()
}

/// `overlay` 的告警映射（开放网络、PPPoE + IPv6 这类"配置层面"的提醒）。
pub fn from_overlay_warnings(list: &[crate::build::overlay::OverlayWarning]) -> Vec<Warning> {
    list.iter()
        .map(|w| match w {
            crate::build::overlay::OverlayWarning::PppoeKeepsIpv6 => Warning::new(
                "pppoe_with_ipv6",
                Level::Warn,
                "配置注入",
                "同时启用了 PPPoE 与 IPv6：wan6 默认绑在 @wan 上，拨号后很可能拿不到 IPv6 前缀（本期不做 IPv6 over PPPoE）".to_string(),
            )
            .with_hint("不打算折腾 IPv6 的话，取消勾选 IPv6 即可"),
            crate::build::overlay::OverlayWarning::OpenWifi { ssid } => Warning::new(
                "wifi_open_network",
                Level::Warn,
                "配置注入",
                format!("SSID {ssid} 没填密码，将生成不加密的开放网络"),
            ),
            crate::build::overlay::OverlayWarning::WifiKeyWithoutSsid => Warning::new(
                "wifi_key_without_ssid",
                Level::Info,
                "配置注入",
                "只填了 WiFi 密码没填 SSID：只改密钥，保留机型原来的 SSID".to_string(),
            ),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::overlay::OverlayWarning;

    #[test]
    fn every_warning_has_code_level_and_stage() {
        // 前端按 (code, level, stage) 决定颜色和分组，任意为空都会让它显示成一条灰线
        let all = vec![
            ib_does_not_produce("initramfs-kernel.bin"),
            factory_packages_missing(&["luci-light".into()], 30).unwrap(),
            unexpected_packages(&["mihomo".into()]).unwrap(),
            disk_space(Some(1024), "/opt/wrtbuilder").unwrap(),
            disk_space(Some(DISK_WARN_BYTES - 1), "/opt/wrtbuilder").unwrap(),
            disk_space(None, "/opt/wrtbuilder").unwrap(),
            package_index_info("mips_24kc", Some(1_700_000_000), 12345),
            first_boot_install(&["a".into(), "b".into()]),
            residue_left("/opt/wrtbuilder/ib/x/packages/evil.ipk"),
        ];
        for w in &all {
            assert!(!w.code.is_empty() && !w.message.is_empty() && !w.stage.is_empty(), "{w:?}");
            assert!(!w.message.contains("{"), "消息里不该留着没格式化的占位符：{}", w.message);
        }
        let _ = disk_space(Some(DISK_WARN_BYTES * 2), "/x");
    }

    #[test]
    fn disk_levels_are_ordered() {
        assert!(disk_space(Some(DISK_WARN_BYTES * 3), "/x").is_none(), "空间充足不该出声");
        let low = disk_space(Some(DISK_WARN_BYTES - 1), "/x").unwrap();
        assert_eq!(low.code, "disk_low");
        assert_eq!(low.level, Level::Warn);
        let crit = disk_space(Some(1024), "/x").unwrap();
        assert_eq!(crit.code, "disk_critical");
        assert_eq!(crit.level, Level::Error);
        assert!(crit.hint.is_some(), "error 级要给下一步");
        // 查不到也别当没事发生
        assert_eq!(disk_space(None, "/x").unwrap().code, "disk_unknown");
    }

    #[test]
    fn missing_factory_packages_is_an_error_and_empty_is_silent() {
        assert!(factory_packages_missing(&[], 30).is_none());
        let w = factory_packages_missing(&["luci-light".into(), "wpad-openssl".into()], 30).unwrap();
        assert_eq!(w.level, Level::Error, "PACKAGES 是叠加语义，出厂包少了就是不对");
        assert_eq!(w.code, "factory_packages_missing");
        assert!(w.message.contains("2/30") && w.message.contains("luci-light"));
        assert!(unexpected_packages(&[]).is_none());
    }

    #[test]
    fn index_info_shows_arch_time_and_count() {
        let w = package_index_info("mips_24kc", Some(1_732_000_000), 42);
        assert_eq!(w.level, Level::Info);
        assert!(w.message.contains("mips_24kc") && w.message.contains("42") && w.message.contains("2024-"), "{}", w.message);
        // 没抓取时间也要能说清"是现抓的"，不能留空让人以为坏了
        let fresh = package_index_info("aarch64", None, 1);
        assert!(fresh.message.contains("现抓"), "{}", fresh.message);
    }

    #[test]
    fn repo_and_overlay_warnings_map_to_levels() {
        let repo = vec![
            RepoWarning::FormatMismatch { name: "h.apk".into(), format: "apk", version: "24.10.7".into(), expected: "ipk" },
            RepoWarning::PackageTooLarge { name: "big.ipk".into(), size: 300 * 1024 * 1024 },
            RepoWarning::SymlinkSkipped { name: "evil.ipk".into() },
            RepoWarning::UnknownVersionFormat { version: "v9".into() },
        ];
        let mapped = from_repo_warnings(&repo);
        assert_eq!(mapped.len(), 4);
        assert_eq!(mapped[0].code, "package_format_mismatch");
        assert_eq!(mapped[0].level, Level::Warn, "格式不匹配只提醒，不失败");
        assert!(mapped[0].message.contains("24.10.7") && mapped[0].message.contains("apk"));
        assert!(mapped[0].hint.is_some());
        assert!(mapped[1].message.contains("MB"), "{}", mapped[1].message);
        assert_eq!(mapped[3].level, Level::Info);

        let o = from_overlay_warnings(&[OverlayWarning::PppoeKeepsIpv6, OverlayWarning::OpenWifi { ssid: "Cafe".into() }]);
        assert_eq!(o[0].code, "pppoe_with_ipv6");
        assert_eq!(o[1].code, "wifi_open_network");
        assert!(o[1].message.contains("Cafe"));
        // 空列表映射成空，不要凭空造一条
        assert!(from_repo_warnings(&[]).is_empty() && from_overlay_warnings(&[]).is_empty());
    }

    /// 归档“全装”的提醒必须把名单打全，并说出改哪一格。
    /// 不这样做的后果（实测 2026-12-01）：要到 `make image` 装包那步看到一段 apk 原文，
    /// 才知道自己那条归档里摆了两个互斥的 mihomo 实现。
    #[test]
    fn all_packages_selected_lists_names_and_the_fix() {
        let names = vec!["mihomo-alpha".to_string(), "mihomo-meta".to_string(), "nikki".to_string()];
        let mapped = from_repo_warnings(&crate::build::repo::selection_warnings(false, &names));
        assert_eq!(mapped.len(), 1);
        let w = &mapped[0];
        assert_eq!(w.code, "repo_all_packages_selected");
        assert_eq!(w.level, Level::Warn);
        assert_eq!(w.stage, "第三方包", "前端按 stage 分组，归错组就没人看到");
        assert!(w.message.contains("mihomo-alpha、mihomo-meta、nikki"), "{}", w.message);
        let hint = w.hint.clone().unwrap_or_default();
        assert!(hint.contains("「包名」") && hint.contains("冲突"), "{hint}");
        // 填了包名就不应当再喊这一句
        assert!(from_repo_warnings(&crate::build::repo::selection_warnings(true, &names)).is_empty());
    }
    #[test]
    fn first_boot_install_says_it_was_not_validated() {
        let w = first_boot_install(&["mihomo".into()]);
        assert_eq!(w.code, "first_boot_install");
        assert_eq!(w.level, Level::Warn);
        // 契约要求显式写"构建期不校验"，前端与摘要都要能 grep 到
        assert!(w.message.contains("构建期不校验"), "{}", w.message);
        assert!(w.message.contains("mihomo"));
    }

    #[test]
    fn warnings_serialize_with_expected_shape() {
        let w = residue_left("/x");
        let j = serde_json::to_value(&w).unwrap();
        assert_eq!(j["code"], "residue_left");
        assert_eq!(j["level"], "warn");
        assert_eq!(j["stage"], "清理");
        // hint 没给就不出现，而不是 null，省得前端要区分两种"没有"
        assert!(j.get("hint").is_none(), "{j}");
    }
}
