use std::path::PathBuf;

/// 构建在哪里跑。见 `内部决策记录 05` Q1（本机/远程两条路都留着）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderMode {
    /// 在本进程所在的机器（部署时就是这个容器）里跑 `make image`
    Local,
    /// SSH 到另一台构建机跑
    Ssh,
}

impl BuilderMode {
    /// 认 `local` / `ssh`（大小写无关），认不出回 `None`。
    /// 设置页保存走这个：写错要回 400 字段错误，而不是悄悄按 local 存库。
    pub fn parse_strict(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ssh" => Some(Self::Ssh),
            "local" => Some(Self::Local),
            _ => None,
        }
    }

    /// 用户可见文案里的「在哪跑构建」。本机模式下不要写“构建机”：
    /// 用户会去查一台根本不存在的机器，而真正该查的是这个容器本身。
    pub fn where_label(mode: Self) -> &'static str {
        match mode {
            Self::Ssh => "构建机",
            Self::Local => "本容器",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Ssh => "ssh",
        }
    }
}

/// 下载源。两个源**同时存在**：`.env` 里各有一个 base，界面上各有一个页面。
///
/// 为什么用固定短串（`immortalwrt` / `openwrt`）当标识，而不是拿 URL 当键：
/// 换内网镜像时 URL 会变，但缓存与配方属于「哪个发行版」这件事不变。
/// 拿 URL 当键的后果是 —— 你只是把下载站换成内网镜像，
/// 页面却像换了个新源：机型与包索引全部重抓、`ib_cache` 里 120 MB 的组合全部重下一遍、
/// 按源存的配方「凭空消失」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Immortalwrt,
    Openwrt,
}

impl Source {
    /// 全部源，顺序即页面 tab 的顺序。
    pub const ALL: [Source; 2] = [Source::Immortalwrt, Source::Openwrt];

    /// 进数据库 `source` 列、进 `ib_key` 前缀的稳定短串。
    pub fn slug(self) -> &'static str {
        match self {
            Self::Immortalwrt => "immortalwrt",
            Self::Openwrt => "openwrt",
        }
    }

    /// 面向用户的名字（页面 tab、日志、告警文案）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Immortalwrt => "ImmortalWrt",
            Self::Openwrt => "OpenWrt",
        }
    }

    /// 读该源下载基址用的环境变量名。前缀不统一（IWRT_ / OWRT_）是刻意的：
    /// `IWRT_*` 这套前缀已经在 Unraid 的 `.env` 与 compose 模板里用着，
    /// 换前缀等于换部署契约，漏改一个就是「改了没反应」。
    pub fn env_key(self) -> &'static str {
        match self {
            Self::Immortalwrt => "IWRT_DOWNLOAD_BASE",
            Self::Openwrt => "OWRT_DOWNLOAD_BASE",
        }
    }

    /// 该源「常用包」默认清单的环境变量名（plans/feat-common-packages 决策 18）。
    ///
    /// **沿用不对称前缀 `IWRT_` / `OWRT_`**，不改成统一前缀：
    /// 统一前缀看着更整齐，代价是老 `.env` 里的 `IWRT_*` 整套失配 ——
    /// 现象是换内网镜像的部署突然又去打官方站，而且没有任何报错。
    pub fn common_packages_env_key(self) -> &'static str {
        match self {
            Self::Immortalwrt => "IWRT_COMMON_PACKAGES",
            Self::Openwrt => "OWRT_COMMON_PACKAGES",
        }
    }

    /// 代码默认值（**唯一**一份；compose 与 `.env.example` 只写注释、不再抄一份，
    /// 抄了就会漂移：以前 `IWRT_DOWNLOAD_BASE` 的默认值在 compose 和代码里各写了一遍）。
    pub fn default_base(self) -> &'static str {
        match self {
            Self::Immortalwrt => "https://downloads.immortalwrt.org",
            Self::Openwrt => "https://downloads.openwrt.org",
        }
    }

    /// 本次运行里该源实际生效的基址。
    pub fn base_in(self, cfg: &Config) -> &str {
        match self {
            Self::Immortalwrt => &cfg.download_base,
            Self::Openwrt => &cfg.openwrt_download_base,
        }
    }

    /// 认 `immortalwrt` / `openwrt`（大小写无关），认不出回 `None`。
    /// 接口的 `source` 参数走这个：写错要回 400 并列出可选值，
    /// 而不是悄悄按某个源查 —— 两源并存时「查错站」是最难查的隐性故障。
    pub fn parse_strict(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "immortalwrt" => Some(Self::Immortalwrt),
            "openwrt" => Some(Self::Openwrt),
            _ => None,
        }
    }

    /// 给用户的可选值清单（400 文案里直接用，别让用户猜拼写）。
    pub fn slugs_joined() -> String {
        Self::ALL
            .iter()
            .map(|s| s.slug())
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

/// 运行期配置。
///
/// **只有这些还来自环境变量**（见 README / .env.example）：
/// `IWRT_LISTEN`、`IWRT_DATA_DIR`、`IWRT_DOWNLOAD_BASE`、`OWRT_DOWNLOAD_BASE`，
/// 以及两份常用包默认清单 `IWRT_COMMON_PACKAGES` / `OWRT_COMMON_PACKAGES`
/// （它们只是**默认值**：用户可以在设置页改，改动存 app.db，见 `settings` 模块的三态说明）。
/// 其余可调项（并发、缓存上限、保留个数、自动刷新、SSH…）已搬到 Web「设置」页，
/// 落在 app.db 的 `settings` 表里，由 [`crate::settings::Runtime`] 在启动时读出来覆盖这里的默认值。
/// 为什么必须能运行期改：`Config` 是启动快照，改库不改内存的话，
/// 页面保存了、下一次构建却还用旧值 —— 现象是「改了没反应」，且没有任何报错。
#[derive(Debug, Clone)]
pub struct Config {
    /// 监听地址，默认 0.0.0.0:8080
    pub listen: String,
    /// 数据目录（app.db / cache / thirdparty / builds）。
    /// **不上设置页**：app.db 就住在它里面，读设置表得先打开 app.db。
    pub data_dir: PathBuf,
    /// ImmortalWrt 下载站根地址，末尾不带斜杠。换内网镜像只改这一项
    pub download_base: String,
    /// OpenWrt 下载站根地址，末尾不带斜杠（读 `OWRT_DOWNLOAD_BASE`）。
    /// 与 `download_base` 完全对称：**未设或空串 = 用代码默认**，没有任何「禁用某个源」的开关。
    pub openwrt_download_base: String,
    /// 启动时是否自动抓取版本列表与 target 列表（现由设置页改）
    pub auto_refresh: bool,
    /// 后台定时刷新间隔（小时）（现由设置页改）
    pub refresh_interval_hours: u64,
    /// snapshots 元数据超过多少小时视为过期（正式版不过期）（现由设置页改）
    pub snapshots_ttl_hours: i64,
    /// 保留最近多少个构建的产物，更早的只留日志（现由设置页改）
    pub keep_build_artifacts: usize,
    /// ImageBuilder 缓存总量上限（GB）。超了按 LRU 删整个组合目录（见 `build::retention`）
    /// （现由设置页改）
    pub ib_max_gb: u64,
    /// 第三方包下载缓存 `repo-cache/` 总量上限（GB）。超了按 LRU 删整个条目目录
    /// （一个条目 = 一条 URL 的下载结果，见 `build::repo` 的下载缓存一节）。
    ///
    /// 为什么要有上限：第三方包单个可到 200 MB（`repo::MAX_PACKAGE_BYTES`），几条来源留几个月
    /// 就是几个 GB。不设上限的现象是构建机磁盘满 → 下一次 `make image` 中途挂；
    /// 定得太小的现象是每次构建都在重下（缓存白做）。默认 2 GB 大致是“十几条常见 GitHub Release 包”。
    /// （现由设置页改）
    pub repo_cache_max_gb: u64,
    /// 构建在本机跑还是 SSH 到远端跑（现由设置页改）
    pub builder_mode: BuilderMode,
    /// ImmortalWrt 常用包的**`.env` 默认清单**（已归一化：小写、去重、分层排序）。
    ///
    /// 未设或空串就是 `""` —— **代码里没有兜底清单**（决策 3：`.env` 是唯一真源）。
    /// 忘了在 compose 的 `environment:` 里透传，现象就是设置页「恢复默认」填出空清单，
    /// 而不是"代码里那 58 个"。
    /// 设置页保存后，运行期快照里放的是 app.db 的生效值（见 `settings::Runtime`）。
    pub iwrt_common_packages: String,
    /// OpenWrt 常用包的 `.env` 默认清单，语义同 [`Config::iwrt_common_packages`]。
    pub openwrt_common_packages: String,
    /// 构建工作根目录：`builds/<id>/` 放每次构建的临时目录。
    ///
    /// **不再可配**：固定由数据目录派生（`derive_paths()`）。
    /// ssh 模式下它是**构建机上**的同名路径，需要用户自己在构建机上建好。
    pub workdir: String,
    /// ImageBuilder 下载与解压的缓存目录（按 版本+target+subtarget 组合复用）。
    /// **不再可配**：固定派生为 `<data_dir>/ib_cache`。
    pub ib_cache_dir: String,
    /// `make image -j<N>` 的 N。`None` = 跑 `nproc`。
    /// 容器加了 CPU/内存限制时要把这个压下来：默认读的宿主机核数。（现由设置页改）
    pub build_jobs: Option<usize>,
    /// SSH 连接参数（现由设置页改，口令明文存 app.db —— 见 README「构建在哪跑」）
    pub ssh: SshConfig,
}

#[derive(Debug, Clone)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub connect_timeout_secs: u64,
}

fn env_str(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// 代码默认值（`from_env` 与设置页「显式 null = 回到默认」共用一处定义）。
pub mod defaults {
    pub const AUTO_REFRESH: bool = true;
    pub const REFRESH_INTERVAL_HOURS: u64 = 6;
    pub const SNAPSHOT_TTL_HOURS: i64 = 24;
    pub const KEEP_BUILD_ARTIFACTS: usize = 10;
    pub const IB_MAX_GB: u64 = 20;
    pub const REPO_CACHE_MAX_GB: u64 = 2;
    pub const SSH_PORT: u16 = 22;
    pub const SSH_CONNECT_TIMEOUT_SECS: u64 = 15;
}

/// 已从「环境变量」搬到设置页或彻底删除的键。仍然出现在环境里时启动打一条 warn
/// 并列出它们（`warn_retired_env`）。不加这条的后果：`.env` 里还留着
/// `IWRT_BUILD_JOBS=16` 或 `IWRT_WORKDIR=/mnt/fast`，改了没反应，日志里也没有任何指向原因的行。
pub const RETIRED_ENV_KEYS: &[&str] = &[
    "IWRT_IB_MAX_GB",
    "IWRT_REPO_CACHE_MAX_GB",
    "IWRT_KEEP_BUILD_ARTIFACTS",
    "IWRT_BUILD_JOBS",
    "IWRT_AUTO_REFRESH",
    "IWRT_REFRESH_HOURS",
    "IWRT_SNAPSHOT_TTL_HOURS",
    "IWRT_BUILDER_MODE",
    "IWRT_SSH_HOST",
    "IWRT_SSH_PORT",
    "IWRT_SSH_USER",
    "IWRT_SSH_PASSWORD",
    "IWRT_SSH_CONNECT_TIMEOUT",
    "IWRT_WORKDIR",
    "IWRT_IB_CACHE_DIR",
    "IWRT_SSH_WORKDIR",
];

/// 环境里还留着已作废的键 → 一条 warn 列出全部。
pub fn warn_retired_env() {
    let found: Vec<&str> = RETIRED_ENV_KEYS
        .iter()
        .copied()
        .filter(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()).is_some())
        .collect();
    if found.is_empty() {
        return;
    }
    tracing::warn!(
        keys = %found.join(", "),
        "这些环境变量已移到 Web「设置」页或已删除，此处的值被忽略：可调项请在页面「设置」里改；\
         IWRT_WORKDIR / IWRT_IB_CACHE_DIR（含旧名 IWRT_SSH_WORKDIR）已固定为 <IWRT_DATA_DIR>/builder 与 <IWRT_DATA_DIR>/ib_cache"
    );
}

impl Config {
    /// 该源当前**生效**的常用包清单（已归一化，空格分隔）。
    /// 三态（NULL = 取 `.env`、`''` = 明确清空、非空 = 已自定义）在 `settings::overlay` 里
    /// 就已经合并完了，这里只按源取。不按源取的后果：OpenWrt 页面的「常用包」区
    /// 显示的是 ImmortalWrt 那 58 个包，用户按它加完包才发现一半装不上。
    pub fn common_packages(&self, source: Source) -> &str {
        match source {
            Source::Immortalwrt => &self.iwrt_common_packages,
            Source::Openwrt => &self.openwrt_common_packages,
        }
    }

    pub fn from_env() -> Self {
        let base = normalized_base(Source::Immortalwrt);
        let owrt_base = normalized_base(Source::Openwrt);
        let data_dir = PathBuf::from(env_str("IWRT_DATA_DIR", "data"));

        // 下面这些是**代码默认值**，不再从环境读；启动后会被 app.db settings 表里的值覆盖
        // （见 `crate::settings::Runtime::load`）。NULL（没存过）就保持这里的默认。
        let mut cfg = Self {
            listen: env_str("IWRT_LISTEN", "0.0.0.0:8080"),
            data_dir,
            download_base: base,
            openwrt_download_base: owrt_base,
            auto_refresh: defaults::AUTO_REFRESH,
            refresh_interval_hours: defaults::REFRESH_INTERVAL_HOURS,
            snapshots_ttl_hours: defaults::SNAPSHOT_TTL_HOURS,
            keep_build_artifacts: defaults::KEEP_BUILD_ARTIFACTS,
            ib_max_gb: defaults::IB_MAX_GB,
            repo_cache_max_gb: defaults::REPO_CACHE_MAX_GB,
            builder_mode: BuilderMode::Local,
            workdir: String::new(),
            ib_cache_dir: String::new(),
            build_jobs: None,
            iwrt_common_packages: env_common_packages(Source::Immortalwrt).0,
            openwrt_common_packages: env_common_packages(Source::Openwrt).0,
            ssh: SshConfig {
                host: String::new(),
                // 通用默认端口；以前代码里抄的是现网的 2223，那属于部署细节不该进默认值
                port: defaults::SSH_PORT,
                user: String::new(),
                // 口令由设置页写入（明文存 app.db）。日志里必须经 redact() 打码后才输出。
                password: String::new(),
                connect_timeout_secs: defaults::SSH_CONNECT_TIMEOUT_SECS,
            },
        };
        cfg.derive_paths();
        cfg
    }

    /// `workdir` / `ib_cache_dir` 固定由数据目录派生（这是**唯一**算这两个路径的地方）：
    ///   `<data_dir>/builder` 与 `<data_dir>/ib_cache`。
    ///
    /// 为什么不再可配：这两个路径以前按模式分叉默认值（local=/data/builder、ssh=/opt/wrtbuilder），
    /// 升级时旧 `.env` 里的远程路径会被带进本机模式容器，工具链阶段炸在一个容器里根本不存在、
    /// 也不可写的目录上。派生死掉这一类配置错误；代价是 ssh 模式下构建机上必须预建
    /// `/data/builder`、`/data/ib_cache`（体检的 `workdir_not_writable` / `ib_cache_not_writable`
    /// 会给出可直接抄的 mkdir/chown 命令）。
    pub fn derive_paths(&mut self) {
        let mut d = self.data_dir.display().to_string();
        // 派生路径必须是绝对路径：`runner/local.rs` 把本机模式的子进程 cwd 固定在 `/`
        // （契约是"调用方一律传绝对路径"）。不设 IWRT_DATA_DIR 时默认 `./data` 是相对的，
        // 不绝对化的话子进程会在 `/` 下 mkdir，报一句莫名其妙的
        // `mkdir: cannot create directory 'data': Permission denied`（e2e 11 抓到过）。
        // 基准取服务进程自己的启动目录 —— 也就是"不设 env 时 data/ 长在哪"的直觉语义。
        if !d.starts_with('/') {
            if let Ok(cwd) = std::env::current_dir() {
                let rel = d.strip_prefix("./").unwrap_or(&d);
                d = format!("{}/{}", cwd.display(), rel);
            }
        }
        let d = d.trim_end_matches('/');
        self.workdir = format!("{d}/builder");
        self.ib_cache_dir = format!("{d}/ib_cache");
    }

    /// 升级留下的孤儿缓存：旧布局把工具链缓存在 `<data_dir>/builder/ib`，新布局是 `<data_dir>/ib_cache`。
    /// 旧目录还在、新目录还是空的 → 打一条 info 说明可以 mv / 可删。
    /// 不做的后果：`/data` 里同时留着旧 `builder/ib`（约 1.4 GB）和新 `ib_cache`，
    /// 磁盘看着翻倍，而且没人知道那份旧缓存已经没人用了。
    pub fn note_legacy_ib_cache(&self) {
        let old = self.data_dir.join("builder").join("ib");
        if !old.is_dir() {
            return;
        }
        let new_empty = match std::fs::read_dir(&self.ib_cache_dir) {
            Err(_) => true,
            Ok(mut it) => it.next().is_none(),
        };
        if new_empty {
            let old_s = old.display().to_string();
            let new_s = &self.ib_cache_dir;
            tracing::info!(
                "检测到旧工具链缓存位置：新布局用 {new_s}，旧 {old_s} 已不再被读取（约 1.4 GB 孤儿）。\
                 想省一次重新下载：mv {old_s} {new_s}；不想要就直接删掉旧目录"
            );
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("app.db")
    }

    /// 该源生效的基址（等价于 [`Source::base_in`]，留这个是为了调用点读起来清楚）。
    pub fn base_for(&self, source: Source) -> &str {
        source.base_in(self)
    }
}

/// 读某个源的下载基址并规范化：去空白 → 削掉末尾斜杠 → 基本合法性检查。
///
/// 为什么要检查而不只是 `trim_end_matches('/')`：以前协议写错（`http:/downloads.x`）、
/// 多带一层路径、带了 query 都能启动，错误推迟到运行期才以 404 / 抓取失败的样子冒出来，
/// 现场看起来像「官方站结构变了」。
///
/// 检查不过怎么办：**打 error 并回落到该源的代码默认**。
/// 不回落的话，一个填错的 `OWRT_DOWNLOAD_BASE` 会让整个服务起不来 ——
/// 而另一个源本来是好的。现象与代价讲清楚：回落后你会在启动日志里看到
/// 那条 error（写明是哪个键、哪里不对、改用默认值），页面「设置」里显示的也是回落后的地址，
/// 所以不存在「偷偷用了官方站还不知道」；日志里两个源的生效地址都会打出来。
fn normalized_base(source: Source) -> String {
    let raw = env_str(source.env_key(), source.default_base());
    match validate_base(&raw) {
        Ok(base) => base,
        Err(why) => {
            tracing::error!(
                key = source.env_key(),
                value = %raw,
                reason = %why,
                fallback = source.default_base(),
                "下载基址不合法，已改用默认值（另一个源不受影响）",
            );
            source.default_base().to_string()
        }
    }
}

/// 读该源的常用包默认清单（`.env` → 归一化）。**未设或空串 = `""`**（决策 3：没有代码兜底清单）。
///
/// 非法 token 的处理与下载基址不同：基址填错整个值都不能用，所以回落默认；
/// 清单里通常是**一个**名字写坏了（中文逗号连出来的 `curl，htop`、或 `-dnsmasq`），
/// 把整份清单丢掉太重，所以丢掉那一个 token 并把名字打进启动日志（决策 20）。
/// `.env` 没有界面，日志是这类问题唯一的出口；不点名的后果是用户对着页面看
/// 「默认清单少了几个包」，怎么都对不上自己写的那一行。
///
/// 为什么不在这里读数据库：这是**默认值**的来源，数据库里的用户覆盖值由
/// [`crate::settings::Runtime`] 在启动时叠加，两边各管一层，就不会出现
/// 「设置页保存了、重启又被 `.env` 冲掉」这种双向覆盖。
fn env_common_packages(source: Source) -> (String, Vec<crate::pkglist::BadToken>) {
    let key = source.common_packages_env_key();
    let raw = std::env::var(key).unwrap_or_default();
    let (names, bad) = crate::pkglist::normalize(&raw);
    if !bad.is_empty() {
        tracing::warn!(
            key,
            dropped = %bad.iter().map(|b| b.message()).collect::<Vec<_>>().join("；"),
            kept = names.len(),
            "常用包默认清单里有非法名字，已丢弃这些（其余照常生效）。设置页里保存同类输入会直接按字段报错",
        );
    }
    if !raw.trim().is_empty() || !names.is_empty() {
        tracing::info!(
            key,
            count = names.len(),
            "已读取该源的常用包默认清单（改 .env 要重启容器才生效；设置页改则即时生效并覆盖它）",
        );
    }
    (crate::pkglist::join(&names), bad)
}

/// 设置页「恢复默认」要回显的那份 `.env` 默认清单（现读环境变量）。
///
/// 为什么不直接用 `cfg.iwrt_common_packages`：那个字段是**生效值**，
/// 用户存过 app.db 之后它就是数据库里的值，拿它当默认值会让「恢复默认」变成没反应。
/// 环境在进程生命周期内不变（改 `.env` 必须重启容器），所以现读是稳定的。
pub fn common_packages_default(source: Source) -> String {
    env_common_packages(source).0
}

/// 包名中文显示数据源（上游 `nrmone/wrt-packages-i18n`）基址的环境变量键。
/// 沿用 `IWRT_` 前缀，但它是**全局一份**（不分源）：上游按包名索引，
/// 同名包在 ImmortalWrt / OpenWrt 两边语义相同，没必要也不应该分源存。
pub const PKG_I18N_BASE_ENV_KEY: &str = "IWRT_PKG_I18N_BASE";

/// 包名中文显示数据源的代码默认值（jsDelivr CDN 上的 gh 仓库）。**唯一一份**：
/// compose 与 `.env.example` 只写注释、不抄值（抄了就会漂移，同 [`Source::default_base`] 的理由）。
/// 大陆访问不稳时可在 `.env` 换镜像（如 `https://gcore.jsdelivr.net/gh/nrmone/wrt-packages-i18n`），
/// 用 `curl -I <base>@latest/SCHEMA_VERSION` 验证可达；详见 README「包名中文名」。
pub const PKG_I18N_BASE_DEFAULT: &str = "https://cdn.jsdelivr.net/gh/nrmone/wrt-packages-i18n";

/// 包名中文显示数据源本次运行实际生效的基址（无末尾斜杠）。
/// 读 [`PKG_I18N_BASE_ENV_KEY`]，未设 / 空 / 不合法都回落 [`PKG_I18N_BASE_DEFAULT`]。
///
/// 比 [`validate_base`] 多一条：**不能含 `@`**。抓取端把下载地址拼成 `<base>@<tag>/data/packages.tsv`，
/// base 自己带 `@` 会拼出 `…@v1@2026.12.6/…` 这种谁也看不懂的 URL。
/// 不合法时打 error 并回落默认 —— 与下载基址同一口径：填错地址不该让服务起不来，
/// 但必须点名（日志是唯一出口，页面状态卡也会显示 `last_error`）。
pub fn pkg_i18n_base() -> String {
    let raw = env_str(PKG_I18N_BASE_ENV_KEY, PKG_I18N_BASE_DEFAULT);
    if raw.contains('@') {
        tracing::error!(
            key = PKG_I18N_BASE_ENV_KEY,
            value = %raw,
            reason = "基址不能带 @（版本标签会以 base@tag 拼接）",
            fallback = PKG_I18N_BASE_DEFAULT,
            "包名中文显示数据源地址不合法，已改用默认值",
        );
        return PKG_I18N_BASE_DEFAULT.to_string();
    }
    match validate_base(&raw) {
        Ok(base) => base,
        Err(why) => {
            tracing::error!(
                key = PKG_I18N_BASE_ENV_KEY,
                value = %raw,
                reason = %why,
                fallback = PKG_I18N_BASE_DEFAULT,
                "包名中文显示数据源地址不合法，已改用默认值",
            );
            PKG_I18N_BASE_DEFAULT.to_string()
        }
    }
}

/// 返回规范化后的基址（无末尾斜杠），或说明哪里不合法。
fn validate_base(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return Err("空值");
    }
    // 只认 http/https：ftp/file 之类 reqwest 直接报错，而报错点在抓取现场，离配置很远
    let (scheme, rest) = match s.split_once("://") {
        Some(pair) => pair,
        None => return Err("缺协议，需以 http:// 或 https:// 开头"),
    };
    if scheme != "http" && scheme != "https" {
        return Err("协议只能是 http 或 https");
    }
    if rest.is_empty() {
        return Err("协议后面没有主机名");
    }
    // query / fragment 一律不收：基址会被拼在路径前面（`base/releases/…`），
    // 带 ?x=1 的结果是一个没人能看出错在哪的 URL
    if rest.contains('?') || rest.contains('#') {
        return Err("不能带 query（?）或片段（#）");
    }
    Ok(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 环境变量是进程级全局的，而 cargo 默认并行跑测试：两个测试一个设 `IWRT_DATA_DIR`、
    /// 一个把它 remove 掉，就会出现"同一句断言时好时坏"。所有摸环境的测试都串起来。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 把全部已作废的键清干净（compose 用 `${VAR:-}` 传空串也算“设了”）
    fn clear_retired_env() {
        for k in RETIRED_ENV_KEYS {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn defaults_are_usable_without_env() {
        let _guard = env_guard();
        clear_retired_env();
        std::env::remove_var("IWRT_DATA_DIR");
        std::env::remove_var("IWRT_DOWNLOAD_BASE");
        std::env::remove_var("OWRT_DOWNLOAD_BASE");
        let c = Config::from_env();
        assert_eq!(c.listen, "0.0.0.0:8080");
        assert_eq!(c.download_base, "https://downloads.immortalwrt.org");
        assert_eq!(c.openwrt_download_base, "https://downloads.openwrt.org");
        // 末尾斜杠必须被削掉，否则拼出来的 URL 会出现 //
        assert!(!c.download_base.ends_with('/'));
        assert!(!c.openwrt_download_base.ends_with('/'));
        assert_eq!(c.builder_mode, BuilderMode::Local);
        assert_eq!(c.ssh.port, 22);
        assert_eq!(c.ssh.host, "");
        assert!(c.build_jobs.is_none());
    }

    /// 两个源的 env 行为必须**完全对称**（已定决策 5）：没设、设成空串、只设一个，
    /// 结果都必须是「两个页面都可用、各自落在自己的官方站上」。
    /// 不钉这条的后果：哪天有人拿空串当「禁用 OpenWrt」的开关，
    /// 现象是「我明明清空了它，页面上怎么还在抓 downloads.openwrt.org」。
    #[test]
    fn both_bases_fall_back_to_code_defaults_the_same_way() {
        let _guard = env_guard();
        clear_retired_env();
        for v in ["IWRT_DOWNLOAD_BASE", "OWRT_DOWNLOAD_BASE"] {
            std::env::set_var(v, "");
            let c = Config::from_env();
            assert_eq!(c.download_base, Source::Immortalwrt.default_base(), "{v} 设为空串时 ImmortalWrt");
            assert_eq!(c.openwrt_download_base, Source::Openwrt.default_base(), "{v} 设为空串时 OpenWrt");
            std::env::remove_var(v);
        }
        // 只改一个源：另一个必须原样回落，不能被带着走
        std::env::set_var("OWRT_DOWNLOAD_BASE", "https://mirror.invalid/openwrt/");
        let c = Config::from_env();
        assert_eq!(c.openwrt_download_base, "https://mirror.invalid/openwrt");
        assert_eq!(c.download_base, Source::Immortalwrt.default_base());
        assert_eq!(Source::Openwrt.base_in(&c), "https://mirror.invalid/openwrt");
        assert_eq!(Source::Immortalwrt.base_in(&c), Source::Immortalwrt.default_base());
        std::env::remove_var("OWRT_DOWNLOAD_BASE");
    }

    /// 填错的基址在启动时点名并回落，不带病启动：
    /// 协议写错、带 query、带片段都会被 `validate_base` 挡下来。
    #[test]
    fn invalid_base_is_rejected_at_startup_not_at_fetch_time() {
        let _guard = env_guard();
        clear_retired_env();
        for bad in [
            "ftp://mirror.invalid",       // 协议不对
            "mirror.invalid/openwrt",     // 缺协议
            "https://",                   // 协议后面空的
            "https://mirror.invalid/?x=1", // 带 query
        ] {
            std::env::set_var("OWRT_DOWNLOAD_BASE", bad);
            let c = Config::from_env();
            assert_eq!(
                c.openwrt_download_base,
                Source::Openwrt.default_base(),
                "非法基址 {bad} 必须回落到默认值（并已在日志里点名）"
            );
        }
        std::env::remove_var("OWRT_DOWNLOAD_BASE");
    }

    #[test]
    fn source_slug_is_stable_and_label_is_user_facing() {
        // slug 进 DB 与 ib_key，改名等于把所有缓存与配方判成新源
        assert_eq!(Source::Immortalwrt.slug(), "immortalwrt");
        assert_eq!(Source::Openwrt.slug(), "openwrt");
        assert_eq!(Source::Openwrt.label(), "OpenWrt");
        assert_eq!(Source::parse_strict(" OpenWrt "), Some(Source::Openwrt));
        assert_eq!(Source::parse_strict("open wrt"), None);
        assert_eq!(Source::parse_strict(""), None);
        assert_eq!(Source::slugs_joined(), "immortalwrt | openwrt");
        // 两个源的 env 键与默认值都成对存在
        assert_eq!(Source::Immortalwrt.env_key(), "IWRT_DOWNLOAD_BASE");
        assert_eq!(Source::Openwrt.env_key(), "OWRT_DOWNLOAD_BASE");
    }

    #[test]
    fn derived_paths_are_absolute_even_when_data_dir_is_relative() {
        // 本机模式的子进程 cwd 固定在 `/`（runner/local.rs），所以 workdir/ib_cache_dir
        // 绝不能以相对形态出门：不设 IWRT_DATA_DIR（默认 ./data）或设成 ./data 都要绝对化。
        let _guard = env_guard();
        clear_retired_env();
        std::env::remove_var("IWRT_DATA_DIR");
        let c = Config::from_env();
        assert!(c.workdir.starts_with('/'), "workdir 必须绝对：{}", c.workdir);
        assert!(c.ib_cache_dir.starts_with('/'), "ib_cache_dir 必须绝对：{}", c.ib_cache_dir);
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(c.workdir, format!("{}/data/builder", cwd.display()));
        assert_eq!(c.ib_cache_dir, format!("{}/data/ib_cache", cwd.display()));
        // 显式相对 + 尾斜杠也一樣
        std::env::set_var("IWRT_DATA_DIR", "./stuff/");
        let c = Config::from_env();
        assert_eq!(c.workdir, format!("{}/stuff/builder", cwd.display()));
    }

    #[test]
    fn retired_env_keys_are_ignored_not_panned_on() {
        // 「环境变量不再被读」的钉子：就算 .env 里还留着旧键，也绝不能影响 Config。
        // 不加这条断言，将来有人把 IWRT_BUILD_JOBS 悄悄接回来，页面与 env 就又开始打架。
        let _guard = env_guard();
        clear_retired_env();
        std::env::set_var("IWRT_KEEP_BUILD_ARTIFACTS", "99");
        std::env::set_var("IWRT_BUILD_JOBS", "16");
        std::env::set_var("IWRT_BUILDER_MODE", "ssh");
        std::env::set_var("IWRT_SSH_HOST", "10.0.0.9");
        std::env::set_var("IWRT_WORKDIR", "/mnt/fast");
        std::env::set_var("IWRT_IB_CACHE_DIR", "/mnt/ib");
        let c = Config::from_env();
        assert_eq!(c.keep_build_artifacts, 10, "IWRT_KEEP_BUILD_ARTIFACTS 已归设置页");
        assert_eq!(c.build_jobs, None, "IWRT_BUILD_JOBS 已归设置页");
        assert_eq!(c.builder_mode, BuilderMode::Local, "IWRT_BUILDER_MODE 已归设置页");
        assert_eq!(c.ssh.host, "", "IWRT_SSH_HOST 已归设置页");
        clear_retired_env();
    }

    #[test]
    fn paths_derive_from_data_dir_only() {
        let _guard = env_guard();
        clear_retired_env();
        std::env::set_var("IWRT_DATA_DIR", "/data");
        let c = Config::from_env();
        assert_eq!(c.workdir, "/data/builder");
        assert_eq!(c.ib_cache_dir, "/data/ib_cache", "缓存不再是 builder/ib（旧布局）");

        // 末尾斜杠会被削掉，不出现 //
        std::env::set_var("IWRT_DATA_DIR", "/srv/wrt/");
        let c = Config::from_env();
        assert_eq!(c.workdir, "/srv/wrt/builder");
        assert_eq!(c.ib_cache_dir, "/srv/wrt/ib_cache");

        // 不设 IWRT_DATA_DIR：默认 data 是相对的，但派生路径必须绝对（见
        // derived_paths_are_absolute… 那条：本机模式子进程 cwd 固定在 /）。
        std::env::remove_var("IWRT_DATA_DIR");
        let c = Config::from_env();
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(c.workdir, format!("{}/data/builder", cwd.display()));
        assert_eq!(c.ib_cache_dir, format!("{}/data/ib_cache", cwd.display()));
    }

    #[test]
    fn parse_strict_rejects_typo() {
        assert_eq!(BuilderMode::parse_strict("SSH"), Some(BuilderMode::Ssh));
        assert_eq!(BuilderMode::parse_strict(" local "), Some(BuilderMode::Local));
        // 写错要能被 API 层变成字段错误，而不是悄悄吞掉
        assert_eq!(BuilderMode::parse_strict("shh"), None);
        assert_eq!(BuilderMode::parse_strict(""), None);
    }

    /// 决策 18：默认清单的键沿用不对称前缀 `IWRT_` / `OWRT_`。
    /// 统一前缀看着整齐，代价是老 `.env` 整套失配（换内网镜像的部署突然又打官方站，还没有报错）。
    #[test]
    fn common_packages_env_keys_keep_the_asymmetric_prefix() {
        assert_eq!(Source::Immortalwrt.common_packages_env_key(), "IWRT_COMMON_PACKAGES");
        assert_eq!(Source::Openwrt.common_packages_env_key(), "OWRT_COMMON_PACKAGES");
        // 与下载基址同一套前缀，别一个 IWRT_ 一个 OWRT_ 混着来
        assert!(Source::Immortalwrt.env_key().starts_with("IWRT_"));
        assert!(Source::Openwrt.env_key().starts_with("OWRT_"));
    }

    /// 决策 3：`.env` 是唯一真源，没有代码兜底清单。
    /// 不钉这条的后果：有人"顺手"加一份 `const DEFAULT_PACKAGES`，
    /// 现象是忘了在 compose 里透传时页面仍有清单，永远查不到"其实没传进来"。
    #[test]
    fn common_packages_default_is_empty_when_env_unset() {
        let _guard = env_guard();
        clear_retired_env();
        std::env::remove_var("IWRT_COMMON_PACKAGES");
        std::env::remove_var("OWRT_COMMON_PACKAGES");
        let c = Config::from_env();
        assert_eq!(c.iwrt_common_packages, "", "未设 = 空清单，不是代码里的某份清单");
        assert_eq!(c.openwrt_common_packages, "");
        assert_eq!(common_packages_default(Source::Immortalwrt), "");
    }

    /// 决策 19：读出来就归一化（小写 + 去重 + 分层排序）。
    /// 大小写敏感会让清单里的 `Curl` 在索引里查不到 → 被误报成「这个包在当前版本不存在」。
    #[test]
    fn common_packages_from_env_are_normalized() {
        let _guard = env_guard();
        clear_retired_env();
        std::env::set_var("IWRT_COMMON_PACKAGES", "Curl curl kmod-crypto-ccm luci-app-ttyd");
        let c = Config::from_env();
        assert_eq!(c.iwrt_common_packages, "luci-app-ttyd curl kmod-crypto-ccm");
        std::env::remove_var("IWRT_COMMON_PACKAGES");
    }

    /// 决策 20：非法 token 丢弃 + 点名（`.env` 没有界面，日志是唯一出口）。
    #[test]
    fn common_packages_bad_tokens_are_reported_not_swallowed() {
        let _guard = env_guard();
        let (kept, bad) = env_common_packages(Source::Immortalwrt);
        assert_eq!(kept, "");
        assert!(bad.is_empty(), "未设时没有清单，也没有要点名的 token：{bad:?}");
        std::env::set_var("OWRT_COMMON_PACKAGES", "curl -dnsmasq luci-app-ddns");
        let (kept, bad) = env_common_packages(Source::Openwrt);
        assert_eq!(kept, "luci-app-ddns curl", "其余包照常生效，只丢坏的那一个");
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].token, "-dnsmasq", "点名的必须是原文（去掉 - 才看得出是删包写法）");
        std::env::remove_var("OWRT_COMMON_PACKAGES");
    }

    /// 包名中文显示数据源基址：未设用默认、末尾斜杠剥掉、含 `@` 或协议不对都回落默认。
    #[test]
    fn pkg_i18n_base_normalizes_and_falls_back() {
        let _guard = env_guard();
        std::env::remove_var(PKG_I18N_BASE_ENV_KEY);
        assert_eq!(pkg_i18n_base(), PKG_I18N_BASE_DEFAULT, "未设时用代码默认");

        std::env::set_var(PKG_I18N_BASE_ENV_KEY, "https://gcore.jsdelivr.net/gh/nrmone/wrt-packages-i18n/");
        assert_eq!(
            pkg_i18n_base(),
            "https://gcore.jsdelivr.net/gh/nrmone/wrt-packages-i18n",
            "末尾斜杠要剥掉（抓取端拼 base@tag 时多个斜杠会出 //）",
        );

        std::env::set_var(PKG_I18N_BASE_ENV_KEY, "https://cdn.jsdelivr.net/gh/nrmone/wrt-packages-i18n@v1");
        assert_eq!(pkg_i18n_base(), PKG_I18N_BASE_DEFAULT, "含 @ 必须回落（会拼出双 @ 的坏 URL）");

        std::env::set_var(PKG_I18N_BASE_ENV_KEY, "ftp://example.com/x");
        assert_eq!(pkg_i18n_base(), PKG_I18N_BASE_DEFAULT, "非 http(s) 协议回落");

        std::env::remove_var(PKG_I18N_BASE_ENV_KEY);
    }
}
