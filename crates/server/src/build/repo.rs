//! 第三方包仓库：下载 → 解包 → 递归扫描 → 校验 → 放进 ImageBuilder 的 `packages/`。
//!
//! 分工（`内部设计记录 04` §4.3 实测结论，2026-11-25）：
//! - **索引由 ImageBuilder 自己重建**（24.10 用 `scripts/ipkg-make-index.sh` 生成 `packages/Packages`，
//!   25.12 用自带 `apk mkndx` 生成 `packages/packages.adb`），我们不代替它。
//! - 但**索引内容我们在构建期自己算一份**（[`opkg_index`]，字段含 SHA256sum），用途有两个：
//!   ① 构建前就把"包文件坏了 / control 缺字段"这类问题报出来，而不是让 `make image` 跑到一半
//!   吐一句 `Package xxx not found` 让用户猜；② 与官方索引里的 SHA256sum 对得上，说明下载没被中间设备改坏。
//!
//! 全部动作都发生在**构建机**上（同 [`super::toolchain`]）：本工具只发命令、读结果，
//! 不把用户的包中转一遍。所有纯逻辑（分类、扫描、control 解析、索引拼装）都拆成不依赖网络的函数，
//! 用 fixture 单测覆盖；真机用例只验"命令在 Ubuntu 上确实这么跑"。

use std::fmt::Write as _;

use serde::Serialize;

use crate::runner::{RunError, Runner};
use crate::spec::sh_quote;

use super::retention;
use super::toolchain::describe_curl;

/// 单个第三方包的大小上限。超过就跳过并告警 —— 用户贴错链接（比如整个 SDK 的 tar）时，
/// 不拦住的话构建机会被撑爆，现象是 make image 中途 `No space left on device`。
pub const MAX_PACKAGE_BYTES: u64 = 200 * 1024 * 1024;
/// 下载总超时（秒）。第三方源通常很慢，但再慢也不该让一次构建挂一小时。
pub const DOWNLOAD_MAX_TIME_SECS: u64 = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PkgFormat {
    Ipk,
    Apk,
}

impl PkgFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            PkgFormat::Ipk => "ipk",
            PkgFormat::Apk => "apk",
        }
    }
}

/// 用户给的链接指向的东西是什么
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// 直接可用的 opkg 包
    Ipk,
    /// 直接可用的 apk 包（25.12 起）
    Apk,
    /// 归档，解开以后里面找包
    Archive,
    /// 后缀不在支持列表里
    Unsupported,
}

impl ArtifactKind {
    /// 直接可用的包 → 它的包格式；归档/不支持 → None。
    pub fn pkg_format(self) -> Option<PkgFormat> {
        match self {
            ArtifactKind::Ipk => Some(PkgFormat::Ipk),
            ArtifactKind::Apk => Some(PkgFormat::Apk),
            _ => None,
        }
    }
}

/// 按后缀分类（大小写不敏感；先剥掉 `?query` 与 `#fragment`）。
pub fn classify(name_or_url: &str) -> ArtifactKind {
    let base = name_or_url
        .split(['?', '#'])
        .next()
        .unwrap_or(name_or_url)
        .to_ascii_lowercase();
    if base.ends_with(".ipk") {
        ArtifactKind::Ipk
    } else if base.ends_with(".apk") {
        ArtifactKind::Apk
    } else if base.ends_with(".tar.gz") || base.ends_with(".tgz") || base.ends_with(".zip") {
        ArtifactKind::Archive
    } else {
        ArtifactKind::Unsupported
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("第三方包地址的后缀不支持：{name}。支持 .ipk / .apk / .tar.gz / .tgz / .zip。{hint}")]
    UnsupportedExt { name: String, hint: String },

    #[error("第三方包地址无法解析：{url}（{reason}）")]
    BadUrl { url: String, reason: String },

    #[error("[下载] {url} 返回 HTTP {status}，这个地址取不到文件")]
    HttpStatus { url: String, status: u16 },

    #[error("[下载] {url} 失败：{detail}")]
    Download { url: String, detail: String },

    #[error("[下载] {url} 超过 {max} 上限（实际 {size}），已跳过")]
    TooLarge {
        url: String,
        max: String,
        size: String,
    },

    #[error("[解包] {name} 解不出来：{detail}")]
    Unpack { name: String, detail: String },

    #[error(
        "[扫描] {where_} 里没有找到任何 .ipk/.apk 文件；请确认这个归档里装的是 OpenWrt 的包文件"
    )]
    NoValidPackage { where_: String },

    #[error("[校验] {name} 的 control 文件不对：{detail}")]
    BadControl { name: String, detail: String },

    #[error(
        "[包名] 「包名」里填的这些在第三方来源里找不到：{want}；扫到的包名有：{available}。\
         请把要装的那几个照抄进「包名」框（多个用空格或逗号分隔）"
    )]
    PackageNotFound { want: String, available: String },

    #[error("[部署] 把 {name} 放进 ImageBuilder 的 packages/ 失败：{detail}")]
    Deploy { name: String, detail: String },

    #[error("[缓存] 第三方包下载缓存操作没成：{detail}")]
    Cache { detail: String },

    #[error("命令执行失败：{0}")]
    Runner(#[from] RunError),
}

impl RepoError {
    /// 出错阶段（给告警分级与 SSE 用，前端按它分组）。
    pub fn stage(&self) -> &'static str {
        match self {
            RepoError::HttpStatus { .. }
            | RepoError::Download { .. }
            | RepoError::TooLarge { .. } => "下载",
            RepoError::Unpack { .. } => "解包",
            RepoError::NoValidPackage { .. } => "扫描",
            RepoError::PackageNotFound { .. } => "包名",
            RepoError::BadControl { .. } => "校验",
            RepoError::Deploy { .. } => "部署",
            RepoError::Cache { .. } => "缓存",
            RepoError::BadUrl { .. } | RepoError::UnsupportedExt { .. } => "校验地址",
            RepoError::Runner(_) => "执行",
        }
    }
}

// ---------------------------------------------------------------- 纯逻辑 ----

/// 从 URL 推出落在构建机上的文件名。**不许带路径**：
/// 用户填 `http://x/../../etc/passwd` 时，basename 只剩 `passwd`（后缀不支持 → 直接拒），
/// 拼不出目录穿越。含 `/`、`..`、控制字符的名字一律拒。
///
/// 报错文案为什么写得长：实测有人把 GitHub 的**发布页**（而不是文件直链）填了进来，
/// 原来只回一句“地址里没有文件名”，他猜第二次还是错。
/// 所以这里把“地址长成什么样”直接写进报错，不让人去猜。
pub fn safe_filename(url: &str) -> Result<String, RepoError> {
    let no_frag = url.split(['?', '#']).next().unwrap_or(url);
    let base = no_frag.rsplit('/').next().unwrap_or("").trim();
    if url.trim().is_empty() {
        return Err(RepoError::BadUrl {
            url: url.to_string(),
            reason: format!("地址是空的。{DIRECT_LINK_HINT}"),
        });
    }
    if base.is_empty() || !has_path_segment(no_frag) {
        // 三种“没指向一个文件”要分开说：末尾是 / = 目录列表或网页；只填到域名；以及域名背后的空段。
        let which = if base.is_empty() && no_frag.ends_with('/') {
            "这是个目录或网页地址（末尾是 /），不是包文件地址"
        } else if base.is_empty() {
            "地址里没有文件名（末尾是 /，后面又没东西）"
        } else {
            "地址里没有路径段（只填到了站点域名）"
        };
        return Err(RepoError::BadUrl {
            url: url.to_string(),
            reason: format!("{which}。{DIRECT_LINK_HINT}"),
        });
    }
    if base.contains("..") || base.contains('\\') {
        return Err(RepoError::BadUrl {
            url: url.to_string(),
            reason: format!("文件名不安全：{base}"),
        });
    }
    if !base
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '~' | '@' | '='))
    {
        return Err(RepoError::BadUrl {
            url: url.to_string(),
            reason: format!("文件名含不支持的字符（只允许字母数字与 . _ - + ~ @ =）：{base}"),
        });
    }
    if classify(base) == ArtifactKind::Unsupported {
        let page = if looks_like_release_page(url) {
            " 看着像发布页（路径里有 /releases 但没有 /releases/download/）：要在页面的 Assets / 文件列表里右键复制具体文件的直链。"
        } else {
            ""
        };
        return Err(RepoError::UnsupportedExt {
            name: base.to_string(),
            hint: format!("{DIRECT_LINK_HINT}{page}"),
        });
    }
    Ok(base.to_string())
}

/// “地址该长成什么样”——每一个地址类报错都带上这一句。
const DIRECT_LINK_HINT: &str = "要直接指到包文件（.ipk / .apk），或指到一个里面装着 .ipk/.apk 的 .tar.gz / .tgz / .zip 归档；形如 https://github.com/<owner>/<repo>/releases/download/<tag>/<pkg>.apk";

/// 路径里有 `/releases` 但没有 `/releases/download/` → 十有八九是发布页而不是直链。
fn looks_like_release_page(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.contains("/releases") && !path.contains("/releases/download/")
}

/// 除开 host 之后还有没有路径段。`https://downloads.example.com` 的 basename 会算出
/// “downloads.example.com”，看着像个文件名 —— 不单独判就会报出一条莫名其妙的“后缀不支持：downloads.example.com”。
fn has_path_segment(url_no_frag: &str) -> bool {
    let after_host = url_no_frag
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url_no_frag);
    after_host.contains('/')
}

/// 远端列目录的结果。`find -printf` 出来的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub path: String,
    pub size: u64,
    /// `f` 普通文件、`l` 符号链接
    pub kind: char,
}

impl RemoteEntry {
    /// 去掉目录的文件名（`find -printf '%p'` 给的是绝对路径）
    pub fn name(&self) -> String {
        self.path.rsplit('/').next().unwrap_or(&self.path).to_string()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// 找到的包（按路径排序，稳定）
    pub packages: Vec<RemoteEntry>,
    /// 因超过上限被跳过的
    pub too_large: Vec<RemoteEntry>,
    /// 因是符号链接被跳过的（防"链接指向 /etc/shadow"这类越权读，也防循环链接）
    pub symlinks: Vec<RemoteEntry>,
    /// 不是包也不是别的、直接忽略的文件名
    pub ignored: Vec<String>,
}

/// 递归扫描的结果分类（纯函数：远端只负责 `find`，判断在这里，好测）。
pub fn scan_entries(entries: &[RemoteEntry]) -> Scan {
    let mut s = Scan::default();
    let mut e: Vec<&RemoteEntry> = entries.iter().collect();
    e.sort_by(|a, b| a.path.cmp(&b.path));
    for x in e {
        if x.kind == 'l' {
            s.symlinks.push(x.clone());
        } else if classify(&x.path) == ArtifactKind::Ipk || classify(&x.path) == ArtifactKind::Apk {
            if x.size > MAX_PACKAGE_BYTES {
                s.too_large.push(x.clone());
            } else {
                s.packages.push(x.clone());
            }
        } else {
            s.ignored.push(x.path.clone());
        }
    }
    s
}

/// ipk 内 `control` 文件解析出的字段（保序，索引里要原样抄）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Control {
    pub fields: Vec<(String, String)>,
}

impl Control {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// 索引必需的字段。缺 Version 的话 opkg 会在 `make image` 里报一句
    /// "Package has no version"，看不出是哪个文件；我们提前指名道姓地报。
    pub fn missing_required(&self) -> Vec<&'static str> {
        self.missing_required_for(PkgFormat::Ipk)
    }

    /// 按包格式判必填：apk 的 `.PKGINFO` 没有 Maintainer，但 `architecture` 缺了
    /// `apk index` 会直接把整份仓库索引建坏（现象是 make image 里 `apk add` 说仓库不可用），
    /// 所以 apk 要求 architecture，ipk 不要求。
    pub fn missing_required_for(&self, fmt: PkgFormat) -> Vec<&'static str> {
        let keys: &[&'static str] = match fmt {
            PkgFormat::Ipk => &["Package", "Version"],
            PkgFormat::Apk => &["Package", "Version", "Architecture"],
        };
        keys.iter().copied().filter(|k| self.get(k).map(str::is_empty) != Some(false)).collect()
    }
}

/// 解析 control 文本：`Key: value`，值可以续行（下一行以空格/tab 开头）。
/// 这里要保留续行的缩进 —— opkg 的 `Description` 就是靠"行首空格"表示同一段的。
pub fn parse_control(text: &str) -> Control {
    let mut fields: Vec<(String, String)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            // 续行：接到上一个字段值里，保留原始换行
            if let Some((_, v)) = fields.last_mut() {
                v.push('\n');
                v.push_str(line);
            }
            continue;
        }
        match line.split_once(':') {
            // 只吃掉冒号后的**那一个**空格：常规字段是 `Key: value`，
            // 而 `Description:` 按惯例是两个空格（`Description:  Utility …`）。
            // 全 trim 掉的话我们生成的索引与官方索引不是同一份文本，逐字节比对会一直差一空格。
            Some((k, v)) => fields.push((
                k.trim().to_string(),
                v.strip_prefix(' ').unwrap_or(v).to_string(),
            )),
            None => fields.push((line.to_string(), String::new())),
        }
    }
    Control { fields }
}

/// apk 的 `.PKGINFO` 解析成同一套字段名。
///
/// `.PKGINFO` 是 `key = value`（不是 ipk 的 `Key: value`），键名也换了：
/// `pkgname` / `pkgver` / `pkgdesc` / `architecture`。这里映射成 ipk 的名字，
/// 上层（日志、预检、索引预览）就不用为两套字段名分叉；没映射的键原样保留。
pub fn parse_pkginfo(text: &str) -> Control {
    const MAP: &[(&str, &str)] = &[
        ("pkgname", "Package"),
        ("pkgver", "Version"),
        ("pkgdesc", "Description"),
        ("architecture", "Architecture"),
        ("license", "License"),
        ("url", "URL"),
        ("maintainer", "Maintainer"),
        ("size", "Installed-Size"),
        ("depend", "Dependency"),
        ("provider", "Provides"),
        ("install_if", "Install-If"),
        ("trigger", "Trigger"),
        ("replace", "Replace"),
        ("conflict", "Conflicts"),
        ("provides", "Provides"),
    ];
    let mut fields: Vec<(String, String)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim().to_ascii_lowercase();
        let name = MAP.iter().find(|(from, _)| *from == k.as_str()).map(|(_, to)| to.to_string()).unwrap_or(k.clone());
        fields.push((name, v.trim().to_string()));
    }
    Control { fields }
}

/// 读 apk 里的 `.PKGINFO`。
///
/// apk 就是一个（默认 gzip 的）tar，根目录放 `.PKGINFO` + 文件树；GNU tar 能自己认压缩格式，
/// 所以先 `tar -tf` 确认 `.PKGINFO` 在里面（顺便把"根本不是 apk 的压缩包"挡掉），再 `-O` 打出来。
pub async fn read_pkginfo(runner: &dyn Runner, apk: &str) -> Result<String, RepoError> {
    let name = apk.rsplit('/').next().unwrap_or(apk).to_string();
    let cmd = format!(
        "set -- {p}; p=\"$1\"; \
         e=$(tar -tf \"$p\" 2>/dev/null | grep -E '^(\\./)?\\.PKGINFO$' | head -1); \
         [ -n \"$e\" ] || {{ echo IWRT_NO_PKGINFO >&2; exit 3; }}; \
         tar -Of \"$p\" \"$e\" 2>/dev/null",
        p = sh_quote(apk)
    );
    let out = runner.exec(&cmd).await?;
    if !out.ok() || out.stdout.trim().is_empty() {
        let detail = if out.stderr.contains("IWRT_NO_PKGINFO") {
            "找不到 .PKGINFO（不是有效的 apk？25.12 起官方包格式是 apk，老 ipk 装不进去）".to_string()
        } else {
            out.first_problem_line()
        };
        return Err(RepoError::BadControl { name, detail });
    }
    Ok(out.stdout)
}

/// 一个包文件读出来的东西。
#[derive(Debug, Clone)]
pub struct Meta {
    pub format: PkgFormat,
    /// 归一化后的字段（apk 的 `.PKGINFO` 映射到 ipk 的字段名）
    pub control: Control,
    /// false = 字段没读出来，但**已经用 apk 工具验过文件本身可用**，
    /// 包名/版本从文件名推。真机实测：25.12.2 的官方 apk 是 ADB 二进制格式
    /// （头 4 字节 `ADBd`），不是 tar，`.PKGINFO` 没法当文本读。
    pub fields_read: bool,
}

/// apk 文件名 → (包名, 版本)。规则：从右往左第一个"后面紧跟数字"的 `-` 是分隔点。
/// `htop-3.5.3-r1` → (htop, 3.5.3-r1)；`kmod-usb2-6.12.103~1-r1` → (kmod-usb2, 6.12.103~1-r1)。
/// 这是 apk 生态自己的命名约定（`apk index` 也按它建索引），读不到 `.PKGINFO` 时只能靠它。
pub fn apk_name_version_from_filename(file: &str) -> Option<(String, String)> {
    let stem = file.strip_suffix(".apk")?;
    let bytes: Vec<char> = stem.chars().collect();
    for i in (0..bytes.len()).rev() {
        if bytes[i] == '-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let name: String = bytes[..i].iter().collect();
            let ver: String = bytes[i + 1..].iter().collect();
            if !name.is_empty() && !ver.is_empty() {
                return Some((name, ver));
            }
        }
    }
    None
}

/// 用 ImageBuilder 自带的 apk 工具验一个包能不能进仓库索引。
///
/// 为什么必须用工具而不是自己解析：25.12.2 的官方 `.apk` 头 4 字节是 `ADBd`（apk-tools 3 的
/// ADB 二进制格式），不是 tar —— 所以按 tar 读 `.PKGINFO` 必然失败，手解等于再写一个 apk-tools。
/// 用 `mkndx` 而不是 `index`：这正是 IB Makefile 第 213 行 `package_index` 里跑的那条命令
/// （`$(APK) mkndx --allow-untrusted --output packages.adb *.apk`），所以"这里过、make image 里就能过"。
/// 实测（apk-tools 3.0.5）：`index` 这个旧 applet 处理 ADB 包会报
/// `file format not supported (in this applet)`，只有 `mkndx` 认；
/// `--allow-untrusted` 不能省，官方包用 ImmortalWrt 的签名密钥签，构建机临时目录里没有那把公钥，
/// 省了连官方包都报 `UNTRUSTED signature`（rc=99）。垃圾文件会被拒：
/// `file format is invalid or inconsistent` + rc=99。
pub async fn validate_with_apk(runner: &dyn Runner, apk_tool: &str, pkg: &str) -> Result<(), RepoError> {
    let name = pkg.rsplit('/').next().unwrap_or(pkg).to_string();
    let cmd = format!(
        "tmp=$(mktemp -d) || exit 9; trap 'rm -rf \"$tmp\"' EXIT INT TERM; \
         {apk} mkndx --allow-untrusted -q -o \"$tmp/packages.adb\" {p} 2>\"$tmp/err\"; rc=$?; \
         [ $rc -eq 0 ] || {{ head -c 400 \"$tmp/err\" >&2; exit $rc; }}",
        apk = sh_quote(apk_tool),
        p = sh_quote(pkg)
    );
    let out = runner.exec(&cmd).await?;
    if !out.ok() {
        let detail = if out.stderr.trim().is_empty() {
            format!("apk mkndx 退出码 {}", out.code)
        } else {
            out.stderr.trim().chars().take(300).collect()
        };
        return Err(RepoError::BadControl { name, detail });
    }
    Ok(())
}

/// 读一个包文件的元数据：按后缀选解析器。
///
/// - `.ipk`：tar 里的 `control`，字段齐全。
/// - `.apk`：先按老 apk（tar.gz + `.PKGINFO`）试；读不到就用 `apk index` 验文件 + 按文件名取名/版本
///   （`apk_tool` 为 None 时没有工具可用，只能报"验不了"，不猜）。
///
/// 上层（日志、预检）因此只需要一套字段名；必填项检查只在 `fields_read` 时做
/// —— 已经过 apk 工具验收的文件再按字段卡一遍，会把官方包全拦下来。
pub async fn read_meta(runner: &dyn Runner, path: &str, apk_tool: Option<&str>) -> Result<Meta, RepoError> {
    match classify(path).pkg_format() {
        Some(PkgFormat::Apk) => {
            match read_pkginfo(runner, path).await {
                Ok(text) => Ok(Meta { format: PkgFormat::Apk, control: parse_pkginfo(&text), fields_read: true }),
                Err(primary) => {
                    let Some(tool) = apk_tool else {
                        return Err(primary);
                    };
                    validate_with_apk(runner, tool, path).await.map_err(|tool_err| {
                        // 两条都失败才报：把工具的判词也带上，否则用户只看到"找不到 .PKGINFO"，
                        // 完全不知道文件其实是 ADB 格式、而且 apk 自己也说它坏
                        RepoError::BadControl {
                            name: path.rsplit('/').next().unwrap_or(path).to_string(),
                            detail: format!("按 tar 读 {}；用 apk mkndx 验也失败：{tool_err}", primary),
                        }
                    })?;
                    let file = path.rsplit('/').next().unwrap_or(path);
                    let (name, ver) = apk_name_version_from_filename(file).unwrap_or_else(|| (file.to_string(), String::new()));
                    Ok(Meta {
                        format: PkgFormat::Apk,
                        control: Control { fields: vec![("Package".into(), name), ("Version".into(), ver)] },
                        fields_read: false,
                    })
                }
            }
        }
        _ => Ok(Meta { format: PkgFormat::Ipk, control: parse_control(&read_control(runner, path).await?), fields_read: true }),
    }
}

/// 索引条目：control + 我们算出来的字节信息。
#[derive(Debug, Clone, Copy)]
pub struct IndexEntry<'a> {
    pub filename: &'a str,
    pub sha256: &'a str,
    pub size: u64,
    pub control: &'a Control,
}

/// 生成 opkg 的 `Packages` 索引文本（**不依赖 opkg-utils**，字段含 SHA256sum）。
///
/// 规则照 opkg 自己的写法：control 里的字段原样抄（`Filename` / `Size` / `SHA256sum` 由我们补，
/// 万一 control 里已经有就先剔掉，避免同名两行让 opkg 只用第一行 —— 现象是校验和永远对不上），
/// 条目之间空一行，文件末尾不留空行。
pub fn opkg_index(entries: &[IndexEntry<'_>]) -> String {
    let mut out = String::new();
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        for (k, v) in &e.control.fields {
            if matches!(
                k.as_str(),
                "Filename" | "Size" | "SHA256sum" | "MD5sum" | "Packsize" | "Status"
            ) {
                continue;
            }
            let _ = writeln!(out, "{k}: {v}");
        }
        let _ = writeln!(out, "Filename: {}", e.filename);
        let _ = writeln!(out, "Size: {}", e.size);
        let _ = writeln!(out, "SHA256sum: {}", e.sha256);
    }
    out
}

/// 某个版本期望什么包格式。24.10 及更早是 opkg/ipk；25.x 起（含 snapshots）换 apk-tools/apk。
/// 认不出的版本号返回 `None`（两边都放行，只由 manifest 校验兜底）。
pub fn expected_formats(version: &str) -> Option<(bool, bool)> {
    if version == "snapshots" {
        return Some((false, true));
    }
    let major: u32 = version.split('.').next()?.parse().ok()?;
    match major {
        0..=24 => Some((true, false)),
        _ => Some((false, true)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum RepoWarning {
    /// 包格式与该版本默认不匹配：仍会放进仓库（IB 装不上才失败），但要告诉用户为什么可能失败
    FormatMismatch {
        name: String,
        format: &'static str,
        version: String,
        expected: &'static str,
    },
    /// 包超过 200 MB 被跳过
    PackageTooLarge { name: String, size: u64 },
    /// 解包目录里有符号链接（跳过不跟）
    SymlinkSkipped { name: String },
    /// 版本号认不出，格式没做校验
    UnknownVersionFormat { version: String },
    /// 第三方来源里扫到多个包，但用户没填「包名」—— 全部会烘进固件。
    /// 为什么只 warn 不 fail：单个 ipk/apk 直链本来就没得选，强制必填会把这种常见用法挡死；
    /// 但归档里常同时放着互斥的包（实测 2026-12-01：nikki 归档里 `mihomo-alpha` 与 `mihomo-meta`
    /// 都提供 `mihomo`、互相 conflicts，两个一起进 PACKAGES 时 apk 直接无解），所以要把名单摊开给人看。
    AllPackagesSelected {
        names: Vec<String>,
    },
}

/// 格式与版本是否配得上（**只 warn 不 fail**：万一某个包同时提供两种格式，硬拦反而挡路）。
pub fn format_warnings(version: &str, found: &[(String, PkgFormat)]) -> Vec<RepoWarning> {
    let Some((ipk_ok, apk_ok)) = expected_formats(version) else {
        return vec![RepoWarning::UnknownVersionFormat {
            version: version.to_string(),
        }];
    };
    found
        .iter()
        .filter_map(|(name, f)| {
            let bad =
                matches!(f, PkgFormat::Ipk) && !ipk_ok || matches!(f, PkgFormat::Apk) && !apk_ok;
            bad.then(|| RepoWarning::FormatMismatch {
                name: name.clone(),
                format: f.as_str(),
                version: version.to_string(),
                expected: if ipk_ok { "ipk" } else { "apk" },
            })
        })
        .collect()
}

/// 下载命令。`-f` 让 4xx/5xx 直接非 0 退出，`-w '%{http_code}'` 把状态码带回来 ——
/// 少了它，用户只会看到"下载失败"，不知道是自己链接写错（404）还是源挂了（503）。
/// `--max-filesize` 与扫描的 200 MB 上限对齐，别让一个错链接把磁盘填满。
pub fn download_command(url: &str, dst: &str) -> String {
    format!(
        "curl -sS -f -L --connect-timeout 20 --max-time {DOWNLOAD_MAX_TIME_SECS} --max-filesize {} -o {} {} -w '%{{http_code}}'",
        MAX_PACKAGE_BYTES,
        sh_quote(dst),
        sh_quote(url)
    )
}

/// 扫描结果的落地判定：一个可用包都没有就报错。
///
/// 为什么不能只 warn：用户贴了个 tar.gz，里面装的是源码或者别的东西，
/// 不拦的话 `make image` 照常成功、固件照常产出，用户以为第三方包烘进去了 ——
/// 只有刷机后 `opkg list` 才发现没有。这里失败是可接受的，静默成功不是。
pub fn require_packages(scan: Scan, where_: &str) -> Result<Scan, RepoError> {
    if scan.packages.is_empty() {
        return Err(RepoError::NoValidPackage {
            where_: where_.to_string(),
        });
    }
    Ok(scan)
}

// ---------------------------------------------------------- 「包名」白名单 ----

/// 包名的分隔符：空白 + 半角/全角逗号分号 + 顿号（中文输入法下顺手打出的就是后面那几个）。
const NAME_FILTER_SEPS: &[char] = &[' ', '\t', '\n', '\r', ',', '，', ';', '；', '、'];

/// 一格「包名」→ 去重保序的名字列表；空列表 = 不过滤（扫到的全装）。
///
/// 这是**唯一一份**分隔规则：前端 `lib/thirdparty.ts` 照抄这里（连报错文案一起），
/// 两处各切一遍早晚会对不上 —— 对不上的现象是页面上看着合法、构建时却说“包名不存在”。
pub fn parse_name_filter(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in raw.split(NAME_FILTER_SEPS) {
        let t = tok.trim();
        if !t.is_empty() && !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// 是不是一个能拿去 `PACKAGES=` 的包名（opkg/apk 的字符集）。
/// 首字符必须字母或数字：`-htop` 会被 make 当成选项，`.foo` 在索引里也没意义。
fn is_pkg_name(s: &str) -> bool {
    let mut ch = s.chars();
    match ch.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    ch.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

/// 「包名」这格填得对不对；`None` = 没问题（含留空）。
pub fn name_filter_issue(raw: &str) -> Option<String> {
    let bad: Vec<String> = raw
        .split(NAME_FILTER_SEPS)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !is_pkg_name(t))
        .map(str::to_string)
        .collect();
    if bad.is_empty() {
        return None;
    }
    Some(format!(
        "第三方包的包名不对：{} 不是合法包名（只允许字母、数字与 . _ + -，多个包名用空格或逗号分隔；\
         要的是包名而不是文件名，例如 nikki 而不是 nikki-2026.10.10-r1.apk）",
        bad.iter().map(|s| format!("「{s}」")).collect::<Vec<_>>().join("、")
    ))
}

/// 一个来源扫到的包名里，哪些真要装进固件、哪些只是“放进本地仓库备用”。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageSelection {
    /// 进 `make image` 的 `PACKAGES`、也参与 manifest 核对的名字
    pub install: Vec<String>,
    /// 包文件会放进 `<IB>/packages/`、但不在 `PACKAGES` 里（当依赖时才被 apk 挑走）
    pub in_repo_only: Vec<String>,
}

/// 按「包名」收窄要装的包；`filter` 为空 = 全装。
///
/// 为什么名字找不到要**判失败**（而不是 warn 后继续）：找不到的名字既不会进 `PACKAGES`、
/// 也不会进 `thirdparty` 名字表，最后那道 manifest 核对（`thirdparty_not_in_manifest`）根本不知道
/// 要查它 —— 现象是“页面显示构建成功、刷完机固件里就是这个包没有”，这种错比一次失败难发现得多。
pub fn select_install_names(all: &[String], filter: &[String]) -> Result<PackageSelection, RepoError> {
    if filter.is_empty() {
        return Ok(PackageSelection {
            install: all.to_vec(),
            in_repo_only: Vec::new(),
        });
    }
    // 按扫到（已排序）的顺序取交集：日志里每次打印的名单顺序一致，好对 diff
    let install: Vec<String> = all.iter().filter(|n| filter.iter().any(|f| f == *n)).cloned().collect();
    let missing: Vec<String> = filter.iter().filter(|f| !all.iter().any(|n| n == *f)).cloned().collect();
    if !missing.is_empty() {
        return Err(RepoError::PackageNotFound {
            want: missing.iter().map(|s| format!("「{s}」")).collect::<Vec<_>>().join("、"),
            available: if all.is_empty() { "（一个都没扫到）".into() } else { all.join("、") },
        });
    }
    let in_repo_only = all.iter().filter(|n| !install.iter().any(|i| i == *n)).cloned().collect();
    Ok(PackageSelection { install, in_repo_only })
}

/// 没填「包名」却扫到多个包 → 要提醒的那一条（纯函数，pipeline 只负责发事件）。
///
/// 条件为何是“**没有任何一条**记录填了包名 + 扫到 ≥ 2 个包”：
/// - 单个包（典型是 .ipk/.apk 直链）本来就没得选，喊一句只会噪；
/// - 只要他给某条记录填过包名，就证明这个框他知道了，混用情形再弹同一句不增加信息。
///
/// 只提醒不拦的原因见 [`RepoWarning::AllPackagesSelected`]：互斥包不是必然坏（只选一个就能装），
/// 硬拦会把“归档里本来就摆了两个实现”这种常见发布形式变成用不了。
pub fn selection_warnings(any_filter: bool, all_names: &[String]) -> Vec<RepoWarning> {
    if any_filter || all_names.len() < 2 {
        return Vec::new();
    }
    vec![RepoWarning::AllPackagesSelected { names: all_names.to_vec() }]
}

/// `curl` 的结果 → 人话。stdout 是 `-w` 打的 HTTP 状态码。
pub fn describe_download(rc: i32, http_code: &str, url: &str, stderr: &str) -> RepoError {
    let status: u16 = http_code.trim().parse().unwrap_or(0);
    if rc == 0 {
        // 有的 curl 版本 rc=0 但状态码不是 2xx（比如 -f 没生效的 file:// → 000），这里不拦
        return RepoError::HttpStatus {
            url: url.to_string(),
            status,
        };
    }
    if status >= 400 {
        return RepoError::HttpStatus {
            url: url.to_string(),
            status,
        };
    }
    if rc == 63 {
        return RepoError::TooLarge {
            url: url.to_string(),
            max: crate::runner::human_bytes(MAX_PACKAGE_BYTES),
            size: "未知（超过上限）".into(),
        };
    }
    let tail = stderr.trim();
    let detail = if tail.is_empty() {
        describe_curl(rc, "")
    } else {
        describe_curl(rc, tail)
    };
    RepoError::Download {
        url: url.to_string(),
        detail,
    }
}

// ---------------------------------------------------------------- 远端动作 ----

/// 一次构建里第三方包的落脚点。
#[derive(Debug, Clone)]
pub struct RepoDirs {
    /// `<build_dir>/repo`
    pub root: String,
    /// `<build_dir>/repo/dl` —— 下载下来的原始文件
    pub dl: String,
    /// `<build_dir>/repo/unpacked` —— 归档解开的地方
    pub unpacked: String,
    /// `<IB>/packages` —— 最终放包的地方（IB 会在这里重建索引）
    pub ib_packages: String,
    /// ImageBuilder 根目录。存下来是为了让 `Deployed` 记住「这些文件是相对哪个根放的」——
    /// 清理时的前缀断言跟着路径走，以后再挪目录布局（workdir 与 ib_cache 曾是父子、现是兄弟）也不会脱钩。
    pub ib_root: String,
}

impl RepoDirs {
    pub fn new(build_dir: &str, ib_root: &str) -> Self {
        let root = format!("{build_dir}/repo");
        Self {
            dl: format!("{root}/dl"),
            unpacked: format!("{root}/unpacked"),
            root,
            ib_packages: format!("{ib_root}/packages"),
            ib_root: ib_root.trim_end_matches('/').to_string(),
        }
    }

    /// 第 `i` 条来源自己的下载目录 `<repo>/dl/<i>`。
    ///
    /// 为什么按来源分目录：两条 URL 可能同名（`.../latest/download/app.ipk` 与
    /// `.../v1.2/download/app.ipk` 的 `safe_filename` 都是 `app.ipk`），挤在同一个 `dl/` 里
    /// 后下的会**覆盖**先下的 —— 现象是“我加了两个版本，固件里只有后一个”，而且日志里看不出来。
    /// `list_tree` 用的是递归 `find`，所以扫 `dl` 根就能覆盖这些子目录。
    pub fn source_dl(&self, i: usize) -> String {
        format!("{}/{}", self.dl, i)
    }

    /// 第 `i` 条来源的解包目录（同一道理：两个归档里有同名成员时不得互盖）
    pub fn source_unpacked(&self, i: usize) -> String {
        format!("{}/{}", self.unpacked, i)
    }
}

/// 已经放进 `<IB>/packages/` 的东西，**用完必须清**（`内部决策记录 05`：残留会让下一次构建把别人的包烘进自己固件）。
///
/// 它自己不动手删 —— 删除并入 `toolchain::purge_shared_ib_state` 那一次清理（收尾时把
/// [`Deployed::to_purge`] 作为「本次上传名单」传进去）。以前这里有个逐文件 `rm_rf` 的 `cleanup`，
/// 前缀由调用方随手传（结果把 workdir 当前缀去删 `ib_cache` 下的文件，每次误报 `residue_left`）；
/// 前缀守卫统一锁在 purge 的 `ib_root` 里之后，这类脱钩只会发生一次、并且当场进 `failed`。
#[derive(Debug, Clone, Default)]
pub struct Deployed {
    /// 这些文件当初是按哪个 IB 根放进去的（清理断言的参照）
    pub ib_root: String,
    /// 绝对路径
    pub files: Vec<String>,
    /// IB 自己生成的索引文件（我们上传的包会让它重建，留下的也是我们的痕迹）
    pub indexes: Vec<String>,
}

impl Deployed {
    /// 收尾该删的全部路径（上传的包 + 生成的索引），交给 `toolchain::purge_shared_ib_state`
    /// 的一次 `rm -f`；越界路径由那边的前缀断言挡下并计入 `failed`，不在这里删。
    pub fn to_purge(&self) -> Vec<String> {
        self.files.iter().chain(self.indexes.iter()).cloned().collect()
    }
}

pub async fn prepare_dirs(runner: &dyn Runner, d: &RepoDirs) -> Result<(), RepoError> {
    for p in [&d.dl, &d.unpacked] {
        runner.mkdir_p(p).await?;
    }
    Ok(())
}

// -------------------------------------------------- 第三方包下载缓存（跨构建）----

/// 下载缓存根目录：`<workdir>/repo-cache/<指纹>-<文件名>/<文件>`，旁边一个 `.meta`。
///
/// 为什么要它：第三方包多为 GitHub Release 这类几百 KB 到几十 MB 的文件，以前**每次构建都重下**；
/// 同一条 URL 反复调配置再构建，等于每轮都付一次下载时间（实测慢线下一条 30 MB 的包要十几分钟）。
/// 为什么不放在 `builds/<id>/` 里：那个目录收尾会被整个删掉；为什么不放在 `ib/` 里：
/// `ib/` 的 LRU 粒度是“版本+target+subtarget 组合”，这里按“一条 URL”。
///
/// **默认只认 URL，不比上游内容**：不发 HEAD、不比 Last-Modified、不比上游索引。
/// 代价说清：上游在同一个 URL 上换了文件（典型是 `latest` 这种别名、或 release 资产被重传），
/// 后端不会发现，你会继续拿到旧的那份 —— 所以日志与摘要里会写命中文件的 **sha256 + 缓存时间**，
/// 请拿它与你期望的版本对一下；不确定就勾上页面上那个「本次全部重新下载」。
pub fn cache_dir(workdir: &str) -> String {
    format!("{}/repo-cache", workdir.trim_end_matches('/'))
}

/// 一条 URL 的缓存指纹：sha256(URL) 前 20 个十六进制字符。
/// 不只用文件名：同名不同 URL 会互相覆盖；不只用 URL 全文：URL 里有 `/ ? # %` 与中文，
/// 当目录名会被 shell 与 `find` 折腾。
pub fn url_fingerprint(url: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(url.as_bytes());
    d.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

/// 缓存条目目录：`<cache_dir>/<指纹>-<安全文件名>`（名字截到 80 字，只为 `ls` 时认得出）。
pub fn cache_entry_dir(cache_dir: &str, url: &str) -> Result<String, RepoError> {
    let name: String = safe_filename(url)?.chars().take(80).collect();
    let entry = format!("{}-{name}", url_fingerprint(url));
    Ok(format!("{}/{entry}", cache_dir.trim_end_matches('/')))
}

/// `.meta` 的内容（一行一个 key，方便人在构建机上直接 `cat`）。
pub fn render_meta(url: &str, file: &str, sha256: &str, size: u64, cached_at: &str) -> String {
    format!("url={url}\nfile={file}\nsha256={sha256}\nsize={size}\ncached_at={cached_at}\n")
}

/// 解析 `.meta`：返回 (file, sha256, size, cached_at)。缺任何一个就算不可用（宁重下不用错的）。
pub fn parse_meta(text: &str) -> Option<(String, String, u64, String)> {
    let get = |key: &str| -> Option<String> {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    };
    let file = get("file")?;
    let sha = get("sha256")?;
    let size = get("size")?.parse::<u64>().ok()?;
    let at = get("cached_at")?;
    // 名字里不得有路径分隔：`file=` 是我们自己写的，但手改/损坏的 meta 不能变成目录穿越
    if file.is_empty() || file.contains('/') || file.contains("..") || sha.len() < 8 {
        return None;
    }
    Some((file, sha, size, at))
}

/// 缓存命中信息（这些字段全部要进日志：不给 sha256 与时间，“用的哪一版”就没法回答）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheHit {
    /// 缓存里的绝对路径
    pub path: String,
    pub sha256: String,
    /// `.meta` 里记的大小
    pub size: u64,
    /// 磁盘上的实际大小（与 `size` 不等就当未命中，不拿半个文件去构建）
    pub on_disk: u64,
    pub cached_at: String,
}

/// 查缓存。一次 exec 把 `.meta` 与磁盘大小一起读回来，没命中就是 `None`。
pub async fn cache_lookup(
    runner: &dyn Runner,
    cache_dir: &str,
    url: &str,
) -> Result<Option<CacheHit>, RepoError> {
    let entry = cache_entry_dir(cache_dir, url)?;
    let e = sh_quote(&entry);
    // 一次 exec 把 `.meta` 的四个字段与磁盘上的实际大小一起拿回来（分两轮往返会多一个挂点）
    let cmd = format!(
        "m={e}/.meta; if [ -f \"$m\" ]; then \
           f=$(sed -n 's/^file=//p' \"$m\" | head -1); \
           s=$(sed -n 's/^sha256=//p' \"$m\" | head -1); \
           z=$(sed -n 's/^size=//p' \"$m\" | head -1); \
           t=$(sed -n 's/^cached_at=//p' \"$m\" | head -1); \
           if [ -n \"$f\" ] && [ -f {e}/\"$f\" ]; then \
             sz=$(stat -c %s {e}/\"$f\" 2>/dev/null || echo 0); \
             printf 'IWRT_HIT\\nfile=%s\\nsha256=%s\\nsize=%s\\non_disk=%s\\ncached_at=%s\\n' \"$f\" \"$s\" \"$z\" \"$sz\" \"$t\"; \
           fi; \
         fi"
    );
    let out = runner.exec(&cmd).await?;
    let hit = parse_cache_probe(&out.stdout, &entry);
    if hit.is_some() {
        // 命中就把 `.meta` touch 一下：`cache_prune` 按 mtime 排 LRU，不 touch 会
        // 把“天天在用”的条目当成最久没用的先删，下次就得重下
        runner
            .exec(&format!("touch {}", sh_quote(&format!("{entry}/.meta"))))
            .await
            .ok();
    }
    Ok(hit)
}

/// 解析 `cache_lookup` 那段探测输出（第一行不是 `IWRT_HIT` 就是未命中）。
pub fn parse_cache_probe(stdout: &str, entry_dir: &str) -> Option<CacheHit> {
    if !stdout.lines().next().is_some_and(|l| l.trim() == "IWRT_HIT") {
        return None;
    }
    let (file, sha256, size, cached_at) = parse_meta(stdout)?;
    let on_disk = stdout
        .lines()
        .find_map(|l| l.strip_prefix("on_disk="))?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(CacheHit {
        path: format!("{entry_dir}/{file}"),
        sha256,
        size,
        on_disk,
        cached_at,
    })
}

/// 把刚下到的文件写回缓存（复制一份 + 写 `.meta`）。
/// 失败不影响本次构建（文件已经在 `builds/<id>/repo/dl/<n>/` 里了），调用方只发一行提醒。
pub async fn cache_store(
    runner: &dyn Runner,
    cache_dir: &str,
    url: &str,
    src: &str,
) -> Result<CacheHit, RepoError> {
    let entry = cache_entry_dir(cache_dir, url)?;
    let name = safe_filename(url)?;
    let dst = format!("{entry}/{name}");
    runner.mkdir_p(&entry).await?;
    let (sha, size) = sha256_and_size(runner, src).await?;
    let cp = runner
        .exec(&format!("cp -f {} {}", sh_quote(src), sh_quote(&dst)))
        .await?;
    if !cp.ok() {
        runner.rm_rf(&entry, cache_dir).await.ok();
        return Err(RepoError::Cache {
            detail: format!("把 {name} 写进缓存失败：{}", cp.first_problem_line()),
        });
    }
    let at = chrono::Utc::now().to_rfc3339();
    runner
        .write_text(&format!("{entry}/.meta"), &render_meta(url, &name, &sha, size, &at))
        .await?;
    Ok(CacheHit {
        path: dst,
        sha256: sha,
        size,
        on_disk: size,
        cached_at: at,
    })
}

/// 一次“取文件”的结果。
#[derive(Debug, Clone)]
pub struct Fetch {
    /// 本次构建目录里的落点（`<build>/repo/dl/<n>/<文件名>`）
    pub path: String,
    /// 是否命中下载缓存（进摘要 `thirdparty_from_cache`）
    pub from_cache: bool,
    pub size: u64,
    /// 写日志的一句话：`HTTP 200` 或 `命中下载缓存（缓存于 …，sha256 …）`
    pub note: String,
    /// 不影响构建但要让用户看到的提醒
    pub warn: Option<String>,
}

/// 取一条来源的文件：先查缓存，没命中就下载并写回缓存。
///
/// `refresh=true`（页面上那个「本次全部重新下载」）= 不读缓存，但新下到的文件**仍然写回**：
/// 那个开关要的是“这次别用旧的”，不是“把缓存拆了”。
pub async fn fetch(
    runner: &dyn Runner,
    d: &RepoDirs,
    cache_dir: &str,
    url: &str,
    index: usize,
    refresh: bool,
) -> Result<Fetch, RepoError> {
    let dir = d.source_dl(index);
    runner.mkdir_p(&dir).await?;
    let name = safe_filename(url)?;
    let dst = format!("{dir}/{name}");
    let mut warn: Option<String> = None;

    if !refresh {
        match cache_lookup(runner, cache_dir, url).await? {
            Some(hit) if hit.size > 0 && hit.on_disk == hit.size => {
                let cp = runner
                    .exec(&format!("cp -f {} {}", sh_quote(&hit.path), sh_quote(&dst)))
                    .await?;
                if cp.ok() {
                    return Ok(Fetch {
                        path: dst,
                        from_cache: true,
                        size: hit.size,
                        note: format!(
                            "命中下载缓存（缓存于 {}，sha256 {}…），本次没走网络",
                            hit.cached_at,
                            short_sha(&hit.sha256)
                        ),
                        warn,
                    });
                }
                warn = Some(format!(
                    "命中了缓存但复制失败（{}），改为重新下载",
                    cp.first_problem_line()
                ));
            }
            Some(_) => {
                // `.meta` 记的大小与磁盘不符：可能被人手改过，也可能写了一半。
                // 拿它去构建只会得到一个“包不对”的报错、查不到真因，所以直接丢弃该条目。
                let entry = cache_entry_dir(cache_dir, url)?;
                runner.rm_rf(&entry, cache_dir).await.ok();
                warn = Some(
                    "缓存条目大小与记录不符（可能被手改或截断），已丢弃该条目并重新下载"
                        .to_string(),
                );
            }
            None => {}
        }
    }

    let (path, status, size) = download_into(runner, &dir, url).await?;
    match cache_store(runner, cache_dir, url, &path).await {
        Ok(hit) => {
            if refresh {
                warn = Some(format!(
                    "已按要求重新下载（新文件 sha256 {}…），并已写回缓存供下次复用",
                    short_sha(&hit.sha256)
                ));
            }
        }
        Err(e) => {
            // 缓存写不进去不能拖死构建：文件已经在本次构建目录里了
            warn = Some(format!("下载缓存写入失败（不影响本次构建，下次仍会重下）：{e}"));
        }
    }
    Ok(Fetch {
        path,
        from_cache: false,
        size,
        note: format!("HTTP {status}"),
        warn,
    })
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// 缓存用量：每个条目目录的字节数与最后使用时间（看 `.meta` 的 mtime，命中时会 touch）。
///
/// 复用 [`retention::IbEntry`] / [`retention::pick_lru`]：与 `ib/` 同一套 LRU 语义，
/// 只是粒度是“一条 URL”。
pub async fn cache_usage(
    runner: &dyn Runner,
    cache_dir: &str,
) -> Result<(u64, Vec<retention::IbEntry>), RepoError> {
    let cmd = format!(
        "for d in {q}/*/; do [ -d \"$d\" ] || continue; \
         b=$(du -sb \"$d\" 2>/dev/null | cut -f1); \
         m=$(find \"$d\" -maxdepth 1 -name .meta -printf '%T@' -quit 2>/dev/null); \
         [ -n \"$m\" ] || m=$(stat -c %Y \"$d\"); \
         printf '%s\\t%s\\t%s\\n' \"${{m%.*}}\" \"${{b:-0}}\" \"$d\"; done",
        q = sh_quote(cache_dir)
    );
    let out = runner.exec(&cmd).await?;
    let mut entries = Vec::new();
    for line in out.stdout.lines() {
        let mut it = line.split('\t');
        let (Some(m), Some(b), Some(p)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let (Ok(last_used), Ok(bytes)) = (m.parse::<i64>(), b.parse::<u64>()) else {
            continue;
        };
        entries.push(retention::IbEntry {
            path: p.trim_end_matches('/').to_string(),
            bytes,
            last_used,
        });
    }
    let total: u64 = entries.iter().map(|e| e.bytes).sum();
    Ok((total, entries))
}

/// 超过上限就按 LRU 删整个条目目录（返回：删掉的目录、释放字节、删前总量）。
///
/// 为什么必须有：单个第三方包可到 200 MB，没上限就是无限涨。磁盘满的现场是下一次
/// `make image` 写到一半挂掉，报错与“第三方包缓存”看着毫无关系。
pub async fn cache_prune(
    runner: &dyn Runner,
    cache_dir: &str,
    limit_bytes: u64,
) -> Result<(Vec<String>, u64, u64), RepoError> {
    let (total, entries) = cache_usage(runner, cache_dir).await?;
    if total <= limit_bytes {
        return Ok((Vec::new(), 0, total));
    }
    let doomed = retention::pick_lru(&entries, total, limit_bytes);
    let mut freed = 0u64;
    let mut deleted = Vec::new();
    for path in doomed {
        let bytes = entries.iter().find(|e| e.path == path).map(|e| e.bytes).unwrap_or(0);
        // 前缀锁在缓存根：目录名来自远端 `for d in …` 的输出，不能让一条怪路径删到外面
        runner.rm_rf(&path, cache_dir).await?;
        freed += bytes;
        deleted.push(path);
    }
    Ok((deleted, freed, total))
}

/// 给人看的一句话（与 `retention::describe_ib` 同样口径）。
pub fn describe_cache_prune(
    deleted: &[String],
    freed: u64,
    total_before: u64,
    limit_bytes: u64,
) -> String {
    format!(
        "第三方包下载缓存 {} 已超上限 {}，按 LRU 删掉 {} 个条目（释放 {}）：{}",
        crate::runner::human_bytes(total_before),
        crate::runner::human_bytes(limit_bytes),
        deleted.len(),
        crate::runner::human_bytes(freed),
        deleted
            .iter()
            .map(|p| p.rsplit('/').next().unwrap_or(p).to_string())
            .collect::<Vec<_>>()
            .join("、")
    )
}

/// 在构建机上下载一个 URL（落在 `d.dl` 根；给单测与旧调用点用，构建路径走 [`fetch`]）。
pub async fn download(
    runner: &dyn Runner,
    d: &RepoDirs,
    url: &str,
) -> Result<(String, u16, u64), RepoError> {
    download_into(runner, &d.dl, url).await
}

/// 在构建机上下载一个 URL 到指定目录。返回落盘路径、状态码与字节数。
pub async fn download_into(
    runner: &dyn Runner,
    dir: &str,
    url: &str,
) -> Result<(String, u16, u64), RepoError> {
    let name = safe_filename(url)?;
    let dst = format!("{dir}/{name}");
    let out = runner.exec(&download_command(url, &dst)).await?;
    if !out.ok() {
        // 失败也别把半个文件留下，否则下一轮扫到它会当成"已经下好了"
        runner.exec(&format!("rm -f {}", sh_quote(&dst))).await.ok();
        return Err(describe_download(
            out.code,
            out.stdout.trim(),
            url,
            &out.stderr,
        ));
    }
    let status = out.stdout.trim().parse::<u16>().unwrap_or(0);
    let size = runner.remote_size(&dst).await?.unwrap_or(0);
    if size > MAX_PACKAGE_BYTES {
        runner.exec(&format!("rm -f {}", sh_quote(&dst))).await.ok();
        return Err(RepoError::TooLarge {
            url: url.to_string(),
            max: crate::runner::human_bytes(MAX_PACKAGE_BYTES),
            size: crate::runner::human_bytes(size),
        });
    }
    Ok((dst, status, size))
}

/// 解归档（解到 `d.unpacked` 根；构建路径走 [`unpack_into`] 按来源分目录）。
pub async fn unpack(runner: &dyn Runner, d: &RepoDirs, path: &str) -> Result<(), RepoError> {
    unpack_into(runner, &d.unpacked, path).await
}

/// 解到指定目录。只支持 tar.gz / tgz / zip（`spec::check` 已经限定了后缀）。
pub async fn unpack_into(runner: &dyn Runner, dst: &str, path: &str) -> Result<(), RepoError> {
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    let lower = name.to_ascii_lowercase();
    let cmd = if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        format!("tar -xzf {} -C {}", sh_quote(path), sh_quote(dst))
    } else if lower.ends_with(".zip") {
        format!("unzip -o -q {} -d {}", sh_quote(path), sh_quote(dst))
    } else {
        return Err(RepoError::UnsupportedExt { name, hint: String::new() });
    };
    let out = runner.exec(&cmd).await?;
    if !out.ok() {
        return Err(RepoError::Unpack {
            name,
            detail: format!("退出码 {}：{}", out.code, out.first_problem_line()),
        });
    }
    Ok(())
}

/// `find` 列目录（GNU findutils，构建机是 Ubuntu，实测可用）。NUL 分隔，路径里有怪字符也不怕。
pub async fn list_tree(runner: &dyn Runner, dir: &str) -> Result<Vec<RemoteEntry>, RepoError> {
    let cmd = format!(
        "find {} \\( -type f -o -type l \\) -printf '%y\\t%s\\t%p\\0' 2>/dev/null",
        sh_quote(dir)
    );
    let out = runner.exec(&cmd).await?;
    let mut entries = Vec::new();
    for rec in out.stdout.split('\0') {
        if rec.trim().is_empty() {
            continue;
        }
        let mut it = rec.splitn(3, '\t');
        let (Some(kind), Some(size), Some(path)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        entries.push(RemoteEntry {
            path: path.to_string(),
            size: size.parse().unwrap_or(0),
            kind: kind.chars().next().unwrap_or('f'),
        });
    }
    Ok(entries)
}

/// 读 ipk 里的 `control` 文本。
///
/// ipk 是 `debian-binary + control.tar.gz + data.tar.gz` 的 tar；24.10 的 control 是 gz，
/// 但有些第三方工具产的是 xz/zst，所以先 `tar -t` 列出真实名字再选解压方式。
/// 内层 `control.tar.*` 先落到临时目录再解（从管道里直接解 inner tar 时，
/// 某些 tar 实现对非可 seek 的输入会挑格式），`trap EXIT` 保证临时目录一定回收。
pub async fn read_control(runner: &dyn Runner, ipk: &str) -> Result<String, RepoError> {
    let name = ipk.rsplit('/').next().unwrap_or(ipk).to_string();
    let cmd = format!(
        "set -- {p}; p=\"$1\"; \
         c=$(tar -tf \"$p\" 2>/dev/null | grep -E '^\\.?/?control\\.tar\\.(gz|xz|zst)$' | head -1); \
         [ -n \"$c\" ] || {{ echo IWRT_NO_CONTROL >&2; exit 3; }}; \
         tmp=$(mktemp -d); trap 'rm -rf \"$tmp\"' EXIT INT TERM; \
         case \"$c\" in *.gz) tar -xzOf \"$p\" \"$c\" > \"$tmp/c.tar\";; \
                      *.xz) tar -xJOf \"$p\" \"$c\" > \"$tmp/c.tar\";; \
                      *.zst) tar -I zstd -xOf \"$p\" \"$c\" > \"$tmp/c.tar\";; \
         esac; \
         tar -xf \"$tmp/c.tar\" -C \"$tmp\" 2>/dev/null; \
         for f in \"$tmp/control\" \"$tmp/./control\"; do [ -f \"$f\" ] && {{ cat \"$f\"; exit 0; }}; done; \
         echo IWRT_NO_CONTROL_FILE >&2; exit 4",
        p = sh_quote(ipk)
    );
    let out = runner.exec(&cmd).await?;
    if !out.ok() || out.stdout.trim().is_empty() {
        let detail = if out.stderr.contains("IWRT_NO_CONTROL") {
            "找不到 control.tar.gz（不是有效的 ipk？）".to_string()
        } else {
            out.first_problem_line()
        };
        return Err(RepoError::BadControl { name, detail });
    }
    Ok(out.stdout)
}

/// 算 sha256 与字节数（与官方索引里的 SHA256sum 同一算法：整文件 sha256）。
pub async fn sha256_and_size(runner: &dyn Runner, path: &str) -> Result<(String, u64), RepoError> {
    let out = runner
        .exec(&format!("sha256sum {}", sh_quote(path)))
        .await?;
    if !out.ok() {
        return Err(RepoError::BadControl {
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            detail: format!("sha256sum 失败：{}", out.first_problem_line()),
        });
    }
    let sha = out
        .stdout
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    let size = runner.remote_size(path).await?.unwrap_or(0);
    Ok((sha, size))
}

/// 把包复制进 `<IB>/packages/`（同机 `cp`，不走 SFTP 回环）。
pub async fn deploy(
    runner: &dyn Runner,
    d: &RepoDirs,
    files: &[String],
) -> Result<Deployed, RepoError> {
    let mut deployed = Deployed {
        ib_root: d.ib_root.clone(),
        ..Deployed::default()
    };
    for f in files {
        let name = f.rsplit('/').next().unwrap_or(f).to_string();
        let dst = format!("{}/{}", d.ib_packages, name);
        let out = runner
            .exec(&format!("cp -f {} {}", sh_quote(f), sh_quote(&dst)))
            .await?;
        if !out.ok() {
            return Err(RepoError::Deploy {
                name,
                detail: format!("退出码 {}：{}", out.code, out.first_problem_line()),
            });
        }
        deployed.files.push(dst);
    }
    // IB 会重建这两个索引；构建后一并删掉，别污染下一个用同一缓存的构建
    deployed.indexes = vec![
        format!("{}/Packages", d.ib_packages),
        format!("{}/packages.adb", d.ib_packages),
    ];
    Ok(deployed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(path: &str, size: u64, kind: char) -> RemoteEntry {
        RemoteEntry {
            path: path.into(),
            size,
            kind,
        }
    }

    /// 官方索引里 uci 包的原文（抓自 releases/24.10.7/packages/x86_64/base/Packages）
    const REAL_UCI_STANZA: &str = "Package: uci\n\
Version: 2025.01.20~16ff0bad-r1\n\
Depends: libc, libuci20250120\n\
License: LGPL-2.1\n\
Section: base\n\
Architecture: x86_64\n\
Installed-Size: 30720\n\
Filename: uci_2025.01.20~16ff0bad-r1_x86_64.ipk\n\
Size: 7864\n\
SHA256sum: 0bd6598a00d615451794be017f94cb2d0e3b3df92d60e7a110a8405a2dd08097\n\
Description:  Utility for the Unified Configuration Interface (UCI)\n";

    /// 缓存元数据：写与读必须对得上；手改过或坏掉的 meta 一律算“不可用”（宁重下不用错的）。
    #[test]
    fn cache_meta_round_trip_and_rejects_tricky_content() {
        let m = render_meta(
            "https://example.com/files/app_1.0_x86_64.ipk",
            "app_1.0_x86_64.ipk",
            "0123456789abcdef",
            7864,
            "2026-11-25T10:00:00+00:00",
        );
        assert_eq!(
            parse_meta(&m),
            Some((
                "app_1.0_x86_64.ipk".to_string(),
                "0123456789abcdef".to_string(),
                7864,
                "2026-11-25T10:00:00+00:00".to_string()
            ))
        );
        // 手改过的 meta：`file=` 带路径就变成目录穿越，直接拒
        assert_eq!(
            parse_meta("file=../../etc/passwd\nsha256=aaaaaaaa\nsize=1\ncached_at=x\n"),
            None
        );
        // 缺字段 / 大小不是整数 / sha 短得不像 sha：都算不可用
        assert_eq!(parse_meta("file=a.ipk\nsize=1\ncached_at=x\n"), None);
        assert_eq!(
            parse_meta("file=a.ipk\nsha256=aaaaaaaa\nsize=abc\ncached_at=x\n"),
            None
        );
        assert_eq!(parse_meta("file=a.ipk\nsha256=abc\nsize=1\ncached_at=x\n"), None);
    }

    /// `cache_lookup` 的探测输出只认自己那个形：缺 `on_disk` 就不算命中。
    /// 不算命中只会多下一次；拿半个文件去构建则是一次白跑四十分钟的失败。
    #[test]
    fn cache_probe_output_only_matches_our_own_shape() {
        let probe =
            "IWRT_HIT\nfile=a.ipk\nsha256=0123456789ab\nsize=10\non_disk=10\ncached_at=2026-01-01T00:00:00+00:00\n";
        let hit = parse_cache_probe(probe, "/w/repo-cache/abc-a.ipk").expect("该算命中");
        assert_eq!(hit.path, "/w/repo-cache/abc-a.ipk/a.ipk");
        assert_eq!(hit.size, 10);
        assert_eq!(hit.on_disk, 10);
        assert!(hit.cached_at.starts_with("2026-"));
        assert!(
            parse_cache_probe("IWRT_HIT\nfile=a.ipk\nsha256=0123456789ab\nsize=10\n", "/x").is_none(),
            "没报 on_disk 就不算命中"
        );
        assert!(parse_cache_probe("", "/x").is_none());
        assert!(parse_cache_probe("sed: 没这个文件", "/x").is_none());
    }

    /// 同名不同 URL 必须分到不同条目（本次修的坑：同一个 `dl/` 里后下的会覆盖先下的）。
    #[test]
    fn same_named_urls_get_different_cache_entries() {
        let a =
            cache_entry_dir("/w/repo-cache", "https://github.com/o/r/releases/download/latest/app.ipk")
                .unwrap();
        let b =
            cache_entry_dir("/w/repo-cache", "https://github.com/o/r/releases/download/v1.2/app.ipk")
                .unwrap();
        assert_ne!(a, b, "同名不同 URL 不得共用一个条目：{a} / {b}");
        assert!(a.ends_with("-app.ipk") && b.ends_with("-app.ipk"), "{a} / {b}");
        assert!(a.starts_with("/w/repo-cache/"), "{a}");
        // 同一条 URL 永远同一个目录（“复用”的定义就在这一行）
        assert_eq!(
            a,
            cache_entry_dir(
                "/w/repo-cache",
                "https://github.com/o/r/releases/download/latest/app.ipk"
            )
            .unwrap()
        );
        // 地址不合法就报错，不拼出一个奇怪的目录名
        assert!(cache_entry_dir("/w/repo-cache", "https://example.com/releases").is_err());
    }

    /// 缓存根目录只跟 `workdir` 走；LRU 那一句话要带上限与删了哪几个。
    #[test]
    fn cache_dir_and_prune_text_are_human_readable() {
        assert_eq!(cache_dir("/data/builder/"), "/data/builder/repo-cache");
        assert_eq!(cache_dir("/data/builder"), "/data/builder/repo-cache");
        let line = describe_cache_prune(
            &["/w/repo-cache/aa-app.ipk".into(), "/w/repo-cache/bb-mod.apk".into()],
            20_971_520,
            32_212_254,
            2_147_483_648,
        );
        assert!(line.contains("aa-app.ipk") && line.contains("bb-mod.apk"), "{line}");
        assert!(line.contains("上限"), "{line}");
        assert!(line.contains("2 个条目"), "{line}");
        // 指纹稳定、短、且只对 URL 敏感
        assert_eq!(url_fingerprint("https://x/a.ipk"), url_fingerprint("https://x/a.ipk"));
        assert_ne!(url_fingerprint("https://x/a.ipk"), url_fingerprint("https://x/a.ipk?tok=1"));
        assert_eq!(url_fingerprint("https://x/a.ipk").len(), 20);
    }

    #[test]
    fn only_known_extensions_are_accepted() {
        for ok in [
            "a.ipk",
            "A.IPK",
            "x-y_1.0-r1.apk",
            "bundle.tar.gz",
            "bundle.tgz",
            "bundle.zip",
            "http://h/p/f.ipk?v=2",
        ] {
            assert_ne!(classify(ok), ArtifactKind::Unsupported, "{ok} 应当支持");
        }
        assert_eq!(classify("a.ipk"), ArtifactKind::Ipk);
        assert_eq!(classify("a.apk"), ArtifactKind::Apk);
        for bad in ["a.exe", "a.deb", "a.tar", "a.rar", "noext", "", "a.ipk.exe"] {
            assert_eq!(
                classify(bad),
                ArtifactKind::Unsupported,
                "{bad:?} 不该被接受"
            );
        }
        // 归档解开的东西只能再扫，不能直接当包用
        assert_eq!(classify("bundle.tar.gz"), ArtifactKind::Archive);
    }

    #[test]
    fn filenames_cannot_escape_their_directory() {
        assert_eq!(
            safe_filename("https://x/y/htop_3.3_mips_24kc.ipk").unwrap(),
            "htop_3.3_mips_24kc.ipk"
        );
        assert_eq!(
            safe_filename("https://x/y/f.tar.gz?token=abc#h").unwrap(),
            "f.tar.gz"
        );
        // 穿越与怪字符：basename 之后再拒，拼不出 ../
        assert!(safe_filename("https://x/y/../../etc/passwd").is_err());
        assert!(safe_filename("https://x/y/weird%20name.ipk").is_err());
        assert!(safe_filename("https://x/y/").is_err());
        // 后缀不支持要专门报（用户最需要知道的就是这个）
        let err = safe_filename("https://x/y/tool.exe").unwrap_err();
        assert!(matches!(err, RepoError::UnsupportedExt { .. }), "{err:?}");
        assert!(err.to_string().contains(".ipk / .apk / .tar.gz"), "{err}");
    }

    /// “地址里没有文件名”这种话用户看了不知道该改什么（实测真有人填 GitHub 发布页）。
    /// 所以三种成因要分开说，并且每一条都带上直链示例。
    #[test]
    fn bad_url_reasons_are_actionable_not_just_no_filename() {
        // ① 空地址
        let e = safe_filename("").unwrap_err();
        assert!(e.to_string().contains("地址是空的"), "{e}");
        assert!(e.to_string().contains("releases/download"), "要带直链示例：{e}");

        // ② 末尾是 /：目录列表或网页
        let e = safe_filename("https://downloads.example.com/packages/").unwrap_err();
        assert!(e.to_string().contains("末尾是 /"), "{e}");
        assert!(e.to_string().contains("目录或网页"), "{e}");
        // 原地址原样回显，用户才知道自己填的是哪一条
        assert!(e.to_string().contains("https://downloads.example.com/packages/"), "{e}");

        // ③ 只剩域名
        let e = safe_filename("https://downloads.example.com").unwrap_err();
        assert!(e.to_string().contains("没有路径段"), "{e}");
    }

    /// 实测那种填法：填了发布页。后缀那一类也要点名“去 Assets 里复制直链”。
    #[test]
    fn github_release_page_is_named_as_such() {
        let e = safe_filename("https://github.com/ddosify/ddns-go/releases").unwrap_err();
        assert!(e.to_string().contains("发布页"), "{e}");
        assert!(matches!(e, RepoError::UnsupportedExt { .. }), "{e:?}");
        // 真直链不报警
        assert_eq!(
            safe_filename("https://github.com/ddosify/ddns-go/releases/download/v1.7.7/luci-app-ddns-go_1.7.7_aarch64_cortex-a53.apk").unwrap(),
            "luci-app-ddns-go_1.7.7_aarch64_cortex-a53.apk"
        );
    }

    #[test]
    fn scan_skips_symlinks_and_oversize_keeps_nesting() {
        let big = MAX_PACKAGE_BYTES + 1;
        let entries = vec![
            e("/r/unpacked/a/htop_3.3_mips_24kc.ipk", 1200, 'f'),
            e("/r/unpacked/a/deep/b/luci-app-x_all.ipk", 900, 'f'),
            e("/r/unpacked/a/tool.apk", 800, 'f'),
            e("/r/unpacked/README.md", 10, 'f'),
            e("/r/unpacked/huge.ipk", big, 'f'),
            e("/r/unpacked/evil.ipk", 100, 'l'),
        ];
        let s = scan_entries(&entries);
        assert_eq!(s.packages.len(), 3, "嵌套里的包也要找到：{:?}", s.packages);
        assert_eq!(s.too_large.len(), 1);
        assert_eq!(s.symlinks.len(), 1, "符号链接不能跟：{:?}", s.symlinks);
        assert_eq!(s.ignored, vec!["/r/unpacked/README.md"]);
        assert!(
            s.packages.windows(2).all(|w| w[0].path <= w[1].path),
            "顺序要稳定"
        );
    }

    /// 真机抓的 25.12.2 `htop-3.5.3-r1.apk` 里的 `.PKGINFO`（字段与顺序照原样）
    const PKGINFO: &str = "pkgname = htop\npkgver = 3.5.3-r1\npkgdesc = 方便的系统监视器\nURL = https://htop.dev/\nprovider = htop\nlicense = GPL-2.0-or-later\npackager = ImmortalWrt\narchitecture = mips_24kc\nsize = 246951\ndepend = libatomic\ndepend = libc\ndepend = libgcc\n# 注释行不该进字段\n";

    #[test]
    fn apk_filename_splits_name_and_version_at_last_digit_hyphen() {
        assert_eq!(apk_name_version_from_filename("htop-3.5.3-r1.apk").as_ref().map(|(n, v)| (n.as_str(), v.as_str())), Some(("htop", "3.5.3-r1")));
        // 包名里带数字、版本里也带 -r1：切在最右一个"后面是数字"的 - 上
        assert_eq!(
            apk_name_version_from_filename("kmod-usb2-6.12.103~1-r1.apk").as_ref().map(|(n, v)| (n.as_str(), v.as_str())),
            Some(("kmod-usb2", "6.12.103~1-r1"))
        );
        assert_eq!(apk_name_version_from_filename("libopenssl3-3.5.5-r0.apk").as_ref().map(|(n, v)| (n.as_str(), v.as_str())), Some(("libopenssl3", "3.5.5-r0")));
        assert_eq!(apk_name_version_from_filename("htop_3.5.3_mips_24kc.ipk"), None, "ipk 文件名不走这套");
        assert_eq!(apk_name_version_from_filename("noversion.apk"), None, "认不出版本就别硬编，上层会显示空");
    }

    #[test]
    fn parses_apk_pkginfo_into_ipk_field_names() {
        let c = parse_pkginfo(PKGINFO);
        assert_eq!(c.get("Package"), Some("htop"));
        assert_eq!(c.get("Version"), Some("3.5.3-r1"));
        assert_eq!(c.get("Architecture"), Some("mips_24kc"));
        assert_eq!(c.get("Description"), Some("方便的系统监视器"));
        // apk 的多个 depend 保留成多条同名记录（合并会骗人说只有一个依赖）
        assert_eq!(c.fields.iter().filter(|(k, _)| k == "Dependency").count(), 3);
        assert!(c.fields.iter().any(|(k, v)| k == "packager" && v == "ImmortalWrt"), "未映射的键保留原名：{:?}", c.fields);
        assert!(!c.fields.iter().any(|(k, _)| k.contains("注释")), "注释行漏进来了：{:?}", c.fields);
        assert!(c.missing_required_for(PkgFormat::Apk).is_empty(), "{:?}", c.missing_required_for(PkgFormat::Apk));
    }

    #[test]
    fn required_fields_differ_between_ipk_and_apk() {
        // apk 缺 architecture 会把仓库索引建坏（现象是 make image 里 apk add 说仓库不可用），必须提前拦
        let c = parse_pkginfo("pkgname = a\npkgver = 1\n");
        assert_eq!(c.missing_required_for(PkgFormat::Apk), vec!["Architecture"]);
        assert!(c.missing_required_for(PkgFormat::Ipk).is_empty(), "ipk 不要求 architecture");
        // 两个都缺 Version 时都要报
        let c2 = parse_pkginfo("pkgname = a\narchitecture = x86_64\n");
        assert_eq!(c2.missing_required_for(PkgFormat::Apk), vec!["Version"]);
        assert_eq!(c2.missing_required(), vec!["Version"]);
    }

    #[test]
    fn control_parses_real_stanza_with_multiline_description() {
        let c = parse_control(REAL_UCI_STANZA);
        assert_eq!(c.get("Package"), Some("uci"));
        assert_eq!(c.get("Version"), Some("2025.01.20~16ff0bad-r1"));
        assert_eq!(c.get("Architecture"), Some("x86_64"));
        assert_eq!(
            c.get("SHA256sum"),
            Some("0bd6598a00d615451794be017f94cb2d0e3b3df92d60e7a110a8405a2dd08097")
        );
        assert!(c.missing_required().is_empty());
        // 多行 Description（行首空格是续行）
        let multi = "Package: x\nVersion: 1\nDescription:  第一行\n 第二行\nSection: net\n";
        let c2 = parse_control(multi);
        // 值里保留了冒号后第二个空格（官方写法），续行的行首空格也保留
        assert_eq!(c2.get("Description").unwrap(), " 第一行\n 第二行");
        assert_eq!(c2.get("Section"), Some("net"));
    }

    #[test]
    fn missing_required_fields_are_named() {
        let c = parse_control("Package: broken\nDescription: 没有版本号\n");
        assert_eq!(c.missing_required(), vec!["Version"]);
        let c2 = parse_control("Version: 1\n");
        assert_eq!(c2.missing_required(), vec!["Package"]);
        // 空值也算缺（opkg 里 Version: 后面没东西同样装不上）
        let c3 = parse_control("Package: x\nVersion: \n");
        assert_eq!(c3.missing_required(), vec!["Version"]);
    }

    #[test]
    fn index_has_sha256_and_no_duplicate_fields() {
        let c = parse_control(REAL_UCI_STANZA);
        let text = opkg_index(&[IndexEntry {
            filename: "uci_2025.01.20~16ff0bad-r1_x86_64.ipk",
            sha256: "0bd6598a00d615451794be017f94cb2d0e3b3df92d60e7a110a8405a2dd08097",
            size: 7864,
            control: &c,
        }]);
        // 官方 control 里已经有的 Filename/Size/SHA256sum 必须只出现一次（用我们算的值）。
        // 按"行首"数：Installed-Size 也含 Size 子串，别把它误当成重复字段。
        for field in ["Filename:", "Size:", "SHA256sum:"] {
            let hits = text.lines().filter(|l| l.starts_with(field)).count();
            assert_eq!(hits, 1, "{field} 重复出现会让 opkg 只用第一行：\n{text}");
        }
        assert!(
            text.lines().any(|l| l.starts_with("Installed-Size: 30720")),
            "control 自带字段要原样抄：\n{text}"
        );
        assert!(text.contains(
            "SHA256sum: 0bd6598a00d615451794be017f94cb2d0e3b3df92d60e7a110a8405a2dd08097"
        ));
        assert!(text.contains("Package: uci") && text.contains("Version: 2025.01.20~16ff0bad-r1"));
        assert!(
            text.contains("Description:  Utility for the Unified Configuration Interface (UCI)")
        );
        assert!(!text.ends_with("\n\n"), "末尾不留多余空行");

        // 两个条目之间要空一行
        let two = opkg_index(&[
            IndexEntry {
                filename: "a.ipk",
                sha256: "aa",
                size: 1,
                control: &c,
            },
            IndexEntry {
                filename: "b.ipk",
                sha256: "bb",
                size: 2,
                control: &c,
            },
        ]);
        assert_eq!(two.split("\n\n").count(), 2, "{two}");
        assert!(opkg_index(&[]).is_empty());
    }

    #[test]
    fn format_mismatch_warns_but_never_fails() {
        let w = |v: &str, f: PkgFormat| format_warnings(v, &[("p".into(), f)]);
        // 24.10 出 apk、25.12 出 ipk：都只 warn
        assert!(matches!(
            w("24.10.7", PkgFormat::Apk)[0],
            RepoWarning::FormatMismatch {
                expected: "ipk",
                ..
            }
        ));
        assert!(matches!(
            w("25.12.2", PkgFormat::Ipk)[0],
            RepoWarning::FormatMismatch {
                expected: "apk",
                ..
            }
        ));
        assert!(matches!(
            w("snapshots", PkgFormat::Ipk)[0],
            RepoWarning::FormatMismatch { .. }
        ));
        // 配得上就不出声
        assert!(w("24.10.7", PkgFormat::Ipk).is_empty());
        assert!(w("25.12.2", PkgFormat::Apk).is_empty());
        // 认不出的版本：不拦，但要说没校验过
        assert!(matches!(
            w("abc", PkgFormat::Ipk)[0],
            RepoWarning::UnknownVersionFormat { .. }
        ));
    }

    #[test]
    fn download_command_carries_status_code_and_size_cap() {
        let cmd = download_command(
            "https://x/y/a.ipk?token=1 2",
            "/opt/wrtbuilder/builds/1/repo/dl/a.ipk",
        );
        assert!(
            cmd.contains("curl -sS -f -L"),
            "4xx/5xx 必须非 0 退出：{cmd}"
        );
        assert!(cmd.contains("-w '%{http_code}'"), "要拿状态码：{cmd}");
        assert!(cmd.contains(&format!("--max-filesize {MAX_PACKAGE_BYTES}")));
        // URL 里的空格与 ? 必须被引号包住，否则命令会被拆开
        assert!(cmd.contains("'https://x/y/a.ipk?token=1 2'"), "{cmd}");
    }

    #[test]
    fn http_404_message_names_stage_url_and_status() {
        let err = describe_download(
            22,
            "404",
            "https://mirror/x/htop.ipk",
            "curl: (22) The requested URL returned error: 404",
        );
        match &err {
            RepoError::HttpStatus { status, .. } => assert_eq!(*status, 404),
            other => panic!("应当报 HTTP 状态，实际 {other:?}"),
        }
        assert_eq!(err.stage(), "下载");
        let text = err.to_string();
        assert!(
            text.contains("[下载]")
                && text.contains("https://mirror/x/htop.ipk")
                && text.contains("404"),
            "{text}"
        );

        // DNS 挂了没有状态码 → 说人话，不报 0
        let dns = describe_download(6, "000", "https://nosuch.invalid/a.ipk", "");
        assert!(matches!(dns, RepoError::Download { .. }), "{dns:?}");
        assert!(dns.to_string().contains("DNS"), "{dns}");
        // 超过 curl 的 --max-filesize
        let big = describe_download(63, "200", "https://x/sdk.tar.gz", "");
        assert!(matches!(big, RepoError::TooLarge { .. }), "{big:?}");
        assert!(big.to_string().contains("200 MB"), "{big}");
        // rc=0 时不报错（file:// 状态码是 000，交由调用方按 rc 判断）
        assert!(matches!(
            describe_download(22, "503", "u", ""),
            RepoError::HttpStatus { status: 503, .. }
        ));
    }

    #[test]
    fn zero_packages_fails_instead_of_silently_succeeding() {
        let empty = scan_entries(&[e("/r/unpacked/README.md", 10, 'f')]);
        let err = require_packages(empty, "/r/unpacked").unwrap_err();
        assert!(matches!(err, RepoError::NoValidPackage { .. }));
        // 只有符号链接 / 只有超大包，同样算"没找到"（不能拿它们去装）
        let only_link = require_packages(scan_entries(&[e("/r/x.ipk", 1, 'l')]), "/r").unwrap_err();
        assert!(matches!(only_link, RepoError::NoValidPackage { .. }));
        let only_big = require_packages(
            scan_entries(&[e("/r/x.ipk", MAX_PACKAGE_BYTES + 1, 'f')]),
            "/r",
        )
        .unwrap_err();
        assert!(matches!(only_big, RepoError::NoValidPackage { .. }));
        // 有一个就放行，并带上扫描结果
        let ok = require_packages(scan_entries(&[e("/r/x.ipk", 1, 'f')]), "/r").unwrap();
        assert_eq!(ok.packages.len(), 1);
    }

    #[test]
    fn no_valid_package_message_tells_what_to_check() {
        let err = RepoError::NoValidPackage {
            where_: "/opt/wrtbuilder/builds/1/repo/unpacked".into(),
        };
        assert_eq!(err.stage(), "扫描");
        let text = err.to_string();
        assert!(
            text.contains(".ipk/.apk") && text.contains("unpacked"),
            "{text}"
        );
    }

    #[test]
    fn name_filter_splits_dedups_and_keeps_order() {
        // 中文输入法的全角逗号、顿号、多行粘贴，都得当分隔符而不是非法字符
        assert_eq!(
            parse_name_filter(" nikki,\tluci-app-nikki，luci-i18n-nikki-zh-cn、nikki \n"),
            vec!["nikki", "luci-app-nikki", "luci-i18n-nikki-zh-cn"]
        );
        assert!(parse_name_filter("   ").is_empty(), "留空 = 不过滤");
    }

    #[test]
    fn name_filter_issue_rejects_what_make_cannot_take() {
        assert!(name_filter_issue("").is_none());
        assert!(name_filter_issue("nikki luci-app-nikki").is_none());
        assert!(name_filter_issue("luci-i18n-nikki-zh-cn").is_none(), "包名里的 - 不能误拦");
        for bad in ["nikki 我的包", "nikki! 与中文标点，", "-htop"] {
            let msg = name_filter_issue(bad).unwrap_or_else(|| panic!("{bad} 应该报错"));
            assert!(msg.contains("不是合法包名"), "{bad} → {msg}");
            // 报错要顺带把“要包名不要文件名”说清：把 nikki-….apk 当包名填是归档场景最常见的错法
            // （这种名字字符合法，往后会在 select_install_names 里以“找不到”拦下）
            assert!(msg.contains("而不是文件名"), "报错缺文件名提醒：{msg}");
        }
    }

    #[test]
    fn empty_name_filter_installs_everything_scanned() {
        let all = ["mihomo-alpha".to_string(), "nikki".to_string()];
        let s = select_install_names(&all, &[]).unwrap();
        assert_eq!(s.install, all.to_vec());
        assert!(s.in_repo_only.is_empty(), "没收窄就没有‘只放仓库’那部分");
    }

    /// 白名单只收窄 PACKAGES；没选中的包另列一份（日志与 summary 要能回答“mihomo 哪来的”）。
    #[test]
    fn name_filter_narrows_but_keeps_the_rest_available() {
        let all: Vec<String> = [
            "luci-app-nikki",
            "luci-i18n-nikki-zh-cn",
            "mihomo-alpha",
            "mihomo-meta",
            "nikki",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let filter = parse_name_filter("nikki luci-app-nikki luci-i18n-nikki-zh-cn");
        let s = select_install_names(&all, &filter).unwrap();
        assert_eq!(
            s.install,
            vec!["luci-app-nikki", "luci-i18n-nikki-zh-cn", "nikki"],
            "取交集后要保持扫到的顺序"
        );
        assert_eq!(s.in_repo_only, vec!["mihomo-alpha", "mihomo-meta"]);
    }

    /// 填了归档里没有的名字：必须失败，并把扫到的名字全列出来（否则用户只能重跑一次猜）。
    #[test]
    fn unknown_name_in_filter_fails_and_lists_options() {
        let all = vec!["nikki".to_string(), "nikki-tools".to_string()];
        let err = select_install_names(&all, &["nikki2".into(), "nikki".into()]).unwrap_err();
        assert_eq!(err.stage(), "包名");
        let text = err.to_string();
        assert!(text.contains("nikki2") && text.contains("nikki、nikki-tools"), "{text}");
        assert!(matches!(err, RepoError::PackageNotFound { .. }), "{text}");
    }

    #[test]
    fn no_filter_but_many_packages_scanned_is_warned() {
        let two = vec!["mihomo-alpha".to_string(), "mihomo-meta".to_string()];
        assert_eq!(selection_warnings(false, &two).len(), 1, "全装又要装好几个，得把名单摊开");
        assert!(selection_warnings(true, &two).is_empty(), "他已填过包名，不用再提醒");
        assert!(selection_warnings(false, &["htop".to_string()]).is_empty(), "直链单包没得选，不用提醒");
    }

    #[test]
    fn repo_dirs_are_all_under_the_build_dir() {
        let d = RepoDirs::new(
            "/opt/wrtbuilder/builds/abc",
            "/opt/wrtbuilder/ib/24.10.7-ath79-generic/immortalwrt-imagebuilder",
        );
        assert_eq!(d.root, "/opt/wrtbuilder/builds/abc/repo");
        assert!(d.dl.starts_with("/opt/wrtbuilder/builds/abc/"));
        assert!(d.unpacked.starts_with("/opt/wrtbuilder/builds/abc/"));
        assert!(d.ib_packages.ends_with("/packages"), "{:?}", d.ib_packages);
    }
}
