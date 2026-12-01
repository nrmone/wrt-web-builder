//! 构建配置（spec）。
//!
//! **配方（recipe）与构建提交共用这一个结构**：`recipes.spec_json` 与 `builds.spec_json`
//! 存的是同一份 JSON。好处是"从构建历史另存为配方"= 复制 + 起名字，不存在两套字段映射漂移的问题。
//!
//! 安全约束（内部需求记录 01 §5.1）：配方**默认不含任何密码**。存配方前必须过 [`BuildSpec::sanitize_for_recipe`]，
//! 它会清空 PPPoE 口令、WiFi 密钥、root 密码，并把"原本填过哪些"记到 [`SecretFlags`] 里，
//! 应用配方时提示用户补填。

use serde::{Deserialize, Serialize};

/// 出厂 LAN 地址，需求里指定的默认值
pub const DEFAULT_LAN_IP: &str = "192.168.1.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildSpec {
    /// `snapshots` 或 `x.y.z`
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub subtarget: String,
    /// 机型 profile 名，例如 `tplink_archer-c7-v2`
    #[serde(default)]
    pub profile_key: String,
    /// 官方可选包（不含出厂包）
    #[serde(default)]
    pub packages: Vec<String>,
    #[serde(default)]
    pub thirdparty: Vec<ThirdParty>,
    #[serde(default)]
    pub pppoe: Pppoe,
    #[serde(default = "default_lan_ip")]
    pub lan_ip: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub wifi: Wifi,
    /// root 密码明文（只在内存与构建临时文件里存在；配方里会被清掉，DB 里只存 crypt 哈希）
    #[serde(default)]
    pub root_password: String,
    #[serde(default = "default_true")]
    pub ipv6: bool,
}

fn default_lan_ip() -> String {
    DEFAULT_LAN_IP.to_string()
}
fn default_true() -> bool {
    true
}

/// 手写默认值（不用 `#[derive(Default)]`）：需求里“IPv6 默认勾选”“LAN IP 默认 192.168.1.1”，
/// 派生默认会把 bool 置成 false，跟 serde 的 `default = "default_true"` 对不上：
/// 前端递一份不带 ipv6 字段的 JSON 会是 true，后端自己 new 一份却是 false，两处默认值漂移最难查。
impl Default for BuildSpec {
    fn default() -> Self {
        Self {
            version: String::new(),
            target: String::new(),
            subtarget: String::new(),
            profile_key: String::new(),
            packages: Vec::new(),
            thirdparty: Vec::new(),
            pppoe: Pppoe::default(),
            lan_ip: DEFAULT_LAN_IP.to_string(),
            hostname: String::new(),
            wifi: Wifi::default(),
            root_password: String::new(),
            ipv6: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThirdParty {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Pppoe {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Wifi {
    #[serde(default)]
    pub ssid: String,
    /// WPA2-PSK 密钥；留空表示不加密
    #[serde(default)]
    pub key: String,
}

/// 配方里"原本填过哪些敏感项"的标记，用于应用配方时提示补填
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecretFlags {
    #[serde(default)]
    pub pppoe_password: bool,
    #[serde(default)]
    pub wifi_key: bool,
    #[serde(default)]
    pub root_password: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Problem {
    /// 前端据此定位到具体输入框
    pub field: String,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SpecCheck {
    pub errors: Vec<Problem>,
    pub warnings: Vec<Problem>,
}

impl SpecCheck {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }
}

impl BuildSpec {
    /// 校验。错误=不能构建；警告=能构建但要说清楚。
    ///
    /// 一次返回全部问题，不要遇到第一个就退出：用户填错三项时应该一次看全，
    /// 而不是改一个提交一次、来回三趟。
    pub fn check(&self) -> SpecCheck {
        let mut c = SpecCheck::default();
        let mut err = |field: &str, code: &'static str, msg: String| {
            c.errors.push(Problem {
                field: field.into(),
                code,
                message: msg,
            })
        };

        if self.version != "snapshots" && !is_plain_version(&self.version) {
            err(
                "version",
                "invalid_version",
                "版本必须是 snapshots 或 x.y.z 正式版".into(),
            );
        }
        for (field, value) in [
            ("target", &self.target),
            ("subtarget", &self.subtarget),
            ("profile_key", &self.profile_key),
        ] {
            if value.trim().is_empty() {
                err(field, "required", "必须先选定机型（此项为空）".into());
            } else if !crate::meta::dirindex::is_safe_component(value) {
                err(
                    field,
                    "illegal_characters",
                    format!("{field} 含有非法字符：{value}"),
                );
            }
        }

        if !is_ipv4(&self.lan_ip) {
            err(
                "lan_ip",
                "invalid_ipv4",
                format!("LAN IPv4 地址不合法：{}", self.lan_ip),
            );
        }

        if self.pppoe.enabled && self.pppoe.username.trim().is_empty() {
            err(
                "pppoe.username",
                "required",
                "启用了 PPPoE 就必须填账号".into(),
            );
        }

        for (i, tp) in self.thirdparty.iter().enumerate() {
            let name = tp.name.trim();
            let url = tp.url.trim();
            if !name.is_empty() && url.is_empty() {
                err(
                    &format!("thirdparty[{i}].url"),
                    "url_required",
                    format!("填了第三方包名 {name} 就必须填下载地址（只支持 .ipk/.apk/.tar.gz/.tgz/.zip）"),
                );
            }
            if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
                err(
                    &format!("thirdparty[{i}].url"),
                    "invalid_url",
                    format!("第三方包地址必须以 http:// 或 https:// 开头：{url}"),
                );
            }
            // 地址“形状”直接复用构建期的 [`crate::build::repo::safe_filename`]：
            // 它的报错已经写清了“要填成什么样”，两份校验不可能说出不一样的人话。
            // 不这样做的后果（实测 2026-11-30）：填了目录/发布页地址也能提交，
            // 排队 → 下载 → 跑一分多钟才在 repo 阶段报 `repo_bad_url`，日志里根本看不出是地址填错。
            if !url.is_empty() {
                if let Err(e) = crate::build::repo::safe_filename(url) {
                    let code = match e {
                        // 后缀不支持单独一个 code：前端要能分辨“后缀不对”与“根本不是文件地址”
                        crate::build::repo::RepoError::UnsupportedExt { .. } => "unsupported_suffix",
                        _ => "bad_url_shape",
                    };
                    err(&format!("thirdparty[{i}].url"), code, e.to_string());
                }
            }
            if name.is_empty() && url.is_empty() {
                c.warnings.push(Problem {
                    field: format!("thirdparty[{i}]"),
                    code: "empty_entry",
                    message: "有一条第三方包记录名和地址都是空的，会被忽略".into(),
                });
            }
        }

        // PSK 少于 8 位是 802.11 规范的硬要求：wpad 会直接拒绝起 AP，
        // 现象是"刷完机能连网线但 WiFi 列表里没有这个 SSID"，所以在这里就拦住
        let klen = self.wifi.key.chars().count();
        if (1..8).contains(&klen) {
            err(
                "wifi.key",
                "psk_too_short",
                format!("WiFi 密码至少 8 位（当前 {klen} 位），留空表示不加密"),
            );
        }
        if self.wifi.key.is_empty() && !self.wifi.ssid.trim().is_empty() {
            c.warnings.push(Problem {
                field: "wifi.key".into(),
                code: "open_network",
                message: "只填了 SSID 没填密码：将生成无加密的开放网络".into(),
            });
        }

        if !self.hostname.is_empty() && !is_hostname(&self.hostname) {
            err(
                "hostname",
                "invalid_hostname",
                format!(
                    "主机名只能含字母/数字/-，且不能以 - 开头或结尾：{}",
                    self.hostname
                ),
            );
        }

        // uci 的配置值是单行的（`option x '...'`）。libuci 的 uci_validate_text 并不拦 `\n`，
        // 于是带换行的值会先被写进配置文件、下次读回就断了 —— 静默改写比直接报错难查得多，
        // 而且这种输入几乎总是复制粘贴带进来的，当场拦住最省事。
        for (field, v) in [
            ("pppoe.username", self.pppoe.username.as_str()),
            ("pppoe.password", self.pppoe.password.as_str()),
            ("wifi.ssid", self.wifi.ssid.as_str()),
            ("wifi.key", self.wifi.key.as_str()),
        ] {
            if v.contains('\n') || v.contains('\r') {
                err(field, "newline_in_value", format!("{field} 里不能有换行（多半是复制粘贴带进来的）：uci 的配置值是单行的，含换行会被静默改写"));
            }
        }

        if self.packages.iter().any(|p| p.trim().is_empty()) {
            err("packages", "empty_package", "可选包列表里有空名字".into());
        }
        // ImageBuilder 的 PACKAGES 语法里 `-包名` 表示**从镜像里删掉这个包**
        // （例：PACKAGES="-wpad-openssl hostapd"）。用户写 "-curl" 想表达的肯定是"加 curl"，
        // 真跑起来是把 curl 删掉（或者删一个根本不存在的包），现象是"构建成功但固件里没这个包"。
        // 所以在这里就拒掉，而不是等到 make 之后去猜。
        let dash: Vec<&String> = self.packages.iter().filter(|p| p.trim().starts_with('-')).collect();
        if !dash.is_empty() {
            err(
                "packages",
                "package_starts_with_dash",
                format!(
                    "可选包名不能以 - 开头：{}。在 ImageBuilder 的语法里 -包名 表示\"从固件里删掉它\"，不是\"删掉这个包\"",
                    dash.iter().map(|s| s.trim()).collect::<Vec<_>>().join("、")
                ),
            );
        }
        // 空格会把一个名字拆成两个包名（PACKAGES 是空白分隔的列表），引号则会把引号本身带进包名
        let spacey: Vec<&String> = self.packages.iter().filter(|p| p.split_whitespace().count() > 1).collect();
        if !spacey.is_empty() {
            err(
                "packages",
                "package_name_has_space",
                format!("可选包名里不能有空格：{}（多个包请分开填，不要写在一条里）", spacey.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join("、")),
            );
        }

        c
    }

    /// 存配方前脱敏：清空三类密码，返回脱敏后的 spec 与"填过哪些"的标记
    pub fn sanitized_for_recipe(&self) -> (BuildSpec, SecretFlags) {
        let flags = SecretFlags {
            pppoe_password: !self.pppoe.password.is_empty(),
            wifi_key: !self.wifi.key.is_empty(),
            root_password: !self.root_password.is_empty(),
        };
        let mut s = self.clone();
        s.pppoe.password = String::new();
        s.wifi.key = String::new();
        s.root_password = String::new();
        (s, flags)
    }

    /// 给前端展示/写日志用的摘要，密码一律打码
    pub fn redacted_summary(&self) -> serde_json::Value {
        serde_json::json!({
            "version": self.version,
            "target": self.target,
            "subtarget": self.subtarget,
            "profile_key": self.profile_key,
            "packages": self.packages,
            "thirdparty": self.thirdparty.iter().map(|t| serde_json::json!({
                "name": t.name, "url": t.url, "note": t.note
            })).collect::<Vec<_>>(),
            "pppoe": {
                "enabled": self.pppoe.enabled,
                "username": self.pppoe.username,
                "password": mask(self.pppoe.password.is_empty()),
            },
            "lan_ip": self.lan_ip,
            "hostname": self.hostname,
            "wifi": {
                "ssid": self.wifi.ssid,
                "encrypted": !self.wifi.key.is_empty(),
                "key": mask(self.wifi.key.is_empty()),
            },
            "root_password_set": !self.root_password.is_empty(),
            "ipv6": self.ipv6,
        })
    }
}

fn mask(empty: bool) -> &'static str {
    if empty {
        ""
    } else {
        "***"
    }
}

/// x.y.z
fn is_plain_version(v: &str) -> bool {
    crate::meta::dirindex::is_release_dir_name(v)
}

/// 点分四段、每段 0~255。故意不用 `Ipv4Addr::parse`：它接受 `1` 这种"单段等于 32 位整数"的写法，
/// 而固件里 network 配置需要的是严格四段形式。
pub fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.len() <= 3
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().map(|n| n <= 255).unwrap_or(false)
        })
}

/// 主机名：字母数字与连字符，不以连字符开头/结尾，≤64
fn is_hostname(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// 单引号安全包裹，供 P2 生成 uci-defaults 脚本时使用。
///
/// 为什么必须有它：PPPoE 密码、root 密码、WiFi 密钥里出现 `$`、反引号、单引号、空格时，
/// 直接拼进 shell 会被解释成变量替换或命令替换。现象是"密码看起来填对了但设备上一律拨号失败/登录不上"，
/// 而且构建过程完全正常，非常难查。
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_spec() -> BuildSpec {
        BuildSpec {
            version: "24.10.7".into(),
            target: "ath79".into(),
            subtarget: "generic".into(),
            profile_key: "tplink_archer-c7-v2".into(),
            lan_ip: "192.168.1.1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn defaults_are_valid() {
        let c = ok_spec().check();
        assert!(c.is_valid(), "默认配置不该报错：{:?}", c.errors);
        assert_eq!(DEFAULT_LAN_IP, "192.168.1.1");
    }

    #[test]
    fn all_problems_returned_at_once() {
        let mut s = ok_spec();
        s.lan_ip = "192.168.1.999".into();
        s.profile_key = String::new();
        s.wifi.key = "123".into();
        let c = s.check();
        assert_eq!(c.errors.len(), 3, "三项错要一次报全：{:?}", c.errors);
        assert!(c.errors.iter().any(|e| e.field == "lan_ip"));
        assert!(c.errors.iter().any(|e| e.field == "profile_key"));
        assert!(c.errors.iter().any(|e| e.code == "psk_too_short"));
    }

    #[test]
    fn thirdparty_name_without_url_is_error() {
        let mut s = ok_spec();
        s.thirdparty.push(ThirdParty {
            name: "mihomo".into(),
            url: String::new(),
            note: String::new(),
        });
        let c = s.check();
        assert!(
            c.errors.iter().any(|e| e.code == "url_required"),
            "{:?}",
            c.errors
        );
    }

    /// 地址“根本不是个文件”要在提交时就拒（实测 2026-11-30 有人填了目录/发布页）。
    /// 不拦的话：排队 → 下载 → 跑一分多钟才在 repo 阶段报 `repo_bad_url`，日志里看不出是地址填错。
    #[test]
    fn thirdparty_directory_or_release_page_is_rejected_at_submit() {
        for (url, want_code) in [
            ("https://downloads.example.com/packages/", "bad_url_shape"),
            ("https://github.com/ddosify/ddns-go/releases", "unsupported_suffix"),
            ("https://downloads.example.com", "bad_url_shape"),
            ("https://x.example.com/tool.exe", "unsupported_suffix"),
        ] {
            let mut s = ok_spec();
            s.thirdparty.push(ThirdParty {
                name: "ddns-go".into(),
                url: url.into(),
                note: String::new(),
            });
            let c = s.check();
            let hit = c.errors.iter().find(|e| e.field == "thirdparty[0].url");
            let Some(e) = hit else {
                panic!("{url} 应该被拒，实际 errors={:?}", c.errors);
            };
            assert_eq!(e.code, want_code, "{url} → {:?}", e);
            // 报错要能告诉用户“该填成什么样”，而不是只说“不对”
            assert!(e.message.contains("releases/download"), "{url} 的报错缺直链示例：{}", e.message);
        }
    }

    /// 真直链不能误拒：归档和带 query 的地址都是实际用法。
    #[test]
    fn thirdparty_direct_links_still_pass() {
        for url in [
            "https://github.com/x/y/releases/download/v1.7.7/luci-app-ddns-go_1.7.7_aarch64_cortex-a53.apk",
            "http://host/htop_3.3_mips_24kc.ipk",
            "https://host/files.tar.gz?token=abc",
        ] {
            let mut s = ok_spec();
            s.thirdparty.push(ThirdParty {
                name: String::new(),
                url: url.into(),
                note: String::new(),
            });
            let c = s.check();
            assert!(c.is_valid(), "{url} 不该报错：{:?}", c.errors);
        }
    }

    #[test]
    fn ipv4_and_hostname_rules() {
        for ok in ["192.168.1.1", "10.0.0.255", "0.0.0.0"] {
            assert!(is_ipv4(ok), "{ok} 应合法");
        }
        for bad in [
            "192.168.1",
            "192.168.1.1.1",
            "192.168.1.256",
            "abc",
            "",
            "1.2.3.04x",
        ] {
            assert!(!is_ipv4(bad), "{bad} 应被拒");
        }
        assert!(is_hostname("my-router"));
        assert!(!is_hostname("-lead"));
        assert!(!is_hostname("has space"));
        assert!(!is_hostname("a;b"));
    }

    #[test]
    fn recipe_sanitize_removes_every_secret() {
        let mut s = ok_spec();
        s.pppoe = Pppoe {
            enabled: true,
            username: "宽带账号".into(),
            password: "拨号口令".into(),
        };
        s.wifi = Wifi {
            ssid: "MyHome".into(),
            key: "wifi密码12345".into(),
        };
        s.root_password = "路由器口令".into();

        let (clean, flags) = s.sanitized_for_recipe();
        let json = serde_json::to_string(&clean).unwrap();
        for secret in ["拨号口令", "wifi密码12345", "路由器口令"] {
            assert!(!json.contains(secret), "配方 JSON 里泄漏了 {secret}");
        }
        // 非敏感项必须原样保留，否则配方套用就没意义了
        assert_eq!(clean.pppoe.username, "宽带账号");
        assert_eq!(clean.wifi.ssid, "MyHome");
        assert!(clean.pppoe.enabled);
        assert!(flags.pppoe_password && flags.wifi_key && flags.root_password);
    }

    #[test]
    fn summary_never_contains_plaintext() {
        let mut s = ok_spec();
        s.root_password = "sesame".into();
        let v = serde_json::to_string(&s.redacted_summary()).unwrap();
        assert!(!v.contains("sesame"));
        assert!(v.contains("\"root_password_set\":true"));
    }

    #[test]
    fn sh_quote_survives_shell_metacharacters() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("p$ss"), "'p$ss'");
        assert_eq!(sh_quote("a`id`b"), "'a`id`b'");
        // 单引号没法在单引号里转义，标准做法是 结束-转义-重开
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        // 双引号/反斜杠在单引号内是普通字符，不能再转义（转义了就会变成密码的一部分）
        assert_eq!(sh_quote(r#"a"b\c"#), r#"'a"b\c'"#);
    }

    #[test]
    fn missing_ipv6_field_defaults_to_on() {
        // 前端只递必填字段时，IPv6 仍必须是勾选（与 Default 路径一致）
        let s: BuildSpec =
            serde_json::from_str(r#"{"version":"24.10.7","profile_key":"x"}"#).unwrap();
        assert!(s.ipv6);
        assert_eq!(s.lan_ip, DEFAULT_LAN_IP);
        assert!(!s.pppoe.enabled, "PPPoE 默认关闭");
        assert!(s.wifi.ssid.is_empty() && s.root_password.is_empty());
    }

    #[test]
    fn spec_roundtrips_through_json() {
        let mut s = ok_spec();
        s.packages = vec!["curl".into(), "htop".into()];
        let text = serde_json::to_string(&s).unwrap();
        let back: BuildSpec = serde_json::from_str(&text).unwrap();
        assert_eq!(back.packages, s.packages);
        assert!(back.ipv6, "ipv6 默认必须是勾选");
        assert_eq!(back.lan_ip, DEFAULT_LAN_IP);
    }
}
