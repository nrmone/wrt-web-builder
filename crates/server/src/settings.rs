//! 运行期配置：app.db `settings` 表 + 内存快照 [`Runtime`]。
//!
//! 为什么需要这一层：`Config` 本来是启动时从环境装配的**不可变快照**，32 处通过
//! `&Config` / `self.cfg` 读它。把可调项搬到 Web 设置页后，如果只写库不换快照，
//! 现象是「页面保存了、下一次构建仍用启动时那份 env 值」—— 改了没反应，且没有任何报错。
//!
//! 三条规矩：
//! 1. **NULL = 用代码默认值**：库里没存过的列保持 `Config::from_env()` 的默认，
//!    升级后旧 `.env` 的值不会被播种进来（已确认的取舍），用户去设置页重填一次。
//! 2. **`cfg()` 立即克隆返回**：绝不跨 `await` 持锁。RwLock 的守卫不是 Send，
//!    带着它进异步函数会在编译期挡住，这里是靠约定避免的。
//! 3. **执行器不复用**：谁要用 runner 就 [`make_runner`] 现造。`LocalRunner` 几乎零成本；
//!    `SshRunner` 连接是懒的。这样「改了设置但仍在用旧连接」这类故障直接消失。
//!    代价：体检每次多一次 SSH 握手（几十 ms），构建之间不复用连接（每条构建内部仍复用同一条）。

use std::sync::{Arc, RwLock};

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::config::{self, BuilderMode, Config, Source, SshConfig};
use crate::config::defaults;
use crate::db::{now_ts, Db};
use crate::error::{ApiError, Code};
use crate::pkglist;
use crate::runner::local::LocalRunner;
use crate::runner::ssh::SshRunner;
use crate::runner::Runner;

/// 数值项的合法范围。后端是**唯一**判据；`GET /api/settings` 把这张表原样回显（`limits`），
/// 前端不硬编码范围，避免两边漂移。
pub const LIMITS: &[(&str, i64, i64)] = &[
    ("ib_max_gb", 1, 2000),
    ("repo_cache_max_gb", 1, 2000),
    ("keep_build_artifacts", 0, 200),
    ("build_jobs", 1, 64),
    ("refresh_interval_hours", 1, 168),
    ("snapshots_ttl_hours", 1, 720),
    ("ssh_port", 1, 65535),
    ("ssh_connect_timeout_secs", 1, 300),
];

/// 给前端 / 报错文案用的范围说明（写的是「设错的后果」，不是干巴巴的数字）。
fn limit_hint(field: &str, min: i64, max: i64) -> String {
    let consequence = match field {
        "ib_max_gb" => "太小会在换机型时重新下载约 1.4 GB 工具链；太大则 /data 涨到看不出原因",
        "repo_cache_max_gb" => "太小会让每条第三方包每次都重下；只想本次不缓存请用构建页的「全部重新下载」",
        "keep_build_artifacts" => "设 0 表示构建一成功产物文件就被删，下载接口会回「记录还在、文件没了」。计数**按源各算**：两个源各留最近 N 个，不会一边的构建把另一边的产物挤掉",
        "build_jobs" => "留空 = 按 nproc。容器有 CPU/内存上限时不设，可能把容器 OOM kill（连 Web 一起没）",
        "refresh_interval_hours" => "0 会变成死循环打官方站",
        "snapshots_ttl_hours" => "太小会让页面无谓地一直显示「数据可能过期」",
        "ssh_port" => "端口必须在 1-65535",
        "ssh_connect_timeout_secs" => "太小会在慢网络下误报「连接超时」",
        _ => "超出允许范围",
    };
    format!("允许范围 {min}-{max}；{consequence}")
}

pub fn limits_json() -> Value {
    Value::Object(
        LIMITS
            .iter()
            .map(|(field, min, max)| (field.to_string(), json!({ "min": min, "max": max, "hint": limit_hint(field, *min, *max) })))
            .collect(),
    )
}

/// 一项设置的字段级问题（与 `spec::Problem` 同一形状，走 `detail.errors[]`，
/// 前端 `ApiError.fieldErrors` 已能按 field 标红）。
#[derive(Debug)]
pub struct SettingProblem {
    pub field: &'static str,
    pub code: &'static str,
    pub message: String,
}

impl SettingProblem {
    fn new(field: &'static str, code: &'static str, message: impl Into<String>) -> Self {
        Self { field, code, message: message.into() }
    }
}

/// `PUT /api/settings` 的请求体（PATCH 语义：没传的字段保持不变）。
///
/// 三种输入必须分得清，**不能靠 serde 的 `Option<Option<i64>>`**：
/// serde_json 把「字段缺失」与「显式 null」都解析成外层 `None`（实测：传
/// `{"ib_max_gb": null}` 会把已存的 40 原样留着 —— 用户点「恢复默认」却没反应，
/// 这正是这个功能最难查的一类 bug）。所以 [`SettingsPatch::from_json`] 自己走一遍
/// `Map<String, Value>`：
/// - 缺字段 = 不改
/// - 数值显式 `null` = 清除，回到代码默认
/// - 字符串显式 `""` = 清空（库里存 NULL）；字符串的 `null` 按「不改」处理（清空用 ""）
/// - 未知字段 = 忽略（`data_dir` 传进来也不报错，也不生效）
#[derive(Debug, Default, Clone)]
pub struct SettingsPatch {
    pub builder_mode: Option<String>,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<Option<i64>>,
    pub ssh_user: Option<String>,
    /// `""` = 清空口令；缺省 = 不修改（前端「口令留空表示不修改」就是靠这个语义）
    pub ssh_password: Option<String>,
    pub ssh_connect_timeout_secs: Option<Option<i64>>,
    pub ib_max_gb: Option<Option<i64>>,
    pub repo_cache_max_gb: Option<Option<i64>>,
    pub keep_build_artifacts: Option<Option<i64>>,
    pub build_jobs: Option<Option<i64>>,
    pub auto_refresh: Option<bool>,
    pub refresh_interval_hours: Option<Option<i64>>,
    pub snapshots_ttl_hours: Option<Option<i64>>,
    /// 常用包清单（ImmortalWrt）。三态，语义与其它字段**不一样**，别拿 `text()` 解析：
    /// - 缺字段 = 不改
    /// - `null` = 写 NULL = 从没设过 / 回到 `.env` 默认（设置页的「恢复默认」）
    /// - `""`   = 明确清空 = 生效清单为空，**不会**回落到 `.env` 那份
    ///
    /// 为什么不能像 `ssh_host` 那样把空串压成 NULL：那会把「用户清空」与「从没设过」
    /// 压成同一个状态，现象是清空之后构建页仍显示 `.env` 的 58 个包，
    /// 而且没有任何地方能区分「你清的」和「.env 里就是空的」。
    pub iwrt_common_packages: Option<Option<String>>,
    /// 常用包清单（OpenWrt），三态同上。
    ///
    /// **字段名与 JSON 键都用 `openwrt_common_packages`，不跟数据库列名（`owrt_common_packages`）
    /// 与 `Config` 字段改名**：接口是对外契约，改了等于把所有脚本与浏览器草稿一起打破。
    /// 名字不一致确实别扭，但它别扭在"边界两侧"，不是内部命名漂移。
    pub openwrt_common_packages: Option<Option<String>>,
}

impl SettingsPatch {
    /// 手工解析 PATCH 体。错误信息按字段给（"字段 build_jobs 需要整数或 null"），
    /// 而不是 serde 那种 `invalid type: string, expected a map` 让人猜哪来的。
    pub fn from_json(v: &Value) -> Result<Self, ApiError> {
        let Some(obj) = v.as_object() else {
            return Err(ApiError::bad("请求体必须是 JSON 对象：直接放要改的字段（PATCH 语义，没传的字段不动）"));
        };
        let num = |key: &str| -> Result<Option<Option<i64>>, ApiError> {
            match obj.get(key) {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(None)),
                Some(Value::Number(n)) => n
                    .as_i64()
                    .map(|x| Some(Some(x)))
                    .ok_or_else(|| ApiError::bad(format!("字段 {key} 需要整数（或 null = 恢复默认）"))),
                Some(other) => Err(ApiError::bad(format!(
                    "字段 {key} 需要整数或 null，收到 {}",
                    match other {
                        Value::String(_) => "字符串",
                        Value::Bool(_) => "布尔",
                        _ => "其它类型",
                    }
                ))),
            }
        };
        let text = |key: &str| -> Option<String> {
            obj.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
        };
        // 三态文本：缺字段 / 显式 null / 给值（含空串）三种都要分开，
        // 且非字符串非 null 要**报错**而不是当没传（否则前端误发数组时，
        // 你会看到「保存成功」但清单没变）。
        let text_or_clear = |key: &str| -> Result<Option<Option<String>>, ApiError> {
            match obj.get(key) {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(None)),
                Some(Value::String(s)) => Ok(Some(Some(s.clone()))),
                Some(other) => Err(ApiError::bad(format!(
                    "字段 {key} 需要字符串或 null，收到 {}",
                    match other {
                        Value::Number(_) => "数字",
                        Value::Bool(_) => "布尔",
                        _ => "其它类型",
                    }
                ))),
            }
        };
        let flag = |key: &str| -> Option<bool> { obj.get(key).and_then(|x| x.as_bool()) };

        Ok(Self {
            builder_mode: text("builder_mode"),
            ssh_host: text("ssh_host"),
            ssh_port: num("ssh_port")?,
            ssh_user: text("ssh_user"),
            ssh_password: text("ssh_password"),
            ssh_connect_timeout_secs: num("ssh_connect_timeout_secs")?,
            ib_max_gb: num("ib_max_gb")?,
            repo_cache_max_gb: num("repo_cache_max_gb")?,
            keep_build_artifacts: num("keep_build_artifacts")?,
            build_jobs: num("build_jobs")?,
            auto_refresh: flag("auto_refresh"),
            refresh_interval_hours: num("refresh_interval_hours")?,
            snapshots_ttl_hours: num("snapshots_ttl_hours")?,
            iwrt_common_packages: text_or_clear("iwrt_common_packages")?,
            openwrt_common_packages: text_or_clear("openwrt_common_packages")?,
        })
    }

    /// 完全没带任何字段 → 报错，避免「前端漏序列化」变成一次静默的空保存
    pub fn is_empty(&self) -> bool {
        self.builder_mode.is_none()
            && self.ssh_host.is_none()
            && self.ssh_port.is_none()
            && self.ssh_user.is_none()
            && self.ssh_password.is_none()
            && self.ssh_connect_timeout_secs.is_none()
            && self.ib_max_gb.is_none()
            && self.repo_cache_max_gb.is_none()
            && self.keep_build_artifacts.is_none()
            && self.build_jobs.is_none()
            && self.auto_refresh.is_none()
            && self.refresh_interval_hours.is_none()
            && self.snapshots_ttl_hours.is_none()
            && self.iwrt_common_packages.is_none()
            && self.openwrt_common_packages.is_none()
    }

    /// 对 patch 自身校验（范围、模式拼写）。返回按字段的问题清单，不改动任何东西。
    pub fn validate(&self) -> Vec<SettingProblem> {
        let mut out = Vec::new();
        if let Some(mode) = &self.builder_mode {
            if BuilderMode::parse_strict(mode).is_none() {
                out.push(SettingProblem::new(
                    "builder_mode",
                    "invalid_mode",
                    "只能是 local（构建就在本容器里跑）或 ssh（另一台构建机）",
                ));
            }
        }
        // 常用包：非法 token **按 field 报错，不静默删**（决策 13）。
        // 静默删的后果：用户写 `curl，htop`（中文逗号），保存"成功"了，
        // 构建页少一个按钮、构建时也没这个包，而日志里一个字都没有。
        // `.env` 那条路相反：那边丢弃 + 启动日志点名（见 config::env_common_packages）。
        for (field, raw) in [
            ("iwrt_common_packages", &self.iwrt_common_packages),
            ("openwrt_common_packages", &self.openwrt_common_packages),
        ] {
            let Some(Some(v)) = raw else { continue };
            for bad in pkglist::normalize(v).1 {
                out.push(SettingProblem::new(field, "invalid_package_token", bad.message()));
            }
        }
        for (field, v) in [
            ("ib_max_gb", self.ib_max_gb),
            ("repo_cache_max_gb", self.repo_cache_max_gb),
            ("keep_build_artifacts", self.keep_build_artifacts),
            ("build_jobs", self.build_jobs),
            ("refresh_interval_hours", self.refresh_interval_hours),
            ("snapshots_ttl_hours", self.snapshots_ttl_hours),
            ("ssh_port", self.ssh_port),
            ("ssh_connect_timeout_secs", self.ssh_connect_timeout_secs),
        ] {
            let Some(Some(v)) = v else { continue };
        if let Some((_, min, max)) = LIMITS.iter().find(|(f, ..)| *f == field) {
                if v < *min || v > *max {
                    out.push(SettingProblem::new(field, "out_of_range", limit_hint(field, *min, *max)));
                }
            }
        }
        // host/user 非空的跨字段规则在「合并态」上判（见 Runtime::apply）：
        // 只改口令时不该被「库里 host 恰好为空」误拦，但切到 ssh 且合并后仍为空必须拦。
        out
    }
}

/// 把 patch 应用到一份配置快照上（不做校验，调用方先 `validate`）。
fn apply_to(cfg: &mut Config, p: &SettingsPatch) {
    if let Some(mode) = &p.builder_mode {
        if let Some(m) = BuilderMode::parse_strict(mode) {
            cfg.builder_mode = m;
        }
    }
    if let Some(v) = &p.ssh_host {
        cfg.ssh.host = v.trim().to_string();
    }
    if let Some(Some(v)) = p.ssh_port {
        cfg.ssh.port = v as u16;
    } else if let Some(None) = p.ssh_port {
        cfg.ssh.port = defaults::SSH_PORT;
    }
    if let Some(v) = &p.ssh_user {
        cfg.ssh.user = v.trim().to_string();
    }
    if let Some(v) = &p.ssh_password {
        cfg.ssh.password = v.clone();
    }
    if let Some(v) = p.ssh_connect_timeout_secs {
        cfg.ssh.connect_timeout_secs = v.unwrap_or(defaults::SSH_CONNECT_TIMEOUT_SECS as i64) as u64;
    }
    if let Some(v) = p.ib_max_gb {
        cfg.ib_max_gb = v.unwrap_or(defaults::IB_MAX_GB as i64) as u64;
    }
    if let Some(v) = p.repo_cache_max_gb {
        cfg.repo_cache_max_gb = v.unwrap_or(defaults::REPO_CACHE_MAX_GB as i64) as u64;
    }
    if let Some(v) = p.keep_build_artifacts {
        cfg.keep_build_artifacts = v.unwrap_or(defaults::KEEP_BUILD_ARTIFACTS as i64) as usize;
    }
    if let Some(v) = p.build_jobs {
        cfg.build_jobs = v.map(|n| n as usize).filter(|n| *n > 0);
    }
    if let Some(v) = p.auto_refresh {
        cfg.auto_refresh = v;
    }
    if let Some(v) = p.refresh_interval_hours {
        cfg.refresh_interval_hours = v.unwrap_or(defaults::REFRESH_INTERVAL_HOURS as i64) as u64;
    }
    if let Some(v) = p.snapshots_ttl_hours {
        cfg.snapshots_ttl_hours = v.unwrap_or(defaults::SNAPSHOT_TTL_HOURS);
    }
    // 常用包：给值 → 存归一化结果（小写、去重、分层排序）；
    // null → 回到 .env 默认（现读环境变量，见 config::common_packages_default）。
    // 这里能直接 normalize 是因为调用方（Runtime::apply）先跑过 validate，非法 token 到不了这一步。
    if let Some(Some(v)) = &p.iwrt_common_packages {
        cfg.iwrt_common_packages = pkglist::join(&pkglist::normalize(v).0);
    } else if let Some(None) = p.iwrt_common_packages {
        cfg.iwrt_common_packages = config::common_packages_default(Source::Immortalwrt);
    }
    if let Some(Some(v)) = &p.openwrt_common_packages {
        cfg.owrt_common_packages = pkglist::join(&pkglist::normalize(v).0);
    } else if let Some(None) = p.openwrt_common_packages {
        cfg.owrt_common_packages = config::common_packages_default(Source::Openwrt);
    }
    // workdir / ib_cache_dir 永远来自数据目录派生，设置页碰不到它们
    cfg.derive_paths();
}

/// 读 settings 行并把非 NULL 列覆盖到 `base` 上（行不存在 = 全部用默认）。
async fn overlay(db: &Db, mut cfg: Config) -> Result<Config, ApiError> {
    let row = {
        let g = db.lock().await;
        g.query_row(
            "SELECT builder_mode, ssh_host, ssh_port, ssh_user, ssh_password, ssh_connect_timeout_secs,
                    ib_max_gb, repo_cache_max_gb, keep_build_artifacts, build_jobs,
                    auto_refresh, refresh_interval_hours, snapshots_ttl_hours,
                    iwrt_common_packages, owrt_common_packages
             FROM settings WHERE id=1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                    r.get::<_, Option<i64>>(10)?,
                    r.get::<_, Option<i64>>(11)?,
                    r.get::<_, Option<i64>>(12)?,
                    r.get::<_, Option<String>>(13)?,
                    r.get::<_, Option<String>>(14)?,
                ))
            },
        )
        .optional()
        .map_err(|e| ApiError::internal(format!("读取设置失败：{e}")))?
    };
    // 15 列按 SELECT 顺序：mode, host, port, user, password, connect_timeout,
    //                    ib, repo, keep, jobs, auto_refresh, refresh_hours, ttl,
    //                    iwrt_common, owrt_common
    let Some((mode, host, port, user, pass, timeout, ib, repo, keep, jobs, auto, hours, ttl, iwrt_common, owrt_common)) = row
    else {
        cfg.derive_paths();
        return Ok(cfg);
    };
    if let Some(m) = BuilderMode::parse_strict(&mode) {
        cfg.builder_mode = m;
    }
    if let Some(v) = host {
        cfg.ssh.host = v;
    }
    if let Some(v) = port {
        cfg.ssh.port = v as u16;
    }
    if let Some(v) = user {
        cfg.ssh.user = v;
    }
    if let Some(v) = pass {
        cfg.ssh.password = v;
    }
    if let Some(v) = timeout {
        cfg.ssh.connect_timeout_secs = v.max(1) as u64;
    }
    if let Some(v) = ib {
        cfg.ib_max_gb = v.max(1) as u64;
    }
    if let Some(v) = repo {
        cfg.repo_cache_max_gb = v.max(1) as u64;
    }
    if let Some(v) = keep {
        cfg.keep_build_artifacts = v.max(0) as usize;
    }
    cfg.build_jobs = jobs.filter(|n| *n > 0).map(|n| n as usize);
    if let Some(v) = ttl {
        cfg.snapshots_ttl_hours = v;
    }
    if let Some(v) = hours {
        cfg.refresh_interval_hours = v.max(1) as u64;
    }
    cfg.auto_refresh = match auto {
        None => defaults::AUTO_REFRESH, // 没存过 = 代码默认（开）
        Some(n) => n != 0,
    };
    // 常用包的三态：**只有非 NULL 才覆盖**。NULL = 从没设过 → 保留 .env 那份；
    // 空串是有效值（用户明确清空），必须原样覆盖 —— 用 `filter(|s| !s.is_empty())`
    // 之类的写法就会把「清空」变成「回落 .env 默认」，那是本功能最难的 bug。
    // 库里存的清单也归一化一遍（决策 4：首次从 .env 取值也重排）：
    // 不重排的话，旧值在排序规则改动前后会显示成两种顺序，看着像清单被人动过。
    if let Some(v) = iwrt_common {
        cfg.iwrt_common_packages = pkglist::join(&pkglist::normalize(&v).0);
    }
    if let Some(v) = owrt_common {
        cfg.owrt_common_packages = pkglist::join(&pkglist::normalize(&v).0);
    }
    cfg.derive_paths();
    Ok(cfg)
}

/// 运行期配置持有者：一份可随时替换的 `Config` 快照。
///
/// `App`、流水线薄壳、体检、刷新循环都从这里取，**不要在别处缓存 Config**。
pub struct Runtime {
    cfg: RwLock<Config>,
}

impl Runtime {
    /// env/代码默认 → settings 行覆盖 → 派生路径。
    pub async fn load(db: &Db) -> Result<Self, ApiError> {
        let cfg = overlay(db, Config::from_env()).await?;
        Ok(Self { cfg: RwLock::new(cfg) })
    }

    /// 直接用一份现成的 `Config` 起步（**测试专用**：真机测试用 struct literal 造 Config，
    /// 不经过 env/DB）。生产路径一律走 [`Runtime::load`]。
    pub fn with_cfg(cfg: Config) -> Self {
        Self { cfg: RwLock::new(cfg) }
    }

    /// 立即克隆返回。绝不跨 await 持锁（守卫不是 Send）。
    pub fn cfg(&self) -> Config {
        self.cfg.read().expect("配置锁中毒").clone()
    }

    /// 校验 → 落库 → 换内存快照。校验失败不落库也不换快照。
    /// 返回保存后的完整快照，接口直接回给前端。
    pub async fn apply(&self, db: &Db, patch: &SettingsPatch) -> Result<Config, ApiError> {
        if patch.is_empty() {
            return Err(ApiError::bad("没有任何字段被提交：检查前端序列化是否漏了字段"));
        }
        let problems = patch.validate();
        if !problems.is_empty() {
            let errors: Vec<Value> = problems
                .iter()
                .map(|p| json!({ "field": p.field, "code": p.code, "message": p.message }))
                .collect();
            return Err(ApiError::bad_with(Code::InvalidRequest, "设置有问题，改完再保存", json!({ "errors": errors })));
        }

        // 合并态：当前快照 + patch。跨字段规则（mode=ssh 必须有 host/user）在合并态上判，
        // 否则「只改口令、mode 早就是 ssh」会被 host 为空误拦。
        let mut merged = self.cfg();
        apply_to(&mut merged, patch);
        let mut cross = Vec::new();
        if merged.builder_mode == BuilderMode::Ssh {
            if merged.ssh.host.trim().is_empty() {
                cross.push(SettingProblem::new("ssh_host", "required", "切到 ssh 必须填构建机地址，否则每次构建都会在体检阶段报 ssh_connect_failed"));
            }
            if merged.ssh.user.trim().is_empty() {
                cross.push(SettingProblem::new("ssh_user", "required", "切到 ssh 必须填构建机用户名，否则每次构建都会在体检阶段报 ssh_connect_failed"));
            }
        }
        if !cross.is_empty() {
            let errors: Vec<Value> = cross
                .iter()
                .map(|p| json!({ "field": p.field, "code": p.code, "message": p.message }))
                .collect();
            return Err(ApiError::bad_with(Code::InvalidRequest, "ssh 模式缺少必填项", json!({ "errors": errors })));
        }

        persist(db, patch, &merged).await?;
        *self.cfg.write().expect("配置锁中毒") = merged.clone();
        Ok(merged)
    }
}

/// 把 patch 里**带了的**字段写进 settings 行（没带的列不动 = PATCH 语义）。
/// 显式 null 的数值列写 NULL（= 回到代码默认），空串的文本列写 NULL（= 清空）。
async fn persist(db: &Db, patch: &SettingsPatch, merged: &Config) -> Result<(), ApiError> {
    // 先保证行存在（列都取当前合并态的值），再按 patch 覆盖。
    // 两步放一个连接守卫里做，中途不会看到半成品行。
    let mut assignments: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    let mut push = |col: &str, v: rusqlite::types::Value| {
        assignments.push(format!("{col}=?"));
        vals.push(v);
    };
    use rusqlite::types::Value as RV;
    if patch.builder_mode.is_some() {
        push("builder_mode", RV::Text(merged.builder_mode.as_str().to_string()));
    }
    if let Some(v) = &patch.ssh_host {
        push("ssh_host", text_or_null(v));
    }
    if let Some(v) = patch.ssh_port {
        push("ssh_port", int_or_null(v));
    }
    if let Some(v) = &patch.ssh_user {
        push("ssh_user", text_or_null(v));
    }
    if let Some(v) = &patch.ssh_password {
        push("ssh_password", text_or_null(v));
    }
    if let Some(v) = patch.ssh_connect_timeout_secs {
        push("ssh_connect_timeout_secs", int_or_null(v));
    }
    if let Some(v) = patch.ib_max_gb {
        push("ib_max_gb", int_or_null(v));
    }
    if let Some(v) = patch.repo_cache_max_gb {
        push("repo_cache_max_gb", int_or_null(v));
    }
    if let Some(v) = patch.keep_build_artifacts {
        push("keep_build_artifacts", int_or_null(v));
    }
    if let Some(v) = patch.build_jobs {
        push("build_jobs", int_or_null(v));
    }
    if let Some(v) = patch.auto_refresh {
        push("auto_refresh", RV::Integer(i64::from(v)));
    }
    if let Some(v) = patch.refresh_interval_hours {
        push("refresh_interval_hours", int_or_null(v));
    }
    if let Some(v) = patch.snapshots_ttl_hours {
        push("snapshots_ttl_hours", int_or_null(v));
    }
    // 常用包：写 merged 里已归一化的值，**空串原样写空串**（不能走 text_or_null，
    // 那会把「明确清空」写成 NULL = 「从没设过」，构建页就又显示 .env 那份了）。
    // null → 写 NULL，下一次取值回到 .env。
    if let Some(v) = &patch.iwrt_common_packages {
        push("iwrt_common_packages", match v {
            Some(_) => RV::Text(merged.iwrt_common_packages.clone()),
            None => RV::Null,
        });
    }
    if let Some(v) = &patch.openwrt_common_packages {
        push("owrt_common_packages", match v {
            Some(_) => RV::Text(merged.owrt_common_packages.clone()),
            None => RV::Null,
        });
    }

    let g = db.lock().await;
    g.execute(
        "INSERT INTO settings(id, builder_mode, updated_at) VALUES(1,'local',?1)
         ON CONFLICT(id) DO UPDATE SET updated_at=excluded.updated_at",
        params![now_ts()],
    )
    .map_err(|e| ApiError::internal(format!("写入设置失败：{e}")))?;
    if !assignments.is_empty() {
        let sql = format!("UPDATE settings SET {} WHERE id=1", assignments.join(", "));
        let refs: Vec<&dyn rusqlite::ToSql> = vals.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        g.execute(&sql, rusqlite::params_from_iter(refs))
            .map_err(|e| ApiError::internal(format!("写入设置失败：{e}")))?;
    }
    Ok(())
}

fn text_or_null(s: &str) -> rusqlite::types::Value {
    let t = s.trim();
    if t.is_empty() {
        rusqlite::types::Value::Null
    } else {
        rusqlite::types::Value::Text(t.to_string())
    }
}

fn int_or_null(v: Option<i64>) -> rusqlite::types::Value {
    match v {
        Some(n) => rusqlite::types::Value::Integer(n),
        None => rusqlite::types::Value::Null,
    }
}

/// 读 settings 行里常用包那两列：**列缺失 / 行不存在 / 列 NULL 都是 `None`**（= 从没设过）。
///
/// 为什么要单独读一遍而不是只看 `Config` 里的生效值：生效值把三态压扁成一串名字，
/// 分不出「NULL（用 .env）」与「`''`（用户明确清空）」—— 界面要显示「已清空」徽章、
/// 「恢复默认」按钮要不要置灰，都只有库里那一列能回答。
pub async fn stored_common_packages(db: &Db) -> Result<(Option<String>, Option<String>), ApiError> {
    let g = db.lock().await;
    let row = g
        .query_row(
            "SELECT iwrt_common_packages, owrt_common_packages FROM settings WHERE id=1",
            [],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(|e| ApiError::internal(format!("读取常用包设置失败：{e}")))?;
    Ok(row.unwrap_or((None, None)))
}

/// 单个源的常用包回显（GET / PUT 共用，见 [`common_packages_json`]）。
fn common_packages_entry(source: Source, effective: &str, stored: Option<&String>) -> Value {
    let default = config::common_packages_default(source);
    // 三态：NULL（stored=None）= 用 .env；''（含只有空白）= 明确清空；其余 = 已自定义。
    let cleared = stored.map(|s| s.trim().is_empty()).unwrap_or(false);
    let from = match stored {
        None => "env",
        Some(s) if s.trim().is_empty() => "empty",
        Some(_) => "db",
    };
    // .env 也没配 → 默认就是空（决策 3），此时 from 说 "env" 等于什么都没说，
    // 直接标 "empty"，界面文案就是「清单为空，去设置页或用 IWRT_COMMON_PACKAGES 配」。
    let from = if from == "env" && default.is_empty() { "empty" } else { from };
    let count = effective.split_whitespace().count();
    let default_count = default.split_whitespace().count();
    json!({
        "source": source.slug(),
        "label": source.label(),
        "env_key": source.common_packages_env_key(),
        "value": effective,
        "count": count,
        "default": default,
        "default_count": default_count,
        "from": from,
        // 「已清空」必须显式给：界面只比 value 是否为空分不出「你清的」和「.env 就是空的」
        "cleared": cleared,
        // 恢复默认能不能按：.env 没配时默认是空清单，按了等于清空，得说明而不是无声
        "restore_default_available": default_count > 0,
    })
}

/// GET / PUT 共用的 `common_packages` 回显（两处各写一遍一定会漂）。
///
/// `value` = 当前生效清单（DB 非 NULL 用 DB，否则用 .env 归一化结果）；
/// `default` = .env 归一化结果；`from` / `cleared` 来自库里那一列的三态。
pub fn common_packages_json(cfg: &Config, stored: (Option<String>, Option<String>)) -> Value {
    json!({
        "immortalwrt": common_packages_entry(Source::Immortalwrt, &cfg.iwrt_common_packages, stored.0.as_ref()),
        "openwrt": common_packages_entry(Source::Openwrt, &cfg.owrt_common_packages, stored.1.as_ref()),
    })
}

/// 按当前模式现造执行器（以前这段 match 在 main.rs 里，启动时被烤死：
/// 页面切成 ssh，构建仍在**本容器**里跑，体检与日志的措辞也跟着错）。
///
/// 不复用是故意的：`LocalRunner` 几乎零成本；`SshRunner` 连接是懒的
/// （`session: Mutex<Option<Session>>`）。每次现造，「改了设置仍走旧连接」
/// 这一类故障直接消失。代价见模块头。
pub fn make_runner(cfg: &Config) -> Arc<dyn Runner> {
    match cfg.builder_mode {
        BuilderMode::Local => Arc::new(LocalRunner::new()),
        BuilderMode::Ssh => Arc::new(SshRunner::new(cfg.ssh.clone())),
    }
}

/// 「测试连接」的结果。永不 Err：连不上本身是数据（表单还没保存，错了也要能看清错在哪）。
#[derive(Debug, serde::Serialize)]
pub struct SshTestResult {
    pub ok: bool,
    /// ok | ssh_connect_failed | ssh_auth_failed | ssh_timeout
    pub code: &'static str,
    pub message: String,
    /// 下一步怎么办（按 code 给方向，照 `docs/api.md` §9 那张表）
    pub fix: String,
    pub addr: String,
    pub duration_ms: u64,
}

/// `POST /api/settings/ssh-test` 的 body：表单当前 draft（**未保存**的值）。
/// 口令缺省 = 用库里已存口令（只改端口再测就不用重输）。
#[derive(Debug, Default, serde::Deserialize)]
pub struct SshTestDraft {
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<i64>,
    #[serde(default)]
    pub ssh_user: Option<String>,
    #[serde(default)]
    pub ssh_password: Option<String>,
    #[serde(default)]
    pub ssh_connect_timeout_secs: Option<i64>,
}

impl SshTestDraft {
    /// draft 叠在已存配置上（缺的字段用已存值）。范围外的 draft 数值直接取已存值——
    /// 测试按钮不该因为一个越界输入就整个报错，表单那边会标红。
    pub fn into_config(self, saved: &SshConfig) -> SshConfig {
        SshConfig {
            host: self.ssh_host.filter(|v| !v.trim().is_empty()).map(|v| v.trim().to_string()).unwrap_or(saved.host.clone()),
            port: self.ssh_port.filter(|v| (1..=65535).contains(v)).map(|v| v as u16).unwrap_or(saved.port),
            user: self.ssh_user.filter(|v| !v.trim().is_empty()).map(|v| v.trim().to_string()).unwrap_or(saved.user.clone()),
            password: self.ssh_password.unwrap_or_else(|| saved.password.clone()),
            connect_timeout_secs: self
                .ssh_connect_timeout_secs
                .filter(|v| (1..=300).contains(v))
                .unwrap_or(saved.connect_timeout_secs as i64)
                .max(1) as u64,
        }
    }
}

/// 测**表单里未保存的值**（含刚输入的口令）：`make_runner` → `echo iwrt-ok`。
/// 超时算法与体检一致（`connect_timeout_secs + 5`，见 `build::envcheck`）。
pub async fn ssh_test(ssh: &SshConfig) -> SshTestResult {
    let started = std::time::Instant::now();
    let addr = format!("{}:{}", ssh.host, ssh.port);
    let secs = ssh.connect_timeout_secs.max(1) + 5;
    let mut cfg = Config::from_env();
    cfg.builder_mode = BuilderMode::Ssh;
    cfg.ssh = ssh.clone();
    let runner = make_runner(&cfg);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(secs),
        runner.exec(&format!("echo {}", crate::spec::sh_quote("iwrt-ok"))),
    )
    .await;

    let (ok, code, message, fix) = match outcome {
        Err(_) => (
            false,
            "ssh_timeout",
            format!("连接或执行超时（{secs}s）"),
            "端口开着但没响应：检查中间防火墙是否只做了一半放行，或把连接超时改大一点再试".to_string(),
        ),
        Ok(Err(err)) => {
            let (code, fix) = crate::build::envcheck::classify_ssh_failure(&addr, &err.to_string());
            (false, code, err.to_string(), fix)
        }
        Ok(Ok(out)) if out.stdout.trim() != "iwrt-ok" => (
            false,
            "ssh_connect_failed",
            format!("命令有回显但没有预期内容：{:?}", out.stdout.trim()),
            "能连上但执行异常：检查构建机的 shell 是否被限制（登录 shell、rbash）".to_string(),
        ),
        Ok(Ok(_)) => (true, "ok", "连接成功，已在这台构建机上执行过 echo".to_string(), String::new()),
    };

    SshTestResult {
        ok,
        code,
        message,
        fix,
        addr,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn patch_json(v: serde_json::Value) -> SettingsPatch {
        SettingsPatch::from_json(&v).unwrap()
    }

    #[tokio::test]
    async fn null_row_and_missing_row_both_give_code_defaults() {
        // 没有 settings 行：全部代码默认
        let d = db::open_memory().unwrap();
        let r = Runtime::load(&d).await.unwrap();
        let c = r.cfg();
        assert_eq!(c.builder_mode, BuilderMode::Local);
        assert_eq!(c.keep_build_artifacts, 10);
        assert_eq!(c.build_jobs, None, "build_jobs 空 = nproc");
        assert!(c.auto_refresh);
        assert_eq!(c.ssh.port, 22);
        // 派生路径与设置无关，来自数据目录；且必须绝对（本机模式子进程 cwd 固定在 /）
        assert!(
            c.workdir.ends_with("/data/builder") && c.workdir.starts_with('/'),
            "派生路径与设置无关，来自数据目录：{}",
            c.workdir
        );

        // 只存了部分列：其余仍是默认
        {
            let g = d.lock().await;
            g.execute("INSERT INTO settings(id,builder_mode,ssh_host,updated_at) VALUES(1,'ssh','10.1.1.9',1)", []).unwrap();
        }
        let r = Runtime::load(&d).await.unwrap();
        let c = r.cfg();
        assert_eq!(c.builder_mode, BuilderMode::Ssh);
        assert_eq!(c.ssh.host, "10.1.1.9");
        assert_eq!(c.ssh.port, 22, "没存的列回默认");
        assert_eq!(c.keep_build_artifacts, 10);
    }

    #[tokio::test]
    async fn out_of_range_gives_field_errors_and_changes_nothing() {
        let d = db::open_memory().unwrap();
        let r = Runtime::load(&d).await.unwrap();
        let p = patch_json(json!({ "ib_max_gb": 0, "refresh_interval_hours": 999 }));
        let e = r.apply(&d, &p).await.unwrap_err();
        assert_eq!(e.status(), salvo::http::StatusCode::BAD_REQUEST);
        let body = e.to_json();
        let fields: Vec<&str> = body["error"]["detail"]["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["field"].as_str().unwrap())
            .collect();
        assert!(fields.contains(&"ib_max_gb") && fields.contains(&"refresh_interval_hours"), "{body}");
        // 没落库、也没换快照
        assert_eq!(r.cfg().ib_max_gb, 20);
        let g = d.lock().await;
        let n: i64 = g.query_row("SELECT COUNT(*) FROM settings", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "校验失败绝不能先落库");
    }

    #[tokio::test]
    async fn apply_is_visible_to_cfg_immediately_and_persists() {
        let d = db::open_memory().unwrap();
        let r = Runtime::load(&d).await.unwrap();
        let p = patch_json(json!({
            "builder_mode": "ssh",
            "ssh_host": "192.168.1.9",
            "ssh_port": 2223,
            "ssh_user": "builder",
            "ssh_password": "dum$pw",
            "keep_build_artifacts": 3,
            "build_jobs": 16,
            "auto_refresh": false,
        }));
        let after = r.apply(&d, &p).await.unwrap();
        assert_eq!(after.builder_mode, BuilderMode::Ssh);
        assert_eq!(after.ssh.password, "dum$pw", "口令按设计明文进内存快照（落 app.db）");
        assert_eq!(after.keep_build_artifacts, 3);
        assert_eq!(after.build_jobs, Some(16));
        assert!(!after.auto_refresh);
        // 立刻可见：再取一次就是新值
        let c2 = r.cfg();
        assert_eq!(c2.ib_max_gb, 20, "没动的字段保持默认");
        assert_eq!(c2.ssh.port, 2223);

        // 重启语义：换一个 Runtime 从同一个库读，值还在
        let r2 = Runtime::load(&d).await.unwrap();
        let c3 = r2.cfg();
        assert_eq!(c3.builder_mode, BuilderMode::Ssh);
        assert_eq!(c3.ssh.host, "192.168.1.9");
        assert_eq!(c3.ssh.user, "builder");
        assert_eq!(c3.build_jobs, Some(16));
        assert!(!c3.auto_refresh);
    }

    #[tokio::test]
    async fn ssh_mode_requires_host_and_user_on_merged_state() {
        let d = db::open_memory().unwrap();
        let r = Runtime::load(&d).await.unwrap();
        // 只切模式、没有 host/user → 拦
        let p = patch_json(json!({ "builder_mode": "ssh" }));
        let e = r.apply(&d, &p).await.unwrap_err();
        let body = e.to_json();
        let fields: Vec<&str> = body["error"]["detail"]["errors"].as_array().unwrap().iter().map(|x| x["field"].as_str().unwrap()).collect();
        assert!(fields.contains(&"ssh_host") && fields.contains(&"ssh_user"), "{body}");
        assert_eq!(r.cfg().builder_mode, BuilderMode::Local, "被拦下时不能已经切了模式");

        // 补齐后能存；之后再只改口令，不会被 host 为空误拦
        let p = patch_json(json!({ "builder_mode": "ssh", "ssh_host": "h", "ssh_user": "u" }));
        r.apply(&d, &p).await.unwrap();
        let p = patch_json(json!({ "ssh_password": "again" }));
        let after = r.apply(&d, &p).await.unwrap();
        assert_eq!(after.ssh.host, "h");
        assert_eq!(after.ssh.password, "again");
    }

    #[tokio::test]
    async fn patch_semantics_keep_omitted_fields_and_null_resets() {
        let d = db::open_memory().unwrap();
        let r = Runtime::load(&d).await.unwrap();
        r.apply(&d, &patch_json(json!({ "ib_max_gb": 40, "ssh_password": "p1" }))).await.unwrap();
        // 只带 keep：别的不动（口令不会被误清空）
        r.apply(&d, &patch_json(json!({ "keep_build_artifacts": 1 }))).await.unwrap();
        let c = r.cfg();
        assert_eq!(c.ib_max_gb, 40);
        assert_eq!(c.ssh.password, "p1", "PUT 没带 ssh_password 绝不能清空口令");
        // 显式 null = 回到代码默认
        r.apply(&d, &patch_json(json!({ "ib_max_gb": null, "build_jobs": null }))).await.unwrap();
        assert_eq!(r.cfg().ib_max_gb, 20);
        // 空串口令 = 清空
        r.apply(&d, &patch_json(json!({ "ssh_password": "" }))).await.unwrap();
        assert_eq!(r.cfg().ssh.password, "");
    }

    #[tokio::test]
    async fn empty_patch_is_rejected() {
        let d = db::open_memory().unwrap();
        let r = Runtime::load(&d).await.unwrap();
        let e = r.apply(&d, &patch_json(json!({}))).await.unwrap_err();
        assert_eq!(e.code(), "invalid_request");
    }

    #[test]
    fn mode_typo_is_a_field_error_not_a_silent_local() {
        let p = patch_json(json!({ "builder_mode": "shh" }));
        let probs = p.validate();
        assert!(probs.iter().any(|x| x.field == "builder_mode"), "{probs:?}");
    }

    // ---------------- 常用包清单：三态与归一化（决策 2 / 4 / 13 / 21） ----------------

    /// 读回库里那两列（三态的真相只在库里）。
    async fn stored(d: &Db) -> (Option<String>, Option<String>) {
        stored_common_packages(d).await.unwrap()
    }

    /// 三态在**库**上的落点。这是本功能最容易静默错的地方：
    /// 把「清空」和「从没设过」压成一个状态，现象就是
    /// 「设置页清空了，构建页的常用包区还是 .env 里那 58 个」，而且没有任何地方能分辨。
    #[tokio::test]
    async fn common_packages_are_tri_state_in_db() {
        let d = db::open_memory().unwrap();
        let mut base = Config::from_env();
        base.iwrt_common_packages = "env-a env-b".into();
        base.owrt_common_packages = "owrt-a".into();

        // ① 没有 settings 行 → 原样用 .env（base）
        let cfg = overlay(&d, base.clone()).await.unwrap();
        assert_eq!(cfg.iwrt_common_packages, "env-a env-b", "没有 settings 行 = 从没设过 → 取 .env");

        // ② 行在、两列 NULL → 同样是「从没设过」
        {
            let g = d.lock().await;
            g.execute("INSERT INTO settings(id,builder_mode,updated_at) VALUES(1,'local',1)", []).unwrap();
        }
        let cfg = overlay(&d, base.clone()).await.unwrap();
        assert_eq!(cfg.iwrt_common_packages, "env-a env-b", "NULL 列必须等于「从没设过」，不是空清单");

        // ③ '' → 明确清空 = 生效清单为空，**不回落** .env
        {
            let g = d.lock().await;
            g.execute("UPDATE settings SET iwrt_common_packages='' WHERE id=1", []).unwrap();
        }
        let cfg = overlay(&d, base.clone()).await.unwrap();
        assert_eq!(cfg.iwrt_common_packages, "", "'' 被当成「没设过」的话，用户清空后又会看到 .env 那份");
        assert_eq!(cfg.owrt_common_packages, "owrt-a", "另一列不受影响");

        // ④ 非空 → 已自定义，并且**重排 + 去重 + 小写**（决策 4：库里存的旧值也重排）
        {
            let g = d.lock().await;
            g.execute("UPDATE settings SET iwrt_common_packages='zsh curl CURL kmod-b luci-x' WHERE id=1", []).unwrap();
        }
        let cfg = overlay(&d, base.clone()).await.unwrap();
        assert_eq!(cfg.iwrt_common_packages, "luci-x curl zsh kmod-b", "层序 luci→其它→lib→kmod，且小写去重");
    }

    /// PATCH 语义 + 非法 token 按 field 报错（不静默删）+ 清空/恢复默认各自的落点。
    #[tokio::test]
    async fn common_packages_patch_normalizes_and_keeps_tri_state() {
        let d = db::open_memory().unwrap();
        let r = Runtime::load(&d).await.unwrap();
        let before = r.cfg().iwrt_common_packages.clone();

        // 非法 token：按 field 报错，**不落库、不换快照**
        let e = r.apply(&d, &patch_json(json!({ "iwrt_common_packages": "Curl curl a/b" }))).await.unwrap_err();
        let body = e.to_json();
        let errs = body["error"]["detail"]["errors"].as_array().unwrap().clone();
        assert!(errs.iter().any(|x| x["field"] == "iwrt_common_packages" && x["code"] == "invalid_package_token"), "{body}");
        assert!(errs.iter().any(|x| x["message"].as_str().unwrap_or("").contains("a/b")), "要点名具体哪个名字：{body}");
        assert_eq!(r.cfg().iwrt_common_packages, before, "校验失败不能改动任何状态");
        assert_eq!(stored(&d).await, (None, None), "校验失败不能落库");

        // 给值：保存后回显**重排后的结果**（决策 4），库里存的也是重排后的
        let after = r.apply(&d, &patch_json(json!({ "iwrt_common_packages": "zsh curl CURL" }))).await.unwrap();
        assert_eq!(after.iwrt_common_packages, "curl zsh");
        assert_eq!(stored(&d).await.0.as_deref(), Some("curl zsh"));

        // 只提交另一项时这两列不动（PATCH 语义）
        r.apply(&d, &patch_json(json!({ "keep_build_artifacts": 3 }))).await.unwrap();
        assert_eq!(stored(&d).await.0.as_deref(), Some("curl zsh"), "没提交的列绝不被动");

        // 空串 = 明确清空：库里存 ''（不是 NULL），生效清单为空
        let after = r.apply(&d, &patch_json(json!({ "iwrt_common_packages": "" }))).await.unwrap();
        assert_eq!(after.iwrt_common_packages, "");
        assert_eq!(stored(&d).await.0.as_deref(), Some(""), "清空必须是 ''，写成 NULL 就变成「从没设过」");

        // null = 恢复默认：库里回到 NULL，生效值回到 .env 那份
        let after = r.apply(&d, &patch_json(json!({ "iwrt_common_packages": null }))).await.unwrap();
        assert_eq!(stored(&d).await.0, None, "null 必须写 NULL");
        assert_eq!(after.iwrt_common_packages, config::common_packages_default(Source::Immortalwrt), "null = 回到 .env 默认");
    }

    /// 非字符串非 null 的输入在 `from_json` 就要报错。
    /// 当成「没提交」的话，前端误发数组时用户会看到「保存成功」但清单没变。
    #[test]
    fn common_packages_wrong_type_is_rejected_not_ignored() {
        for bad in [json!({"openwrt_common_packages": 5}), json!({"iwrt_common_packages": ["curl"]}), json!({"iwrt_common_packages": true})] {
            let e = SettingsPatch::from_json(&bad).unwrap_err();
            assert!(e.message().contains("需要字符串或 null"), "{bad} → {}", e.message());
        }
    }

    /// GET / PUT 共用的回显形状：value / default / from / cleared / env_key。
    /// 前端那张卡只认这一份，两处各写一定会漂。
    #[tokio::test]
    async fn common_packages_json_reports_tri_state_and_default() {
        let mut cfg = Config::from_env();
        cfg.iwrt_common_packages = "curl zsh".into();

        // 从没设过（列 NULL）→ from = env / empty（.env 也没配时），cleared = false
        let j = common_packages_json(&cfg, (None, None));
        assert_eq!(j["immortalwrt"]["value"], "curl zsh");
        assert_eq!(j["immortalwrt"]["count"], 2);
        assert_eq!(j["immortalwrt"]["env_key"], "IWRT_COMMON_PACKAGES");
        assert_eq!(j["immortalwrt"]["cleared"], false);

        // 明确清空 → cleared = true，且 from = empty（界面据此显示「已清空」而不是「已自定义」）
        let j = common_packages_json(&cfg, (Some(String::new()), None));
        assert_eq!(j["immortalwrt"]["cleared"], true);
        assert_eq!(j["immortalwrt"]["from"], "empty");

        // 已自定义
        let j = common_packages_json(&cfg, (Some("curl zsh".into()), Some("a".into())));
        assert_eq!(j["immortalwrt"]["from"], "db");
        assert_eq!(j["immortalwrt"]["cleared"], false);
        assert_eq!(j["openwrt"]["from"], "db");
    }
}
