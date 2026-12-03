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

/// 运行期配置。
///
/// **只有这些还来自环境变量**（见 README / .env.example）：
/// `IWRT_LISTEN`、`IWRT_DATA_DIR`、`IWRT_DOWNLOAD_BASE`。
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
    /// SSH 连接参数（现由设置页改，口令明文存 app.db —— README §五/§七）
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
    pub fn from_env() -> Self {
        let base = env_str("IWRT_DOWNLOAD_BASE", "https://downloads.immortalwrt.org")
            .trim_end_matches('/')
            .to_string();
        let data_dir = PathBuf::from(env_str("IWRT_DATA_DIR", "data"));

        // 下面这些是**代码默认值**，不再从环境读；启动后会被 app.db settings 表里的值覆盖
        // （见 `crate::settings::Runtime::load`）。NULL（没存过）就保持这里的默认。
        let mut cfg = Self {
            listen: env_str("IWRT_LISTEN", "0.0.0.0:8080"),
            data_dir,
            download_base: base,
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
        let d = self.data_dir.display().to_string();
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
        let c = Config::from_env();
        assert_eq!(c.listen, "0.0.0.0:8080");
        assert_eq!(c.download_base, "https://downloads.immortalwrt.org");
        // 末尾斜杠必须被削掉，否则拼出来的 URL 会出现 //
        assert!(!c.download_base.ends_with('/'));
        assert_eq!(c.builder_mode, BuilderMode::Local);
        assert_eq!(c.ssh.port, 22);
        assert_eq!(c.ssh.host, "");
        assert!(c.build_jobs.is_none());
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

        // 不设 IWRT_DATA_DIR：默认仍是相对的 data（容器外直接跑二进制的行为不变）
        std::env::remove_var("IWRT_DATA_DIR");
        let c = Config::from_env();
        assert_eq!(c.workdir, "data/builder");
        assert_eq!(c.ib_cache_dir, "data/ib_cache");
    }

    #[test]
    fn parse_strict_rejects_typo() {
        assert_eq!(BuilderMode::parse_strict("SSH"), Some(BuilderMode::Ssh));
        assert_eq!(BuilderMode::parse_strict(" local "), Some(BuilderMode::Local));
        // 写错要能被 API 层变成字段错误，而不是悄悄吞掉
        assert_eq!(BuilderMode::parse_strict("shh"), None);
        assert_eq!(BuilderMode::parse_strict(""), None);
    }
}
