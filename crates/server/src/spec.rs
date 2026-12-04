//! 构建配置（spec）。
//!
//! **配方（recipe）与构建提交共用这一个结构**：`recipes.spec_json` 与 `builds.spec_json`
//! 存的是同一份 JSON。好处是"从构建历史另存为配方"= 复制 + 起名字，不存在两套字段映射漂移的问题。
//!
//! 安全约束（内部需求记录 01 §5.1）：配方**默认不含任何密码**。存配方前必须过 [`BuildSpec::sanitize_for_recipe`]，
//! 它会清空 PPPoE 口令、root 口令，并把"原本填过哪些"记到 [`SecretFlags`] 里，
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
    /// 第三方包下载缓存的总开关（页面上那张卡片顶部的勾选框）。
    ///
    /// `false`（默认）= 命中 `<workdir>/repo-cache/` 就直接用缓存里的文件，不重新下载；
    /// `true` = 本次**不读**缓存、每条来源都重下（下到的新文件仍然写回缓存，下次继续省时间）。
    ///
    /// 为什么不做自动失效探测（HEAD / If-Modified-Since / 比上游索引）：那会给每条来源多加
    /// 一轮网络往返，还多一套挂法（GitHub 对 HEAD 限流、CDN 不返 Last-Modified、代理缓存撒谎），
    /// 换来的是“偶尔能发现上游换了文件”。而现在日志与摘要里会直接写出命中文件的
    /// sha256 与缓存时间 —— “这版是不是我要的那版”由人看一眼更可靠。
    #[serde(default)]
    pub thirdparty_refresh: bool,
    #[serde(default)]
    pub pppoe: Pppoe,
    #[serde(default = "default_lan_ip")]
    pub lan_ip: String,
    #[serde(default)]
    pub hostname: String,
    /// root 密码明文（只在内存与构建临时文件里存在；配方里会被清掉，DB 里只存 crypt 哈希）
    #[serde(default)]
    pub root_password: String,
    /// 「保留 IPv6」。**`true`（默认）= 不碰官方默认配置，IPv6 照常下发**；
    /// `false` = **彻底禁用**（uci 语义层删 ip6assign/ula_prefix + 各段停用，
    /// 加上设备层 `option ipv6 '0'` 让 netifd 把每个网口 disable_ipv6 写成 1，
    /// 连 link-local 都不配；边界与机制见 `build::overlay` 的 `ipv6_off` 段注释）。
    /// UI 开关方向与此字段完全一致（开=保留=`ipv6: true`），**没有任何取反**，
    /// 下一个改这里的人别顺手反方向。
    #[serde(default = "default_true")]
    pub ipv6: bool,
    /// 镜像格式（第 7 步）。构建时写进 ImageBuilder 根目录的 `.config`，见 [`crate::build::imagefmt`]。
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

/// 手写默认值（不用 `#[derive(Default)]`）：需求里“「保留 IPv6」默认开（`ipv6: true`）”“LAN IP 默认 192.168.1.1”，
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
            thirdparty_refresh: false,
            pppoe: Pppoe::default(),
            lan_ip: DEFAULT_LAN_IP.to_string(),
            hostname: String::new(),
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
///
/// 除了十个开关，这里还有一个磁盘几何参数 [`ImageFormats::target_rootfs_partsizes`]（三态，见其注释）。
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
    /// `CONFIG_TARGET_ROOTFS_PARTSIZE`：root 分区 / ext4 镜像的大小（MiB，整型）。
    ///
    /// **三态**（与界面上那个启用/禁用滑块一一对应）：
    /// - `Some(n)` = 覆盖成 n：写 `.config` 时要删掉机型自带那一行，换成块内的 `=n`；
    /// - `None`（前端 `null`）= 不覆盖，沿随机型官方 `.config` 里的值（一行都不动）。
    ///
    /// 为什么不是一个 `bool` + 一个 `u32` 两个字段：那样能存出“开关开着但值还是上次那个没用的数字”
    /// 这种漂移组合，而 `Option` 一个字段就把三态说清了。
    /// 缺省按 `Some(300)` 补（老配方/老草稿没有这个 key 时），与页面上写的默认值一致。
    ///
    /// 哪些格式会用到它见 [`crate::build::imagefmt::PARTSIZE_CONSUMERS`]：qcow2/vdi/vmdk/vhdx/squashfs/ext4 用，
    /// ISO 与 targz 不用（所以只勾这两个时这个值会被忽略）。
    #[serde(default = "const_rootfs_partsize")]
    pub target_rootfs_partsizes: Option<u32>,
}

/// 根分区大小的默认值（MiB）：官方镜像用的就是这个数 —— 上游 Kconfig 里 `default 300 if BUILDBOT`
/// （非 BUILDBOT 默认 160），官方 x86-64 25.12.2 ImageBuilder 的 `.config` 实测也是 300。
/// 兼作「机型 `.config` 里没有这个符号行、而勾了 ext4」时的安全网值（机制见 [`crate::build::imagefmt`]）。
pub const ROOTFS_PARTSIZE_DEFAULT: u32 = 300;

/// 下限：上游非 BUILDBOT 默认就是 160。再往下会撞上“构建期失败而不是人话”的区域：
/// 实测官方默认包集在 `make_ext4fs -l` 下 32 MiB 直接 `out of space?`，64 MiB 能过但 inode 只剩 ~2500 个。
pub const ROOTFS_PARTSIZE_MIN: u32 = 160;

/// 上限：Kconfig 本身没有 `range`，不设限的话填 100000 也**构建成功**（产物是稀疏文件），
/// 要到虚拟机里才发现盘离谱（MBR 分区表 >2 TiB 实际不可用）。8192 MiB 对软路由绰绰有余，
/// 又能挡住“少打一个 0”这类误操作。
pub const ROOTFS_PARTSIZE_MAX: u32 = 8192;

/// 默认值（产品上定的）：引导两项都开、格式组只开 squashfs、根分区大小默认 300 MiB（开覆盖）。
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
            target_rootfs_partsizes: Some(ROOTFS_PARTSIZE_DEFAULT),
        }
    }
}

fn const_true() -> bool {
    true
}

/// 与 [`ImageFormats::default`] 里的同一份默认值（serde 与 Default 两处必须一致）。
fn const_rootfs_partsize() -> Option<u32> {
    Some(ROOTFS_PARTSIZE_DEFAULT)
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

/// 配方里"原本填过哪些敏感项"的标记，用于应用配方时提示补填。
///
/// 老配方 / 老构建的 `secret_flags` JSON 里可能还带着 `wifi_key: true`（无线配置已下线）：
/// 这个结构没有 `deny_unknown_fields`，serde 直接忽略未知键 —— 所以不需要数据库迁移，
/// 读老数据也不会报错（代价是"那次设过 WiFi 密钥"这件事在 UI 上查不到了）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecretFlags {
    #[serde(default)]
    pub pppoe_password: bool,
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

/// 引导组报错的文案：按机型说清“哪个开关在这个机型上有效、不选会少什么”。
/// code 仍是 `image_format_group_empty`（不改 code，免得前端/e2e/历史数据对不上），
/// 只有 message 随机型变。
fn boot_group_message(target: &str, gating: &[&'static str]) -> String {
    match target {
        "x86" => "引导镜像至少要选一个（GRUB / GRUB EFI）：两个都不选时，x86 上的整盘镜像、ISO、qcow2/vdi/vmdk/vhdx 全都不会产出".into(),
        "loongarch64" => "loongarch64 上只有 UEFI 引导开关（CONFIG_GRUB_EFI_IMAGES）有效：BIOS 那个开关这个机型根本没有，而 UEFI 一关，它唯一的整盘镜像 *-combined-efi.img(.gz) 就不产出 —— 剩下的裸 rootfs 不能引导，而 make 会正常退出 0".into(),
        other => {
            let symbols: Vec<&str> = gating
                .iter()
                .map(|fl| {
                    crate::build::imagefmt::FORMATS
                        .iter()
                        .find(|d| d.field == *fl)
                        .map(|d| d.symbol)
                        .unwrap_or(*fl)
                })
                .collect();
            format!(
                "{other} 上引导镜像至少要选一个（本机型有效的引导开关：{}）：都不选就没有可引导的整盘镜像",
                symbols.join(" / ")
            )
        }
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

        // 镜像格式：两组各自“不能一个都不选”，但**引导组只在门控产物的机型上判**。
        // 格式组全关时 rootfs 一种文件系统都不编，现象是 `make image` 挂在 install-images 或
        // 产出一个刷不进的镜像 —— 那一条与 target 无关，保持无条件。
        //
        // 引导组按机型的有效开关集合判（依据见 `build::imagefmt::BootEffect` 的源码行号）：
        // - x86：两个都门控 combined/ISO/虚拟盘 → 都不选报错（话术不变）；
        // - loongarch64：只有 UEFI 门控（BIOS 符号这个机型根本没有）→ 只勾 BIOS 也报错。
        //   不拦的后果不是“少一个文件”而是拿不到可引导固件：官方唯一的整盘镜像
        //   `*-combined-efi.img(.gz)` 不产，只剩裸 rootfs，而 make **退出码 0**
        //   （25.12.2 loongarch64/generic 真机实测：succeeded + `disabled_by_choice`）；
        // - armsr / 所有路由器：有效集合为空 → 这一组不校验。怎么勾都不改变产物
        //   （armsr 的 `combined-efi.img` 走 `IMAGES-y` 无条件；路由器上符号不存在），
        //   拦下来只会挡住一个本来能出固件的配置。
        // 引导组只要选中了有效集合里的一项，二级门就至少有一条路，不需要对 iso/qcow2/…再单独告警。
        let f = &self.image_formats;
        let gating = crate::build::imagefmt::boot_gating_fields(&self.target);
        if !gating.is_empty() && !gating.iter().any(|fl| crate::build::imagefmt::flag(f, fl)) {
            err(
                "image_formats.boot",
                "image_format_group_empty",
                boot_group_message(&self.target, &gating),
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

        // 「根文件系统底盘」门（机制与上游 Kconfig 依赖见 `build::imagefmt` 的底盘一节）：
        // ISO / qcow2 / vdi / vmdk / vhdx 与本机型的整盘引导都不是独立产物，
        // squashfs / ext4 一档都不勾时必然零产物，而 `make image` 退出码 0。
        // 不拦的现场（b20261204-102121-a8717d）：页面「校验通过」、构建报成功，
        // 产物只有 kernel.bin / manifest / bom / sha256sums —— 跑完 10 分钟才发现没有任何固件。
        // **不自动替用户补勾**（与无效引导开关只置灰不改 spec 同一做法）：静默改写会出现
        // “我没动过配方，勾怎么变了”。
        // field 复用 `image_formats.rootfs`：前端错误挂在「镜像格式」分组下（面板无需改）；
        // 两条规则在前端按 field 建 Map，同 field 只会显示一条，这里刻意保持互斥的常见形态
        // （勾了派生格式就不会触发上面的空组）。
        if crate::build::imagefmt::needs_rootfs_base(f, &self.target) {
            err(
                "image_formats.rootfs",
                "image_format_needs_rootfs",
                crate::build::imagefmt::NEEDS_ROOTFS_MESSAGE.into(),
            );
        }

        // 根分区大小（第 7 步的尺寸框）：只对「开覆盖」（Some）校范围，`None` = 不覆盖、不报错。
        // 为什么必须在这里而不只在前端拦（两类实测过的坑）：
        // - 0 / 空：`ptgen: Invalid size in partition 1!` + `make_ext4fs: Need size of filesystem`，
        //   构建期失败但报错完全不指向「你填小了」；
        // - 负数：`ptgen` 根本不报错，尺寸无符号回绕成天文数字，**构建会成功**，
        //   你要到虚拟机里才发现盘不对 —— 这种只有提交时拦得住。
        if let Some(n) = f.target_rootfs_partsizes {
            if !(ROOTFS_PARTSIZE_MIN..=ROOTFS_PARTSIZE_MAX).contains(&n) {
                err(
                    "image_formats.target_rootfs_partsizes",
                    "rootfs_partsize_range",
                    format!(
                        "启用覆盖时根分区大小必须是 {}–{} 之间的整数（MiB），默认 {}：现在填的是 {n}（清空或非数字按 0 处理）。\n填太小：构建期直接 `make_ext4fs … out of space?`（官方默认包集实测 32 MiB 就装不下）；\n不拦超大值：构建会成功、但虚拟机里的盘大得不对劲（MBR 分区表 >2 TiB 实际不可用）。\n想沿用官方尺寸就把这个选项关掉（不覆盖）",
                        ROOTFS_PARTSIZE_MIN, ROOTFS_PARTSIZE_MAX, ROOTFS_PARTSIZE_DEFAULT
                    ),
                );
            }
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

    /// 存配方前脱敏：清空两类口令（root、PPPoE），返回脱敏后的 spec 与"填过哪些"的标记
    pub fn sanitized_for_recipe(&self) -> (BuildSpec, SecretFlags) {
        let flags = SecretFlags {
            pppoe_password: !self.pppoe.password.is_empty(),
            root_password: !self.root_password.is_empty(),
        };
        let mut s = self.clone();
        s.pppoe.password = String::new();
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
/// 为什么必须有它：PPPoE 口令、root 口令里出现 `$`、反引号、单引号、空格时，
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
        s.hostname = "bad host".into();
        let c = s.check();
        assert_eq!(c.errors.len(), 3, "三项错要一次报全：{:?}", c.errors);
        assert!(c.errors.iter().any(|e| e.field == "lan_ip"));
        assert!(c.errors.iter().any(|e| e.field == "profile_key"));
        assert!(c.errors.iter().any(|e| e.code == "invalid_hostname"));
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
        s.root_password = "路由器口令".into();

        let (clean, flags) = s.sanitized_for_recipe();
        let json = serde_json::to_string(&clean).unwrap();
        for secret in ["拨号口令", "路由器口令"] {
            assert!(!json.contains(secret), "配方 JSON 里泄漏了 {secret}");
        }
        // 非敏感项必须原样保留，否则配方套用就没意义了
        assert_eq!(clean.pppoe.username, "宽带账号");
        assert!(clean.pppoe.enabled);
        assert!(flags.pppoe_password && flags.root_password);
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
        assert!(s.root_password.is_empty());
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
        // 老配方没这个 key → 按页面默认（开覆盖 + 300）补，绝不能因为缺字段就变成「不覆盖」
        assert_eq!(
            s.image_formats.target_rootfs_partsizes,
            Some(ROOTFS_PARTSIZE_DEFAULT),
            "老 spec 缺 target_rootfs_partsizes 必须落回默认 300：{:?}",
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

    /// 两组都不能空。引导组只在**有门控的机型**上才算空错（x86 两个都门控；
    /// loongarch64 只有 EFI；armsr 与路由器根本不门控，见 `boot_group_is_validated_only_where_it_gates`）。
    /// 两组都空时要一次报两条（跟“三项错一次报全”同一条约定）。
    #[test]
    fn image_format_groups_cannot_be_empty() {
        let mut s = ok_spec();
        s.target = "x86".into();
        s.image_formats.grub_images = false;
        s.image_formats.grub_efi_images = false;
        let c = s.check();
        let boot = c.errors.iter().find(|e| e.field == "image_formats.boot");
        assert!(boot.is_some(), "x86 上引导组全关必须报错：{:?}", c.errors);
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
        s3.target = "x86".into();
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
        s.target = "x86".into();
        s.image_formats.grub_images = false;
        assert!(s.check().is_valid(), "只留 GRUB EFI 应该能提交：{:?}", s.check().errors);
    }

    /// 「勾了派生格式/真门控引导却没勾 squashfs/ext4 底盘」= 必然零产物，提交时就打回。
    /// 三条用例钉死（机制见 `build::imagefmt` 底盘一节，现场见构建 b20261204-102121-a8717d）：
    /// 1. 线上那次原样构造（x86/64/generic + `grub_efi`+`vmdk`，`partsize=512`）→ 必须 error 且 code 正确；
    /// 2. 同一份补上 `target_rootfs_ext4fs=true` → 0 条（这就是给用户的修法）；
    /// 3. ath79 只勾 `targz`（引导开关在该机型是空操作、targz 不算派生）→ 0 条，不误伤。
    #[test]
    fn derived_format_without_rootfs_base_is_rejected_at_submit() {
        let mut s = ok_spec();
        s.target = "x86".into();
        s.subtarget = "64".into();
        s.profile_key = "generic".into();
        s.image_formats = ImageFormats {
            grub_images: false,
            grub_efi_images: true,
            vmdk_images: true,
            target_rootfs_squashfs: false,
            target_rootfs_partsizes: Some(512),
            ..Default::default()
        };
        let c = s.check();
        let hit = c.errors.iter().find(|e| e.code == "image_format_needs_rootfs");
        let Some(e) = hit else {
            panic!("vmdk 无底盘必须被打回，实际 errors={:?}", c.errors);
        };
        assert_eq!(e.field, "image_formats.rootfs", "错误要挂在「镜像格式」分组下");
        for frag in ["squashfs", "ext4", "rootfs.tar.gz"] {
            assert!(e.message.contains(frag), "文案要点名 squashfs/ext4/targz 的边界：{frag}");
        }
        // 与 imagefmt::NEEDS_ROOTFS_MESSAGE 一字不差（前端镜像同一条，靠这份常量对齐）
        assert_eq!(e.message, crate::build::imagefmt::NEEDS_ROOTFS_MESSAGE);

        let mut fixed = s.clone();
        fixed.image_formats.target_rootfs_ext4fs = true;
        let c2 = fixed.check();
        assert!(
            c2.errors.iter().all(|e| e.code != "image_format_needs_rootfs"),
            "ext4 底盘补上就该放行：{:?}",
            c2.errors
        );
        assert!(c2.is_valid(), "整份 spec 不该再有别的错：{:?}", c2.errors);

        // ath79 只勾 targz（squashfs/ext4 都关）：该机型引导开关不门控、targz 不是派生格式
        // → 这条规则不触发；能不能出固件交给产物闸说破（本轮有意不拦这种提交）。
        let mut targz = ok_spec();
        targz.image_formats = ImageFormats {
            grub_images: false,
            grub_efi_images: false,
            target_rootfs_squashfs: false,
            target_rootfs_targz: true,
            target_rootfs_partsizes: None,
            ..Default::default()
        };
        let c3 = targz.check();
        assert!(
            c3.errors.iter().all(|e| e.code != "image_format_needs_rootfs"),
            "ath79 只勾 targz 不该被底盘门误伤：{:?}",
            c3.errors
        );
    }

    /// 引导组只在**这个机型的 Makefile 真拿它当门**时判。三条都是源码事实
    /// （`target/linux/x86|loongarch64/image/Makefile` 与 `armsr/image/Makefile`），
    /// loongarch64 那条另在 25.12.2 真机构建上确认过（内部设计记录 04 §9.8）。
    #[test]
    fn boot_group_is_validated_only_where_it_gates() {
        // loongarch64：BIOS 开关不存在、EFI 才是它唯一整盘镜像的门 → 只勾 BIOS 必报错，且文案点名 UEFI
        let mut s = ok_spec();
        s.target = "loongarch64".into();
        s.image_formats.grub_efi_images = false;
        let c = s.check();
        let boot = c.errors.iter().find(|e| e.field == "image_formats.boot");
        assert!(boot.is_some(), "loongarch64 只勾 BIOS 必须报错：{:?}", c.errors);
        assert_eq!(boot.unwrap().code, "image_format_group_empty");
        assert!(
            boot.unwrap().message.contains("UEFI"),
            "文案要告诉用户该勾哪个开关：{}",
            boot.unwrap().message
        );
        // loongarch64 只勾 EFI（BIOS 关着，反正它没这个开关）→ 合法
        let mut s2 = ok_spec();
        s2.target = "loongarch64".into();
        s2.image_formats.grub_images = false;
        assert!(s2.check().is_valid(), "loongarch64 只留 EFI 应能提交：{:?}", s2.check().errors);

        // armsr：`combined-efi.img` 走 `IMAGES-y` 无条件 → 两个都关也合法
        let mut s3 = ok_spec();
        s3.target = "armsr".into();
        s3.image_formats.grub_images = false;
        s3.image_formats.grub_efi_images = false;
        assert!(s3.check().is_valid(), "armsr 两个引导都关应能提交：{:?}", s3.check().errors);

        // 路由器（ok_spec 默认 ath79）：两个符号都不存在这机型的 Kconfig → 不校验
        let mut s4 = ok_spec();
        s4.image_formats.grub_images = false;
        s4.image_formats.grub_efi_images = false;
        let c4 = s4.check();
        assert!(
            c4.errors.iter().all(|e| e.field != "image_formats.boot"),
            "ath79 上引导组全关不该报错：{:?}",
            c4.errors
        );
    }

    /// 根分区大小的范围校验只对「开覆盖」（`Some`）生效；`None`（关了滑块）永远合法。
    /// 0 / 超大不能放过去，实测现象分别是：0 让 `ptgen` 与 `make_ext4fs` 在构建期报错但不指向“填小了”；
    /// 不拦超大值则构建会成功、产出一块要到虚拟机里才发现不对的盘。
    #[test]
    fn rootfs_partsize_range_only_when_overriding() {
        for bad in [0u32, 1, 159, 8193, u32::MAX] {
            let mut s = ok_spec();
            s.image_formats.target_rootfs_partsizes = Some(bad);
            let c = s.check();
            let hits: Vec<_> = c.errors.iter().filter(|e| e.code == "rootfs_partsize_range").collect();
            assert_eq!(hits.len(), 1, "{bad} 必须被拦一条：{:?}", c.errors);
            assert_eq!(hits[0].field, "image_formats.target_rootfs_partsizes", "{bad}");
        }
        for good in [ROOTFS_PARTSIZE_MIN, ROOTFS_PARTSIZE_DEFAULT, 512, ROOTFS_PARTSIZE_MAX] {
            let mut s = ok_spec();
            s.image_formats.target_rootfs_partsizes = Some(good);
            assert!(s.check().is_valid(), "{good} 应当合法：{:?}", s.check().errors);
        }
        // 关了滑块（None）= 沿随机型 `.config`，不校范围
        let mut s = ok_spec();
        s.image_formats.target_rootfs_partsizes = None;
        assert!(s.check().is_valid(), "不覆盖时不该报范围错：{:?}", s.check().errors);
    }

    /// 前端送 `null` 就是“不覆盖”，送数字就是“覆盖”：两态共用一个 `Option`，
    /// 不会出现“开关开着但值还是上次那个没用的数字”这种两字段各自漂移的组合。
    #[test]
    fn rootfs_partsize_json_null_means_no_override() {
        let off: BuildSpec =
            serde_json::from_str(r#"{"image_formats":{"target_rootfs_partsizes":null}}"#).unwrap();
        assert_eq!(off.image_formats.target_rootfs_partsizes, None);
        let on: BuildSpec =
            serde_json::from_str(r#"{"image_formats":{"target_rootfs_partsizes":512}}"#).unwrap();
        assert_eq!(on.image_formats.target_rootfs_partsizes, Some(512));
    }

    /// 镜像格式不是秘密，必须原样进摘要（历史页要说清“那次出了哪些格式”）。
    #[test]
    fn summary_carries_image_formats() {
        let mut s = ok_spec();
        s.image_formats.vdi_images = true;
        s.image_formats.target_rootfs_partsizes = Some(512);
        let v = serde_json::to_string(&s.redacted_summary()).unwrap();
        assert!(v.contains("\"image_formats\""), "{v}");
        assert!(v.contains("\"vdi_images\":true"), "{v}");
        assert!(v.contains("\"target_rootfs_partsizes\":512"), "尺寸也要能进摘要：{v}");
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
