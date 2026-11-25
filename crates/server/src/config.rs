use std::path::PathBuf;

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
    /// 构建机 `ib/` 缓存总量上限（GB）。超了按 LRU 删整个组合目录（见 `build::retention`）
    pub ib_max_gb: u64,
    pub ssh: SshConfig,
}

#[derive(Debug, Clone)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// 构建机上的工作根目录
    pub workdir: String,
    /// 构建机上的 ImageBuilder 下载/解压缓存目录
    pub ib_cache_dir: String,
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
        let workdir = env_str("IWRT_SSH_WORKDIR", "/opt/wrtbuilder").trim_end_matches('/').to_string();

        Self {
            listen: env_str("IWRT_LISTEN", "0.0.0.0:8080"),
            data_dir: PathBuf::from(env_str("IWRT_DATA_DIR", "data")),
            download_base: base,
            auto_refresh: env_bool("IWRT_AUTO_REFRESH", true),
            refresh_interval_hours: env_parse("IWRT_REFRESH_HOURS", 6),
            snapshots_ttl_hours: env_parse("IWRT_SNAPSHOT_TTL_HOURS", 24),
            keep_build_artifacts: env_parse("IWRT_KEEP_BUILD_ARTIFACTS", 10),
            ib_max_gb: env_parse("IWRT_IB_MAX_GB", 20),
            ssh: SshConfig {
                host: env_str("IWRT_SSH_HOST", "builder.example"),
                port: env_parse("IWRT_SSH_PORT", 2223u16),
                user: env_str("IWRT_SSH_USER", "builder"),
                // 口令只从环境读；日志里必须经 redact() 打码后才输出
                password: std::env::var("IWRT_SSH_PASSWORD").unwrap_or_default(),
                workdir: workdir.clone(),
                ib_cache_dir: env_str("IWRT_IB_CACHE_DIR", &format!("{workdir}/ib"))
                    .trim_end_matches('/')
                    .to_string(),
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

    #[test]
    fn defaults_are_usable_without_env() {
        let c = Config::from_env();
        assert_eq!(c.listen, "0.0.0.0:8080");
        assert_eq!(c.download_base, "https://downloads.immortalwrt.org");
        assert_eq!(c.ssh.port, 2223);
        // 末尾斜杠必须被削掉，否则拼出来的 URL 会出现 //
        assert!(!c.download_base.ends_with('/'));
    }

    #[test]
    fn bad_number_falls_back_instead_of_panicking() {
        std::env::set_var("IWRT_KEEP_BUILD_ARTIFACTS", "abc");
        let c = Config::from_env();
        assert_eq!(c.keep_build_artifacts, 10);
        std::env::remove_var("IWRT_KEEP_BUILD_ARTIFACTS");
    }
}
