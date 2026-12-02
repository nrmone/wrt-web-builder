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
    /// 镜像格式（第 6 步）。构建时写进 ImageBuilder 根目录的 `.config`，见 [`crate::build::imagefmt`]。
    /// `#[serde(default = ...)]` 而不是 `default`：老配方/老草稿里整个字段缺失时取 [`ImageFormats::default`]，
    /// 字段在但少某个 key 时取该 key 自己的默认（两处必须一致，见 [`ImageFormats`] 的注释）。
    #[serde(default = "default_image_formats")]
    pub image_formats: ImageFormats,
}

fn default_image_formats() -> ImageFormats {
    ImageFormats::default()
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
            image_formats: ImageFormats::default(),
        }
    }
}

/// 镜像格式开关。**字段名 = ImageBuilder 里那个 Kconfig 符号去掉开头 `CONFIG_` 后小写**，
/// 这样符号名可以由字段名机械推出来（见 [`crate::build::imagefmt::FORMATS`]），不会出现
/// “前端叫 ext4、后端叫 TARGET_ROOTFS_EXT4FS、写进 .config 又是另一个名字”的三份漂移。
///
/// 只有“选/不选”两个状态，落到 `.config` 上是两形：启用 → `CONFIG_X=y`；
/// 不选 → `# CONFIG_X is not set`。**绝不写 `=n`**：`include/image.mk:343` 的
/// `ifdef CONFIG_TARGET_ROOTFS_TARGZ` 只判“定义且非空”，`TARGZ=n` 反而会把 targz 生成出来。
///
/// 分两组，每组至少选一个（[`BuildSpec::check`] 里拦）：
/// - 引导（boot）：`grub_images` / `grub_efi_images`，默认全选；
/// - 格式（rootfs/虚拟盘/iso）：其余八个，默认只选 squashfs。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageFormats {
    /// `CONFIG_GRUB_IMAGES`：BIOS 引导的整盘镜像（x86）
    #[serde(default = "const_true")]
    pub grub_images: bool,
    /// `CONFIG_GRUB_EFI_IMAGES`：UEFI 引导的整盘镜像
    #[serde(default = "const_true")]
    pub grub_efi_images: bool,
    /// `CONFIG_ISO_IMAGES`
    #[serde(default)]
    pub iso_images: bool,
    /// `CONFIG_QCOW2_IMAGES`
    #[serde(default)]
    pub qcow2_images: bool,
    /// `CONFIG_VDI_IMAGES`
    #[serde(default)]
    pub vdi_images: bool,
    /// `CONFIG_VMDK_IMAGES`
    #[serde(default)]
    pub vmdk_images: bool,
    /// `CONFIG_VHDX_IMAGES`
    #[serde(default)]
    pub vhdx_images: bool,
    /// `CONFIG_TARGET_ROOTFS_SQUASHFS`
    #[serde(default = "const_true")]
    pub target_rootfs_squashfs: bool,
    /// `CONFIG_TARGET_ROOTFS_EXT4FS`
    #[serde(default)]
    pub target_rootfs_ext4fs: bool,
    /// `CONFIG_TARGET_ROOTFS_TARGZ`
    #[serde(default)]
    pub target_rootfs_targz: bool,
}

/// 默认值（产品上定的）：引导两项都开、格式组只开 squashfs。
/// 这也是老配方/老草稿缺字段时的兼容值 —— 必须和上面每个字段的 `serde(default = ...)` 一致。
impl Default for ImageFormats {
    fn default() -> Self {
        Self {
            grub_images: true,
            grub_efi_images: true,
            iso_images: false,
            qcow2_images: false,
            vdi_images: false,
            vmdk_images: false,
            vhdx_images: false,
            target_rootfs_squashfs: true,
            target_rootfs_ext4fs: false,
            target_rootfs_targz: false,
        }
    }
}

fn const_true() -> bool {
    true
}

/// 一条第三方包来源（一个下载地址 + 可选的“只装这几个包”）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThirdParty {
    /// 显示名：只用来在日志里认出是哪一条（`处理「xxx」`），不参与装哪些包
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    /// “包名”那一格：用户原样填的文本（多个用空格或逗号分隔），解析规则只有一份，
    /// 在 [`crate::build::repo::parse_name_filter`]。
    /// 为什么存文本而不是数组：前端输入框就是这一格文本；前端自己切一份、后端再切一份，
    /// 早晚会出现“前端按空格切、后端按逗号切”的漂移 —— 漂移的后果是页面上看着合法、
    /// 构建时却说包名不存在。
    /// 留空 = 这个来源扫到的包全装（见 `内部设计记录 04` §4.6）。
    #[serde(default)]
    pub packages: String,
    /// 老数据里的备注：界面上已经没这个框了（换成“包名”），但字段留着 ——
    /// 删掉的话，从旧配方/旧草稿另存一次构建就会把当时的备注静默丢掉。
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

        // 镜像格式：两组各自“不能一个都不选”。不拦的后果不是“少一个文件”而是干不出可用的固件：
        // 引导组全关时 x86 上 combined/ISO/qcow2/vdi/vmdk/vhdx 全不产（二级门）；
        // 格式组全关时 rootfs 一种文件系统都不编，现象是 `make image` 挂在 install-images 或产出一个刷不进的镜像。
        // 引导组只要选了一项，x86 的二级门（`IMAGES-$(CONFIG_GRUB_IMAGES)` /
        // `IMAGES-$(CONFIG_GRUB_EFI_IMAGES)`）就至少有一条路，所以不需要对 iso/qcow2/…再单独告警。
        let f = &self.image_formats;
        if !f.grub_images && !f.grub_efi_images {
            err(
                "image_formats.boot",
                "image_format_group_empty",
                "引导镜像至少要选一个（GRUB / GRUB EFI）：两个都不选时，x86 上的整盘镜像、ISO、qcow2/vdi/vmdk/vhdx 全都不会产出".into(),
            );
        }
        if !(f.iso_images
            || f.qcow2_images
            || f.vdi_images
            || f.vmdk_images
            || f.vhdx_images
            || f.target_rootfs_squashfs
            || f.target_rootfs_ext4fs
            || f.target_rootfs_targz)
        {
            err(
                "image_formats.rootfs",
                "image_format_group_empty",
                "镜像格式至少要选一个（squashfs / ext4 / targz / iso / qcow2 / vdi / vmdk / vhdx）：一个都不选就没有任何根文件系统，固件刷不进".into(),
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
            if (!name.is_empty() || !tp.packages.trim().is_empty()) && url.is_empty() {
                err(
                    &format!("thirdparty[{i}].url"),
                    "url_required",
                    format!(
                        "填了第三方包的{}就必须填下载地址（只支持 .ipk/.apk/.tar.gz/.tgz/.zip）",
                        if name.is_empty() { "包名" } else { "显示名/包名" }
                    ),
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
            // “包名”填得对不对，提交时就按构建期同一套规则判（见 repo::name_filter_issue）。
            // 不拦的后果：这条记录会走完整条流水线（下载几十 MB、解压、跑 make image），
            // 最后才在“第三方包”阶段以 repo_package_not_found 失败，日志里看不出是拼错。
            if let Some(bad) = crate::build::repo::name_filter_issue(&tp.packages) {
                err(&format!("thirdparty[{i}].packages"), "invalid_package_name", bad);
            }
            if name.is_empty() && url.is_empty() && tp.packages.trim().is_empty() {
                c.warnings.push(Problem {
                    field: format!("thirdparty[{i}]"),
                    code: "empty_entry",
                    message: "有一条第三方包记录的显示名、包名和地址都是空的，会被忽略".into(),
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
                "name": t.name, "url": t.url, "packages": t.packages, "note": t.note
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
            // 不是秘密：直接原样带上，历史详情与日志就能说清“那次到底出了哪些格式”
            "image_formats": self.image_formats,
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
            ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
            });
            let c = s.check();
            assert!(c.is_valid(), "{url} 不该报错：{:?}", c.errors);
        }
    }

    /// “包名”里有不支持的字符（多半是顺手打了中文或全角逗号）→ 提交时就拒。
    #[test]
    fn thirdparty_bad_package_name_is_rejected_at_submit() {
        for raw in ["nikki 我的包", "luci-app-nikki!", "-htop"] {
            let mut s = ok_spec();
            s.thirdparty.push(ThirdParty {
                url: "https://host/nikki_x86_64-openwrt-25.12.tar.gz".into(),
                packages: raw.into(),
                ..Default::default()
            });
            let c = s.check();
            let hit = c.errors.iter().find(|e| e.field == "thirdparty[0].packages");
            let Some(e) = hit else {
                panic!("{raw} 应该被拒，实际 errors={:?}", c.errors);
            };
            assert_eq!(e.code, "invalid_package_name", "{raw} → {e:?}");
        }
    }

    /// 正常填法（空格分隔、逗号分隔、留空）不能被误拦。
    #[test]
    fn thirdparty_package_name_filter_accepts_normal_input() {
        for raw in [
            "",
            "nikki luci-app-nikki luci-i18n-nikki-zh-cn",
            "nikki,luci-app-nikki，luci-i18n-nikki-zh-cn",
        ] {
            let mut s = ok_spec();
            s.thirdparty.push(ThirdParty {
                url: "https://host/nikki_x86_64-openwrt-25.12.tar.gz".into(),
                packages: raw.into(),
                ..Default::default()
            });
            let c = s.check();
            assert!(c.is_valid(), "“{raw}” 不该报错：{:?}", c.errors);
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

    /// 老配方/老草稿里没有 `image_formats`：必须落回与新建时完全一样的默认（组 A 全选、组 B 只 squashfs）。
    /// 不一致的话现象是“同一个旧配方，套用后镜像格式和新建时不同”，而且没人会发现。
    #[test]
    fn image_formats_default_when_field_missing() {
        let s: BuildSpec =
            serde_json::from_str(r#"{"version":"24.10.7","profile_key":"x"}"#).unwrap();
        assert_eq!(s.image_formats.grub_images, ImageFormats::default().grub_images);
        assert!(s.image_formats.grub_efi_images, "引导默认两项都开");
        assert!(s.image_formats.target_rootfs_squashfs, "格式默认只开 squashfs");
        assert!(
            !s.image_formats.target_rootfs_ext4fs && !s.image_formats.vdi_images,
            "其余默认关：{:?}",
            s.image_formats
        );
    }

    /// `Default` 与逐字段的 `serde(default = ...)` 必须同一套值：两处各写一份就会漂移。
    #[test]
    fn image_formats_serde_defaults_match_default() {
        let from_empty: ImageFormats = serde_json::from_str("{}").unwrap();
        let d = ImageFormats::default();
        assert_eq!(
            serde_json::to_string(&from_empty).unwrap(),
            serde_json::to_string(&d).unwrap()
        );
    }

    /// 两组都不能空。两组都空时要一次报两条（跟“三项错一次报全”同一条约定）。
    #[test]
    fn image_format_groups_cannot_be_empty() {
        let mut s = ok_spec();
        s.image_formats.grub_images = false;
        s.image_formats.grub_efi_images = false;
        let c = s.check();
        let boot = c.errors.iter().find(|e| e.field == "image_formats.boot");
        assert!(boot.is_some(), "引导组全关必须报错：{:?}", c.errors);
        assert_eq!(boot.unwrap().code, "image_format_group_empty");

        let mut s2 = ok_spec();
        s2.image_formats.target_rootfs_squashfs = false;
        let c2 = s2.check();
        let root = c2.errors.iter().find(|e| e.field == "image_formats.rootfs");
        assert!(
            root.is_some(),
            "默认只勾了 squashfs，把它取消就是格式组全空，应该报错：{:?}",
            c2.errors
        );
        assert_eq!(root.unwrap().code, "image_format_group_empty");

        let mut s3 = ok_spec();
        s3.image_formats = ImageFormats {
            grub_images: false,
            grub_efi_images: false,
            target_rootfs_squashfs: false,
            ..ImageFormats::default()
        };
        let both = s3.check();
        let hits: Vec<_> = both
            .errors
            .iter()
            .filter(|e| e.code == "image_format_group_empty")
            .collect();
        assert_eq!(hits.len(), 2, "两组都空要一次报两条：{:?}", both.errors);
    }

    /// 只选一项引导（例如只留 EFI）是合法的：x86 的二级门还剩 `combined-efi.*` 这条路。
    #[test]
    fn single_boot_option_is_enough() {
        let mut s = ok_spec();
        s.image_formats.grub_images = false;
        assert!(s.check().is_valid(), "只留 GRUB EFI 应该能提交：{:?}", s.check().errors);
    }

    /// 镜像格式不是秘密，必须原样进摘要（历史页要说清“那次出了哪些格式”）。
    #[test]
    fn summary_carries_image_formats() {
        let mut s = ok_spec();
        s.image_formats.vdi_images = true;
        let v = serde_json::to_string(&s.redacted_summary()).unwrap();
        assert!(v.contains("\"image_formats\""), "{v}");
        assert!(v.contains("\"vdi_images\":true"), "{v}");
    }

    #[test]
    fn spec_roundtrips_through_json() {
        let mut s = ok_spec();
        s.packages = vec!["curl".into(), "htop".into()];
        let text = serde_json::to_string(&s).unwrap();
        let back: BuildSpec = serde_json::from_str(&text).unwrap();
        assert_eq!(back.packages, s.packages);
        assert!(back.ipv6, "ipv6 默认必须是勾选");
        assert_eq!(
            serde_json::to_string(&back.image_formats).unwrap(),
            serde_json::to_string(&s.image_formats).unwrap(),
            "镜像格式必须原样往回传"
        );
        assert_eq!(back.lan_ip, DEFAULT_LAN_IP);
    }
}
