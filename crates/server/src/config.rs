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
    /// 认 `local` / `ssh`（大小写无关）。认不出回 `Local` 并打一条 warn：
    /// 写错一个字母就回退到旧行为（去连一台根本没起的构建机）更难查。
    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ssh" | "remote" => Self::Ssh,
            "" | "local" => Self::Local,
            other => {
                tracing::warn!(
                    env = "IWRT_BUILDER_MODE",
                    value = other,
                    "不认这个值，按 local 跑（可选：local | ssh）"
                );
                Self::Local
            }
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

/// 运行期配置，全部来自环境变量（见 README / .env.example）。
/// 设计原则：每一项都有可用默认值，单用户场景下开箱即跑；密码只从环境读，绝不写进代码或仓库。
#[derive(Debug, Clone)]
pub struct Config {
    /// 监听地址，默认 0.0.0.0:8080
    pub listen: String,
    /// 数据目录（app.db / cache / thirdparty / builds）
    pub data_dir: PathBuf,
    /// ImmortalWrt 下载站根地址，末尾不带斜杠。换内网镜像只改这一项
    pub download_base: String,
    /// 启动时是否自动抓取版本列表与 target 列表
    pub auto_refresh: bool,
    /// 后台定时刷新间隔（小时）
    pub refresh_interval_hours: u64,
    /// snapshots 元数据超过多少小时视为过期（正式版不过期）
    pub snapshots_ttl_hours: i64,
    /// 保留最近多少个构建的产物，更早的只留日志
    pub keep_build_artifacts: usize,
    /// ImageBuilder `ib/` 缓存总量上限（GB）。超了按 LRU 删整个组合目录（见 `build::retention`）
    pub ib_max_gb: u64,
    /// 构建在本机跑还是 SSH 到远端跑
    pub builder_mode: BuilderMode,
    /// 构建工作根目录：`builds/<id>/` 放每次构建的临时目录，`ib/` 放工具链缓存。
    ///
    /// 以前它在 `SshConfig` 里（叫 `ssh.workdir`），但那等于假设“工作目录在另一台机器”。
    /// 本机模式下它就是 `/data/builder`，`build/` 里那些阶段不该关心这点。
    pub workdir: String,
    /// ImageBuilder 下载与解压的缓存目录（按 版本+target+subtarget 组合复用）
    pub ib_cache_dir: String,
    /// `make image -j<N>` 的 N。`None` = 跑 `nproc`。
    /// 容器加了 CPU/内存限制时要把这个压下来：默认读的宿主机核数。
    pub build_jobs: Option<usize>,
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

fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> T {
    match std::env::var(key).ok().filter(|v| !v.trim().is_empty()) {
        Some(raw) => match raw.trim().parse::<T>() {
            Ok(v) => v,
            Err(_) => {
                tracing::warn!(env = key, value = %raw, "该环境变量不是合法数值，已回退默认值");
                default
            }
        },
        None => default,
    }
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key).ok().filter(|v| !v.trim().is_empty()) {
        Some(raw) => matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        None => default,
    }
}

impl Config {
    pub fn from_env() -> Self {
        let base = env_str("IWRT_DOWNLOAD_BASE", "https://downloads.immortalwrt.org")
            .trim_end_matches('/')
            .to_string();
        let data_dir = PathBuf::from(env_str("IWRT_DATA_DIR", "data"));
        let builder_mode = BuilderMode::parse(&env_str("IWRT_BUILDER_MODE", "local"));

        // 工作根目录的默认值按模式给：
        //   local → 数据目录下的 builder/（跟着 /data 卷走，重建容器不丢工具链缓存）
        //   ssh   → /opt/wrtbuilder（现网 另一台构建机 一直用的那个）
        // 不这样分开写的代价：本机模式默认去写 /opt/wrtbuilder，那里在容器里通常不存盘，
        // 重建容器就重新下 100+ MB 工具链，而且缓存上限那个卷保护也管不到它。
        let workdir_default = match builder_mode {
            BuilderMode::Local => format!("{}/builder", data_dir.display()),
            BuilderMode::Ssh => "/opt/wrtbuilder".to_string(),
        };
        // 旧名 IWRT_SSH_WORKDIR 继续认（现网 .env 里就是它），但打一条 warn 说明改名了：
        // 不认旧名的代价是升级后构建默默换到一个空目录，第一反应会是"缓存没了/工具链坏了"。
        let workdir_raw = {
            let new = std::env::var("IWRT_WORKDIR").ok().filter(|v| !v.trim().is_empty());
            let old = std::env::var("IWRT_SSH_WORKDIR").ok().filter(|v| !v.trim().is_empty());
            match (new, old) {
                (Some(v), _) => v,
                (None, Some(v)) => {
                    tracing::warn!("IWRT_SSH_WORKDIR 已改名 IWRT_WORKDIR（本机/远程都用它），请在 .env 里改过来");
                    v
                }
                (None, None) => workdir_default.clone(),
            }
        };
        let workdir = workdir_raw.trim().trim_end_matches('/').to_string();

        Self {
            listen: env_str("IWRT_LISTEN", "0.0.0.0:8080"),
            data_dir,
            download_base: base,
            auto_refresh: env_bool("IWRT_AUTO_REFRESH", true),
            refresh_interval_hours: env_parse("IWRT_REFRESH_HOURS", 6),
            snapshots_ttl_hours: env_parse("IWRT_SNAPSHOT_TTL_HOURS", 24),
            keep_build_artifacts: env_parse("IWRT_KEEP_BUILD_ARTIFACTS", 10),
            ib_max_gb: env_parse("IWRT_IB_MAX_GB", 20),
            builder_mode,
            workdir: workdir.clone(),
            ib_cache_dir: env_str("IWRT_IB_CACHE_DIR", &format!("{workdir}/ib"))
                .trim_end_matches('/')
                .to_string(),
            // 不写 = 按 nproc；写成 0 或非法值也当没设（见 env_parse 的回退）
            build_jobs: std::env::var("IWRT_BUILD_JOBS")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| *n > 0),
            ssh: SshConfig {
                host: env_str("IWRT_SSH_HOST", "builder.example"),
                port: env_parse("IWRT_SSH_PORT", 2223u16),
                user: env_str("IWRT_SSH_USER", "builder"),
                // 口令只从环境读；日志里必须经 redact() 打码后才输出。
                // local 模式不需要它（启动日志会说明）。
                password: std::env::var("IWRT_SSH_PASSWORD").unwrap_or_default(),
                connect_timeout_secs: env_parse("IWRT_SSH_CONNECT_TIMEOUT", 15u64),
            },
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

    #[test]
    fn defaults_are_usable_without_env() {
        let _guard = env_guard();
        for k in ["IWRT_WORKDIR", "IWRT_SSH_WORKDIR", "IWRT_IB_CACHE_DIR", "IWRT_DATA_DIR"] {
            std::env::remove_var(k);
        }
        let c = Config::from_env();
        assert_eq!(c.listen, "0.0.0.0:8080");
        assert_eq!(c.download_base, "https://downloads.immortalwrt.org");
        assert_eq!(c.ssh.port, 2223);
        // 末尾斜杠必须被削掉，否则拼出来的 URL 会出现 //
        assert!(!c.download_base.ends_with('/'));
    }

    #[test]
    fn bad_number_falls_back_instead_of_panicking() {
        let _guard = env_guard();
        std::env::set_var("IWRT_KEEP_BUILD_ARTIFACTS", "abc");
        let c = Config::from_env();
        assert_eq!(c.keep_build_artifacts, 10);
        std::env::remove_var("IWRT_KEEP_BUILD_ARTIFACTS");
    }

    #[test]
    fn builder_mode_defaults_to_local_and_parses_ssh() {
        let _guard = env_guard();
        std::env::remove_var("IWRT_BUILDER_MODE");
        assert_eq!(Config::from_env().builder_mode, BuilderMode::Local);
        std::env::set_var("IWRT_BUILDER_MODE", "SSH");
        assert_eq!(Config::from_env().builder_mode, BuilderMode::Ssh);
        // 写错不致于挂：回 local，但日志里有 warn
        std::env::set_var("IWRT_BUILDER_MODE", "shh");
        assert_eq!(Config::from_env().builder_mode, BuilderMode::Local);
        std::env::remove_var("IWRT_BUILDER_MODE");
    }

    #[test]
    fn workdir_defaults_follow_the_mode_and_ib_cache_follows_workdir() {
        let _guard = env_guard();
        // local：跟着数据目录走（重建容器不丢工具链缓存）
        std::env::set_var("IWRT_BUILDER_MODE", "local");
        std::env::set_var("IWRT_DATA_DIR", "/data");
        std::env::remove_var("IWRT_WORKDIR");
        std::env::remove_var("IWRT_IB_CACHE_DIR");
        let c = Config::from_env();
        assert_eq!(c.workdir, "/data/builder");
        assert_eq!(c.ib_cache_dir, "/data/builder/ib");

        // ssh：保持现网的 /opt/wrtbuilder，升级不会把别人的构建机目录换掉
        std::env::set_var("IWRT_BUILDER_MODE", "ssh");
        let c = Config::from_env();
        assert_eq!(c.workdir, "/opt/wrtbuilder");
        assert_eq!(c.ib_cache_dir, "/opt/wrtbuilder/ib");

        // compose 里写 ${IWRT_IB_CACHE_DIR:-} 会传**空串**：空串必须回默认，
        // 否则 ib_cache_dir 变成 ""，工具链阶段会去操作一个没有路径的目录
        std::env::set_var("IWRT_WORKDIR", "");
        std::env::set_var("IWRT_IB_CACHE_DIR", "");
        let c = Config::from_env();
        assert_eq!(c.workdir, "/opt/wrtbuilder");
        assert_eq!(c.ib_cache_dir, "/opt/wrtbuilder/ib");

        // 显式覆盖优先于默认，且末尾斜杠会被削掉
        std::env::set_var("IWRT_WORKDIR", "/mnt/fast/build/ ");
        let c = Config::from_env();
        assert_eq!(c.workdir, "/mnt/fast/build");
        assert_eq!(c.ib_cache_dir, "/mnt/fast/build/ib");

        std::env::remove_var("IWRT_BUILDER_MODE");
        std::env::remove_var("IWRT_DATA_DIR");
        std::env::remove_var("IWRT_WORKDIR");
        std::env::remove_var("IWRT_IB_CACHE_DIR");
    }

    #[test]
    fn legacy_ssh_workdir_still_works_but_ib_cache_follows_it() {
        let _guard = env_guard();
        std::env::set_var("IWRT_BUILDER_MODE", "ssh");
        std::env::remove_var("IWRT_WORKDIR");
        std::env::remove_var("IWRT_IB_CACHE_DIR");
        std::env::set_var("IWRT_SSH_WORKDIR", "/srv/builder");
        let c = Config::from_env();
        assert_eq!(c.workdir, "/srv/builder");
        assert_eq!(c.ib_cache_dir, "/srv/builder/ib");
        // 新名优先，避免两边都设时行为不透明
        std::env::set_var("IWRT_WORKDIR", "/srv/new");
        assert_eq!(Config::from_env().workdir, "/srv/new");
        std::env::remove_var("IWRT_SSH_WORKDIR");
        std::env::remove_var("IWRT_WORKDIR");
        std::env::remove_var("IWRT_BUILDER_MODE");
    }

    #[test]
    fn build_jobs_only_set_when_positive() {
        let _guard = env_guard();
        std::env::remove_var("IWRT_BUILD_JOBS");
        assert_eq!(Config::from_env().build_jobs, None);
        std::env::set_var("IWRT_BUILD_JOBS", "4");
        assert_eq!(Config::from_env().build_jobs, Some(4));
        // 0 与非法值都当没设：`-j0` 会被 make 当成“无限并发”
        std::env::set_var("IWRT_BUILD_JOBS", "0");
        assert_eq!(Config::from_env().build_jobs, None);
        std::env::set_var("IWRT_BUILD_JOBS", "abc");
        assert_eq!(Config::from_env().build_jobs, None);
        std::env::remove_var("IWRT_BUILD_JOBS");
    }
}
