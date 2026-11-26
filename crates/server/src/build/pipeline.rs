//! 构建流水线：把 2.1~2.6 各阶段串成一次真实构建，并保证**失败也收拾干净**。
//!
//! 阶段顺序（前端进度条与 `builds.stage` 就是这几个词）：
//!
//! ```text
//! 体检 → 工具链 → 配置注入 → 第三方包 → make image → 产物 → 回传 → 清理
//! ```
//!
//! 四条贯穿全文件的原则：
//!
//! 1. **口令只从内存拿，绝不进库、绝不进命令行。**
//!    `POST /api/builds` 收到的完整 spec 放在 [`SecretVault`]（进程内），库里只存抹掉口令的 spec
//!    与 root 的 crypt 哈希（`builds.root_pw_hash`）。服务重启后排队中的构建拿不回口令 →
//!    以 `secrets_lost` 失败并说明原因。这比"静默做一个没有密码的固件"好得多。
//! 2. **任何失败路径都要跑清理**（删 IB `packages/` 里上传的第三方包 + 删远端 `<build_dir>`）。
//!    残留的包会被下一次复用同一 IB 缓存的构建烘进它的固件 —— 属于"别人的固件里多了你的包"，最难查。
//! 3. **错误文案必须能行动**：哪一步 / 实际执行的命令 / 第一条真实报错。
//!    "构建失败"四个字对用户没有价值，这三行足够定位。
//! 4. **产物只认官方 `images[]` 对得上的名字**（见 [`artifact`] 模块头）。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use rusqlite::params;
use serde_json::{json, Value};

use crate::build::warn;
use crate::build::{artifact, envcheck, events, queue, retention, Bridge, Tee, Level, Progress};
use crate::build::events::EventBus;
use crate::build::{overlay, repo, toolchain};
use crate::config::Config;
use crate::db::Db;
use crate::meta::http::Http;
use crate::meta::MetaService;
use crate::runner::ssh::SshRunner;
use crate::runner::{human_bytes, is_known_noise, RunError, Runner};
use crate::spec::{sh_quote, BuildSpec};

pub const STAGE_ENV: &str = "体检";
pub const STAGE_IB: &str = "工具链";
pub const STAGE_OVERLAY: &str = "配置注入";
pub const STAGE_REPO: &str = "第三方包";
pub const STAGE_IMAGE: &str = "make image";
pub const STAGE_ARTIFACT: &str = "产物";
pub const STAGE_FETCH: &str = "回传";
pub const STAGE_CLEAN: &str = "清理";

/// `make image` 上限。实测冷构建 209~227 s、热构建 49 s；给 60 分钟是防磁盘抖动与网络重试。
const IMAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// manifest 里有没有"这个出厂包"。
///
/// 只比字符串相等会误报：profiles.json 的 `default_packages` 写的是**不带 ABI 后缀的名字**，
/// 而真正装进固件的文件名带后缀。实测 24.10.7 ath79/generic 三个"缺失"全是这个原因：
/// `libgcc` → `libgcc1`、`libustream-openssl` → `libustream-openssl20201210`、`nftables` → `nftables-json`。
///
/// 规则：完全相等；或者 manifest 里的名字以它开头、且**紧跟数字或 `-`**（后缀是版本/变体）。
/// 为什么不允许随便跟字母：`libc` 会被 `libcap` 顶掉，那就成了"看起来在、其实没有"，
/// 比误报更难查。副作用是 `luci` 能被 `luci-base` 顶掉 —— 这是可接受的，
/// `default_packages` 里写 `luci` 的本意就是"得有 Web UI"。
pub fn provides(manifest: &[String], want: &str) -> bool {
    manifest.iter().any(|m| {
        let Some(rest) = m.strip_prefix(want) else {
            return false;
        };
        rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_digit() || c == '-')
    })
}

/// 从 `make image` 的输出里挑"第一条真正的报错"。
///
/// 为什么要挑：make 的输出末尾通常是 `make: *** [Makefile:337: image] Error 2` 这种
/// 记账行，看的人只知道"挂了"。真正的根因在它上面几行（比如 opkg 下载失败的具体 URL）。
/// 按出现顺序取第一条命中的，因为越靠前越接近根因。
pub fn first_problem_line(lines: &[String]) -> String {
    // 不含 "Collected errors:"：那是 opkg 的小标题，本身没信息量，它下面那行才有
    const MARKS: &[&str] = &[
        "Failed to download",
        "wget returned",
        "Cannot install",
        "opkg_",
        "No space left",
        "Permission denied",
        "Temporary failure in name resolution",
        "Could not resolve host",
        "error:",
        "Error:",
        "*** [",
        "No rule to make target",
        "not found",
        "cannot ",
        "invalid",
        "Invalid",
    ];
    for l in lines {
        let t = l.trim();
        if t.is_empty() || is_known_noise(t) || t.starts_with("Downloading ") || t.starts_with("Signature check") {
            continue;
        }
        if MARKS.iter().any(|m| t.contains(m)) {
            return t.to_string();
        }
    }
    // 一条特征都没命中：退而求其次给最后一行非空输出，并说明这是兜底
    match lines.iter().rev().find(|l| !l.trim().is_empty() && !is_known_noise(l.trim())) {
        Some(l) => format!("（没认出典型报错特征，下面是输出的最后一行）{}", l.trim()),
        None => "make 没有任何输出就退出了（可能是构建机磁盘满或进程被杀），请看 /opt/wrtbuilder 下的日志".to_string(),
    }
}

/// 这次失败像不像"重跑一次就好"的网络问题。命中就返回那句特征原文（要进日志给用户看）。
pub fn transient_signal(lines: &[String]) -> Option<String> {
    const TRANSIENT: &[&str] = &[
        "wget returned 4", // 网络故障（24.10 的 opkg 写法）
        "wget returned 8", // 服务器内部错误
        "wget: exited with error 4", // 25.12 的 apk 自己拉包的写法（实测：kmod-nft-fullcone 下一半就断了）
        "wget: exited with error 8",
        "unexpected end of file", // 同一个抖动的下一句：文件截断了
        "Failed to download",
        "Temporary failure in name resolution",
        "Could not resolve host",
        "Connection refused",
        "Connection timed out",
        "gnutls_handshake",
        "The SSL connection could not be established",
    ];
    for l in lines {
        if let Some(m) = TRANSIENT.iter().find(|m| l.contains(**m)) {
            return Some(format!("{m} ← {}", l.trim()));
        }
    }
    None
}

/// 一次构建要用的"不能落库的输入"（root 明文、PPPoE 口令、WiFi 密钥）放这儿。
#[derive(Default)]
pub struct SecretVault {
    map: RwLock<HashMap<String, BuildSpec>>,
}

impl SecretVault {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn put(&self, build_id: &str, spec: BuildSpec) {
        self.map.write().expect("口令表中毒").insert(build_id.to_string(), spec);
    }
    /// 取出并删除：口令只允许被用一次，构建一结束内存里就不留痕。
    pub fn take(&self, build_id: &str) -> Option<BuildSpec> {
        self.map.write().expect("口令表中毒").remove(build_id)
    }
    pub fn forget(&self, build_id: &str) {
        self.map.write().expect("口令表中毒").remove(build_id);
    }
    pub fn len(&self) -> usize {
        self.map.read().expect("口令表中毒").len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 流水线失败：阶段 + 稳定 code + 可读详情（会原样进 `builds.err_code/err_text`）。
#[derive(Debug, Clone)]
pub struct Fail {
    pub stage: &'static str,
    pub code: String,
    pub text: String,
}

impl Fail {
    fn new(stage: &'static str, code: impl Into<String>, text: impl Into<String>) -> Self {
        Self { stage, code: code.into(), text: text.into() }
    }
    /// 统一的"命令失败"三段式。契约要求 make image 失败时必须能看出
    /// 哪一步 / 实际命令 / 第一条报错 —— 其他阶段的命令失败也照这个格式来。
    fn command(stage: &'static str, code: &str, cmd: &str, first_problem: &str, exit: i32) -> Self {
        Self::new(
            stage,
            code,
            format!("{stage} 失败（退出码 {exit}）\n执行的命令：{cmd}\n第一条报错：{first_problem}"),
        )
    }
    fn internal(stage: &'static str, e: impl std::fmt::Display) -> Self {
        Self::new(stage, "internal_error", e.to_string())
    }
}

/// 需要清理的东西。各阶段边跑边填，收尾时不管成败都清一遍。
#[derive(Default)]
struct Cleanup {
    /// `<IB>/packages` 里本次上传的包与生成的索引
    deployed: Option<repo::Deployed>,
    /// 远端本次构建目录 `<workdir>/builds/<id>`
    build_dir: Option<String>,
}

/// 真正干活的作业，由 [`queue`] 的 worker 串行调用。
pub struct BuildJob {
    pub cfg: Config,
    pub db: Db,
    pub meta: Arc<MetaService>,
    pub runner: Arc<SshRunner>,
    pub buses: events::BusRegistry,
    pub secrets: Arc<SecretVault>,
}

/// 一次收尾的保留策略做了什么（进日志与摘要，不参与构建结论）。
#[derive(Default)]
struct RetentionRun {
    /// 要发到 SSE 的行（人话）
    lines: Vec<String>,
    /// 产物被清掉的 build id
    pruned: Vec<String>,
    /// 被 LRU 删掉的 ib/ 组合目录
    ib_deleted: Vec<String>,
}

#[async_trait]
impl queue::Job for BuildJob {
    async fn run(&self, build_id: &str) -> queue::JobOutcome {
        let mut cleanup = Cleanup::default();
        let outcome = self.attempt(build_id, &mut cleanup).await;
        // 清理永远跑；清理失败只发 warn，不能盖掉真正的构建结论
        let residue = self.cleanup(build_id, &mut cleanup).await;
        // 保留策略（task-2.8）：本地产物留最近 N 个、ib/ 超上限按 LRU 删。
        // 放在总线还挂着的时候做，否则"删了哪些、释放多少"用户完全看不见。
        let retention = self.retention().await;
        if let Some(bus) = self.buses.get(build_id) {
            for what in &residue {
                bus.warn(STAGE_CLEAN, &warn::residue_left(what));
            }
            for l in &retention.lines {
                bus.info(STAGE_CLEAN, l.clone());
            }
            bus.flush().await;
        } else {
            // 起步就失败的构建（load_spec 之前就挂了）没有总线，这几句别丢
            for what in &residue {
                tracing::warn!(build = %build_id, "残留没删干净：{}", what);
            }
            for l in &retention.lines {
                tracing::info!(build = %build_id, "{l}");
            }
        }
        self.buses.detach(build_id);

        let mut patch = serde_json::Map::new();
        if !residue.is_empty() {
            patch.insert("residue_left".into(), json!(residue));
        }
        if !retention.pruned.is_empty() {
            patch.insert("artifacts_pruned".into(), json!(retention.pruned));
        }
        if !retention.ib_deleted.is_empty() {
            patch.insert("ib_evicted".into(), json!(retention.ib_deleted));
        }
        if !patch.is_empty() {
            let _ = self.merge_summary(build_id, Value::Object(patch)).await;
        }
        match outcome {
            Ok(_) => queue::JobOutcome::succeeded(),
            Err(f) => queue::JobOutcome::failed(f.code, f.text),
        }
    }
}

impl BuildJob {
    /// 跑保留策略。任何一步失败都只发一行日志，**不改变构建结论**：
    /// 固件都做出来了却因为"腾磁盘没成功"被标成失败，是最难向用户解释的失败。
    async fn retention(&self) -> RetentionRun {
        let mut r = RetentionRun::default();
        match retention::prune_local(&self.cfg, &self.db, self.cfg.keep_build_artifacts).await {
            Ok(p) => {
                if !p.deleted.is_empty() {
                    r.lines.push(format!(
                        "本地产物按保留策略清理：删掉 {} 个较早构建的固件文件（释放 {}）；构建记录与日志保留，需要文件请重新构建",
                        p.deleted.len(),
                        human_bytes(p.freed)
                    ));
                    r.pruned = p.deleted;
                }
                for f in &p.failed {
                    r.lines.push(format!("[retention_local_failed] 本地产物没删干净：{f}"));
                }
            }
            Err(e) => r.lines.push(format!("[retention_local_failed] 本地产物保留策略没跑成：{}", e.message())),
        }
        let limit = self.cfg.ib_max_gb.saturating_mul(1024 * 1024 * 1024);
        match retention::evict_ib(&self.runner, &self.cfg.ssh.ib_cache_dir, limit).await {
            Ok((deleted, freed)) if !deleted.is_empty() => {
                let total = retention::ib_total(&self.runner, &self.cfg.ssh.ib_cache_dir)
                    .await
                    .unwrap_or(freed);
                r.lines.push(retention::describe_ib(&deleted, freed, total.max(freed)));
                r.ib_deleted = deleted;
            }
            Ok(_) => {}
            Err(e) => r.lines.push(format!("[retention_ib_failed] ib/ 缓存上限检查没跑成（磁盘可能继续涨）：{e}")),
        }
        r
    }

    async fn attempt(&self, build_id: &str, cleanup: &mut Cleanup) -> Result<Value, Fail> {
        let started = std::time::Instant::now();
        let (plain, full) = match self.load_spec(build_id).await {
            Ok(v) => v,
            Err(f) => {
                // 这时日志总线还没建起来，只能写库 + tracing：别留下"一条日志都没有的失败"
                tracing::error!(build = %build_id, code = %f.code, "构建起步就失败：{}", f.text);
                let g = self.db.lock().await;
                let _ = g.execute(
                    "UPDATE builds SET err_code=?2, err_text=?3 WHERE id=?1 AND status='running'",
                    params![build_id, f.code, f.text],
                );
                return Err(f);
            }
        };

        // 脱敏用**完整** spec：库里那份已经没有口令了，拿它建 Redactor 等于不打码
        let bus = events::EventBus::new(build_id, self.db.clone(), events::Redactor::from_spec(&full));
        self.buses.attach(build_id, &bus);
        let sink: Arc<dyn Progress> = Arc::new(bus.clone());

        let result = self.stages(build_id, &plain, &full, &bus, &sink, cleanup, started).await;

        // 日志必须先于状态落库，否则用户看到"已失败"却看不到最后几行。
        // 这里**不 detach**：run() 收尾还要往这条总线发"清理与保留策略做了什么"，
        // 提前 detach 会让那些行静默丢掉（原先 residue 告警就只进了摘要、日志里看不到）。
        bus.flush().await;
        self.secrets.forget(build_id);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn stages(
        &self,
        build_id: &str,
        plain: &BuildSpec,
        full: &BuildSpec,
        bus: &events::EventBus,
        sink: &Arc<dyn Progress>,
        cleanup: &mut Cleanup,
        started: std::time::Instant,
    ) -> Result<Value, Fail> {
        let build_dir = format!("{}/builds/{}", self.cfg.ssh.workdir.trim_end_matches('/'), build_id);
        cleanup.build_dir = Some(build_dir.clone());

        // ── 1. 体检 ────────────────────────────────────────────────
        self.enter(build_id, bus, STAGE_ENV, "开始构建（先体检构建机）").await?;
        let report = envcheck::run(&self.cfg, &self.runner).await;
        for it in &report.items {
            let fix = it.fix.as_deref().map(|f| format!("（修法：{f}）")).unwrap_or_default();
            let line = format!("[{}] {}：{}{fix}", it.key, it.title, it.detail);
            let level = match it.status {
                envcheck::CheckStatus::Ok | envcheck::CheckStatus::Skipped => Level::Info,
                envcheck::CheckStatus::Error => Level::Error,
                envcheck::CheckStatus::Fixed | envcheck::CheckStatus::Warn | envcheck::CheckStatus::Info => Level::Warn,
            };
            bus.emit(level, STAGE_ENV, &line, None);
        }
        if !report.ok {
            let first = report
                .items
                .iter()
                .find(|i| i.status == envcheck::CheckStatus::Error)
                .map(|i| format!("{}：{}{}", i.title, i.detail, i.fix.as_deref().map(|f| format!("（修法：{f}）")).unwrap_or_default()))
                .unwrap_or_else(|| "见上面体检明细".to_string());
            return Err(Fail::new(STAGE_ENV, "env_check_failed", format!("构建机体检没通过：{first}")));
        }
        if report.summary.fixed > 0 {
            bus.warn_line(STAGE_ENV, "env_fixed", format!("本次体检在构建机上自动修了 {} 项（见上面明细）", report.summary.fixed));
        }

        // ── 2. 工具链 ──────────────────────────────────────────────
        self.enter(build_id, bus, STAGE_IB, "准备 ImageBuilder 工具链").await?;
        let http = Http::new(&self.cfg.download_base);
        let ib = toolchain::prepare(&self.cfg, &http, &self.runner, &plain.version, &plain.target, &plain.subtarget, sink.as_ref())
            .await
            .map_err(|e| Fail::new(STAGE_IB, "toolchain_failed", e.to_string()))?;
        {
            let g = self.db.lock().await;
            g.execute("UPDATE builds SET ib_key=?2 WHERE id=?1", params![build_id, ib.key])
                .map_err(|e| Fail::internal(STAGE_IB, e))?;
        }
        bus.info(STAGE_IB, format!("工具链就绪：{}（{}）", ib.key, if ib.reused { "复用缓存，未重新下载" } else { "本次新下载" }));

        // ── 3. 配置注入 ────────────────────────────────────────────
        self.enter(build_id, bus, STAGE_OVERLAY, "生成 uci-defaults 配置脚本").await?;
        let root_pw_hash = if full.root_password.is_empty() {
            bus.info(STAGE_OVERLAY, "未填 root 口令：保持固件出厂状态");
            None
        } else {
            let hash = overlay::hash_root_password(&self.runner, &build_dir, &full.root_password)
                .await
                .map_err(|e| Fail::new(STAGE_OVERLAY, "overlay_failed", e.to_string()))?;
            {
                let g = self.db.lock().await;
                g.execute("UPDATE builds SET root_pw_hash=?2 WHERE id=?1", params![build_id, hash])
                    .map_err(|e| Fail::internal(STAGE_OVERLAY, e))?;
            }
            bus.info(STAGE_OVERLAY, "root 口令已在构建机上算成 crypt 哈希（$6$…），命令行、日志和数据库里都没有明文");
            Some(hash)
        };
        let ov = overlay::render(full, root_pw_hash.as_deref());
        for w in warn::from_overlay_warnings(&ov.warnings) {
            bus.warn(STAGE_OVERLAY, &w);
        }
        let script_path = format!("{build_dir}/overlay/{}", overlay::SCRIPT_REL_PATH);
        self.runner
            .write_text(&script_path, &ov.script)
            .await
            .map_err(|e| Fail::new(STAGE_OVERLAY, "overlay_failed", format!("把配置脚本传上构建机失败：{e}")))?;
        let sections = if ov.sections.is_empty() { "无（全部沿用出厂配置）".to_string() } else { ov.sections.join("、") };
        bus.info(STAGE_OVERLAY, format!("已生成 {script_path}（生效段落：{sections}）"));

        // ── 4. 第三方包 ────────────────────────────────────────────
        let mut thirdparty: Vec<String> = Vec::new();
        if full.thirdparty.is_empty() {
            self.enter(build_id, bus, STAGE_REPO, "没有第三方包，跳过").await?;
        } else {
            self.enter(build_id, bus, STAGE_REPO, &format!("准备 {} 个第三方包来源", full.thirdparty.len())).await?;
            let dirs = repo::RepoDirs::new(&build_dir, &ib.root);
            repo::prepare_dirs(&self.runner, &dirs).await.map_err(repo_fail)?;
            for tp in &full.thirdparty {
                bus.info(STAGE_REPO, format!("处理「{}」：{}", tp.name, tp.url));
                let (path, status, size) = repo::download(&self.runner, &dirs, &tp.url).await.map_err(repo_fail)?;
                bus.info(STAGE_REPO, format!("已下载 {}（HTTP {status}，{}）", base_name(&path), human_bytes(size)));
                if repo::classify(&tp.url) == repo::ArtifactKind::Archive {
                    repo::unpack(&self.runner, &dirs, &path).await.map_err(repo_fail)?;
                    bus.info(STAGE_REPO, format!("已解包 {}", base_name(&path)));
                }
            }
            let mut entries = Vec::new();
            for dir in [&dirs.dl, &dirs.unpacked] {
                entries.extend(repo::list_tree(&self.runner, dir).await.map_err(repo_fail)?);
            }
            let scan = repo::require_packages(repo::scan_entries(&entries), STAGE_REPO).map_err(repo_fail)?;
            for s in &scan.symlinks {
                bus.warn_line(STAGE_REPO, "symlink_skipped", format!("跳过符号链接 {}（不跟随，防止它指向系统文件）", s.path));
            }
            for big in &scan.too_large {
                bus.warn_line(STAGE_REPO, "too_large", format!("{} 超过 {} 上限，已忽略", big.path, human_bytes(repo::MAX_PACKAGE_BYTES)));
            }
            for ign in &scan.ignored {
                bus.info(STAGE_REPO, format!("忽略非包文件：{ign}"));
            }
            let formats: Vec<(String, repo::PkgFormat)> = scan
                .packages
                .iter()
                .filter_map(|p| repo::classify(&p.path).pkg_format().map(|f| (p.name(), f)))
                .collect();
            for w in warn::from_repo_warnings(&repo::format_warnings(&plain.version, &formats)) {
                bus.warn(STAGE_REPO, &w);
            }
            // 预检：control 必填字段齐不齐 + 自己算一份索引对账
            let mut files = Vec::new();
            let mut names = Vec::new();
            for p in &scan.packages {
                // 按后缀选解析器；apk 读不到 .PKGINFO 时用 IB 自带的 apk 工具验（25.12 的官方 apk 是 ADB 格式）
                let apk_tool = format!("{}/staging_dir/host/bin/apk", ib.root);
                let meta = repo::read_meta(&self.runner, &p.path, Some(&apk_tool)).await.map_err(repo_fail)?;
                let ctl = meta.control.clone();
                let missing = if meta.fields_read { ctl.missing_required_for(meta.format) } else { Vec::new() };
                if !missing.is_empty() {
                    return Err(Fail::new(
                        STAGE_REPO,
                        "repo_invalid_package",
                        format!("{} 缺少必填字段 {}（{} 包），这种包 IB 装不进固件", p.path, missing.join("、"), meta.format.as_str()),
                    ));
                }
                let (sha, size) = repo::sha256_and_size(&self.runner, &p.path).await.map_err(repo_fail)?;
                bus.info(STAGE_REPO, format!("包 {} v{}（{}，sha256 {}…）", ctl.get("Package").unwrap_or("?"), ctl.get("Version").unwrap_or("?"), human_bytes(size), &sha[..12]));
                files.push(p.path.clone());
                names.push(ctl.get("Package").unwrap_or("?").to_string());
            }
            let deployed = repo::deploy(&self.runner, &dirs, &files).await.map_err(repo_fail)?;
            bus.info(STAGE_REPO, format!("已放入 {}（共 {} 个包；IB 会自己重建索引，构建结束删掉）", dirs.ib_packages, files.len()));
            cleanup.deployed = Some(deployed);
            thirdparty = names;
        }

        // ── 5. make image ──────────────────────────────────────────
        self.enter(build_id, bus, STAGE_IMAGE, "开始生成镜像").await?;
        let out_dir = format!("{build_dir}/out");
        let cores = self.cores(bus).await;
        let wgetrc = format!("{build_dir}/wgetrc");
        self.runner
            .write_text(&wgetrc, WGETRC_CONTENT)
            .await
            .map_err(|e| Fail::new(STAGE_IMAGE, "wgetrc_failed", format!("写 wget 重试配置 {wgetrc} 失败：{e}")))?;
        // overlay 目录只在真有话可说时才传：没有任何配置项要改时，FILES 指向空目录没有意义
        let overlay_arg = if ov.sections.is_empty() { None } else { Some(format!("{build_dir}/overlay")) };
        let img_packages = image_packages(&full.packages, &thirdparty);
        let cmd = make_image_command(&ib.root, &full.profile_key, &img_packages, &out_dir, cores, &wgetrc, overlay_arg.as_deref());
        bus.info(STAGE_IMAGE, format!("执行：{cmd}"));
        self.run_image(&cmd, sink, bus).await?;
        bus.info(STAGE_IMAGE, format!("make image 完成（累计用时 {:.0} s）", started.elapsed().as_secs_f64()));

        // ── 6. 产物发现 + 与官方 images[] 对齐 ──────────────────────
        self.enter(build_id, bus, STAGE_ARTIFACT, "查找产物并与官方清单对齐").await?;
        let official = artifact::parse_images(&self.official_images_json(plain).await?);
        artifact::seed(&self.db, build_id, &official, &out_dir).await.map_err(|e| Fail::internal(STAGE_ARTIFACT, e))?;
        if !artifact::out_dir_exists(&self.runner, &out_dir).await.map_err(|e| Fail::new(STAGE_ARTIFACT, "artifact_failed", e.to_string()))? {
            return Err(Fail::new(
                STAGE_ARTIFACT,
                "artifact_missing",
                format!("make image 退出码 0，但产物目录 {out_dir} 不存在 —— BIN_DIR 没生效，产物来路不明，本次结果不采信"),
            ));
        }
        let produced = artifact::list_dir(&self.runner, &out_dir).await.map_err(|e| Fail::new(STAGE_ARTIFACT, "artifact_failed", e.to_string()))?;
        for p in &produced {
            bus.info(STAGE_ARTIFACT, format!("找到 {}（{}）", p.name, human_bytes(p.size)));
        }
        let mut plan = artifact::align(&official, &produced, &out_dir);
        for m in &plan.missing {
            bus.warn(STAGE_ARTIFACT, &warn::ib_does_not_produce(m));
        }
        if plan.firmware().is_empty() {
            return Err(Fail::new(
                STAGE_ARTIFACT,
                "artifact_missing",
                format!(
                    "产物目录里没有官方清单上的任何文件。期望：{}；实际只有：{}",
                    official.iter().map(|o| o.name.as_str()).collect::<Vec<_>>().join("、"),
                    if produced.is_empty() { "（空目录）".to_string() } else { produced.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join("、") }
                ),
            ));
        }
        for row in plan.rows.iter_mut().filter(|r| r.present) {
            row.sha256 = artifact::sha256(&self.runner, &row.path).await.map_err(|e| Fail::new(STAGE_ARTIFACT, "artifact_failed", e.to_string()))?;
            bus.info(STAGE_ARTIFACT, format!("sha256({}) = {}", row.name, row.sha256));
        }

        // manifest：验证"要加的包真装进去了、出厂包没被挤掉"
        let mut manifest_count = 0usize;
        match &plan.manifest {
            Some(m) => {
                let text = self.read_remote_text(&format!("{out_dir}/{m}")).await?;
                let list = parse_manifest(&text);
                manifest_count = list.len();
                let missing_added: Vec<&String> = full.packages.iter().filter(|p| !list.iter().any(|m| m == *p)).collect();
                if missing_added.is_empty() {
                    bus.info(
                        STAGE_ARTIFACT,
                        format!("manifest 共 {} 个包，指定的 {} 个可选包 + {} 个第三方包都在", list.len(), full.packages.len(), thirdparty.len()),
                    );
                } else {
                    bus.error_line(STAGE_ARTIFACT, "packages_not_in_manifest", format!("manifest 里找不到指定的包：{}（固件很可能没装上它们）", missing_added.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")));
                }
                // 第三方包不在 manifest 里 → 判整条构建失败（官方可选包只报 error，理由见 内部设计记录 04 §8.2）。
                // 为什么这里要更硬：第三方包不在官方索引里，manifest 是唯一能证明它进过固件的东西；
                // 而它没装上的现象是"页面显示构建成功、刷完机 opkg/apk 里根本没有这个包"。
                let missing_tp: Vec<&String> = thirdparty.iter().filter(|p| !list.iter().any(|m| m == *p)).collect();
                if !missing_tp.is_empty() {
                    return Err(Fail::new(
                        STAGE_ARTIFACT,
                        "thirdparty_not_in_manifest",
                        format!(
                            "第三方包 {} 没出现在固件的 manifest 里（manifest 共 {} 个包）—— 包文件已经放进 ImageBuilder 的 packages/ 且索引重建过，但镜像里就是没有它，不能算构建成功。请检查该包是否匹配机型架构（arch）",
                            missing_tp.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("、"),
                            list.len()
                        ),
                    ));
                }
                let factory = self.meta.factory_packages(&plain.version, &plain.target, &plain.subtarget).await;
                if factory.is_empty() {
                    bus.info(STAGE_ARTIFACT, "库里没有该组合的出厂包清单，跳过出厂包完整性校验（先刷新机型元数据就能校验）");
                } else {
                    let gone: Vec<String> = factory.iter().filter(|p| !provides(&list, p)).cloned().collect();
                    match warn::factory_packages_missing(&gone, factory.len()) {
                        Some(w) => bus.warn(STAGE_ARTIFACT, &w),
                        None => bus.info(STAGE_ARTIFACT, format!("出厂包集合完整（{} 个都在）", factory.len())),
                    }
                }
            }
            None => bus.warn_line(STAGE_ARTIFACT, "manifest_missing", "产物里没有 .manifest，无法核对固件到底装了哪些包"),
        }

        // ── 7. 回传 ────────────────────────────────────────────────
        self.enter(build_id, bus, STAGE_FETCH, "回传产物").await?;
        artifact::fetch(&self.cfg, &self.runner, build_id, &mut plan.rows, sink).await.map_err(|e| Fail::new(STAGE_FETCH, "fetch_failed", e.to_string()))?;
        // 官方 images[] 有、ImageBuilder 没产出的（实测 8dev_carambola2 的 initramfs-kernel.bin）：
        // 补一份官方原件，按官方 sha256 校验后入库，origin=official。救砖要用这个文件，
        // 但它里面没有用户加的包和配置，所以 origin 必须一路带到前端。抓不到不改构建结论。
        if !plan.missing.is_empty() {
            let dir = artifact::release_dir(&plain.version, &plain.target, &plain.subtarget);
            let refs = artifact::official_references(&official, &plan.missing, &dir);
            if refs.is_empty() {
                bus.warn_line(
                    STAGE_FETCH,
                    "official_reference_unverifiable",
                    format!("官方清单里没有这些文件的 sha256，无法证明抓到的原件没坏，因此不附：{}", plan.missing.join("、")),
                );
            } else {
                let http = Http::new(&self.cfg.download_base);
                plan.rows.extend(artifact::fetch_official(&self.cfg, &http, build_id, &refs, sink.as_ref()).await);
            }
        }
        artifact::record(&self.db, build_id, &plan.rows).await.map_err(|e| Fail::internal(STAGE_FETCH, e))?;

        // ── 8. 构建摘要 ────────────────────────────────────────────
        let summary = json!({
            "duration_secs": started.elapsed().as_secs_f64().round() as i64,
            "ib": { "key": ib.key, "reused": ib.reused },
            "overlay_sections": ov.sections,
            "root_password_set": !full.root_password.is_empty(),
            "packages_requested": full.packages,
            "thirdparty_packages": thirdparty,
            "manifest_packages": manifest_count,
            "artifacts": plan.rows.iter().filter(|r| r.present).map(|r| json!({"name": r.name, "kind": r.kind, "size": r.size, "sha256": r.sha256, "origin": r.origin})).collect::<Vec<_>>(),
            "missing_official_images": plan.missing,
            // 这些不是本机做的固件（IB 不产出的那类文件，取官方原件），前端要单独标注
            "official_reference_artifacts": plan.rows.iter().filter(|r| r.present && r.origin == "official").map(|r| r.name.clone()).collect::<Vec<_>>(),
            // 走"首次开机安装"时才置 true 并附说明；本次是烘进固件（路线 A）
            "first_boot_install": false,
            "warnings": bus.warning_codes().iter().map(|(c, l)| json!({"code": c, "level": l})).collect::<Vec<_>>(),
        });
        {
            let g = self.db.lock().await;
            g.execute("UPDATE builds SET summary=?2 WHERE id=?1", params![build_id, summary.to_string()])
                .map_err(|e| Fail::internal(STAGE_ARTIFACT, e))?;
        }
        bus.info(STAGE_FETCH, format!("构建完成，产物已回传到 {}", artifact::local_dir(&self.cfg, build_id).display()));
        Ok(summary)
    }

    // ────────────────────────── 辅助 ──────────────────────────

    /// 库里那份 spec 没有口令（设计如此），构建用的完整 spec 从内存里拿。
    async fn load_spec(&self, build_id: &str) -> Result<(BuildSpec, BuildSpec), Fail> {
        let raw: String = {
            let g = self.db.lock().await;
            g.query_row("SELECT spec_json FROM builds WHERE id=?1", params![build_id], |r| r.get(0))
                .map_err(|e| Fail::internal(STAGE_ENV, format!("读构建记录失败：{e}")))?
        };
        let plain: BuildSpec = serde_json::from_str(&raw).map_err(|e| Fail::internal(STAGE_ENV, format!("构建记录里的 spec 解析不了：{e}")))?;
        let full = self.secrets.take(build_id).ok_or_else(|| {
            Fail::new(
                STAGE_ENV,
                "secrets_lost",
                "口令不在内存里了（服务在这条构建排队期间重启过）。口令按设计不存数据库，所以无法恢复，请重新提交一次构建".to_string(),
            )
        })?;
        Ok((plain, full))
    }

    async fn enter(&self, build_id: &str, bus: &events::EventBus, stage: &'static str, msg: &str) -> Result<(), Fail> {
        // 总线也要知道阶段：make image 的几千行输出、下载进度都是走裸 sink 进来的，
        // 不带阶段的话日志里它们是"无主"的（前端分组、每阶段耗时都靠这个字段）
        bus.set_stage(stage);
        queue::set_stage(&self.db, build_id, stage).await.map_err(|e| Fail::internal(stage, e))?;
        bus.info(stage, msg);
        Ok(())
    }

    async fn cores(&self, bus: &events::EventBus) -> usize {
        match self.runner.exec("nproc").await {
            Ok(o) if o.ok() => o.stdout.trim().parse().unwrap_or(4),
            _ => {
                bus.warn_line(STAGE_IMAGE, "cores_unknown", "读不到 CPU 核数（nproc），按 4 路并发");
                4
            }
        }
    }

    /// `make image` 的报错已经逐行进 `build_events` 了；取最后一条非 info 行，避免另存一份日志。
    /// 跑 `make image`，网络抖动自动重试一次。
    ///
    /// ImageBuilder 组镜像时要现从官方站点拉几十个 ipk / Packages.gz，网络抖一下就是
    /// `wget returned 4` / `Failed to download`（实测撞到过）。这种失败重跑就好，
    /// 不重试的话用户看到的是一次"莫名其妙要重新点一遍"的失败。
    ///
    /// **重跑之前不要删 `<IB>/build_dir`**（我第一版就是这么写的，把缓存废了一次）：
    /// 1. 没必要 —— IB 自己的 `_call_image` 开头就 `rm -rf $(TARGET_DIR)`，每次都是全新 rootfs，
    ///    不存在"装到一半残留下来"这回事；
    /// 2. 有害 —— `build_dir/target-*/linux-*/linux-*/` 里预置着 `libc_*.ipk` 和 `kernel_*.ipk`，
    ///    `package_install` 前两行直接 install 它们。删了之后 `opkg install` 拿到零个参数，
    ///    报的是 "the install command requires at least one argument"，看着像包名写错，
    ///    实际上整个工具链缓存被废掉，只能重新解压。
    async fn run_image(&self, cmd: &str, sink: &Arc<dyn Progress>, bus: &EventBus) -> Result<(), Fail> {
        let cap = Arc::new(Tee::new(sink.clone()));
        let bridge = Bridge::new(cap.clone());
        let code = self.runner.exec_stream(cmd, Some(bridge.exec_tx()), Some(IMAGE_TIMEOUT)).await.map_err(|e| run_fail(STAGE_IMAGE, &e))?;
        bridge.finish().await;
        if code == 0 {
            return Ok(());
        }
        let lines = cap.lines();
        let first = first_problem_line(&lines);
        let Some(sig) = transient_signal(&lines) else {
            return Err(Fail::command(STAGE_IMAGE, "make_image_failed", cmd, &first, code));
        };
        bus.warn_line(STAGE_IMAGE, "transient_retry", format!("看起来是构建机的网络抖动（{sig}）。原样再跑一次；要是第二次还挂，就把下面的报错原样贴给运维"));
        let cap2 = Arc::new(Tee::new(sink.clone()));
        let bridge2 = Bridge::new(cap2.clone());
        let code2 = self.runner.exec_stream(cmd, Some(bridge2.exec_tx()), Some(IMAGE_TIMEOUT)).await.map_err(|e| run_fail(STAGE_IMAGE, &e))?;
        bridge2.finish().await;
        if code2 == 0 {
            bus.info(STAGE_IMAGE, "第二次跑通了（首次失败是网络问题，不是配置问题）");
            return Ok(());
        }
        Err(Fail::command(STAGE_IMAGE, "make_image_failed", cmd, &format!("{}（已自动重试一次；首次报错：{}）", first_problem_line(&cap2.lines()), first), code2))
    }

    async fn read_remote_text(&self, path: &str) -> Result<String, Fail> {
        let cmd = format!("cat {}", sh_quote(path));
        let out = self.runner.exec(&cmd).await.map_err(|e| run_fail(STAGE_ARTIFACT, &e))?;
        if !out.ok() {
            return Err(Fail::command(STAGE_ARTIFACT, "artifact_failed", &cmd, &out.first_problem_line(), out.code));
        }
        Ok(out.stdout)
    }

    async fn official_images_json(&self, spec: &BuildSpec) -> Result<String, Fail> {
        self.meta
            .device_images_json(&spec.version, &spec.target, &spec.subtarget, &spec.profile_key)
            .await
            .map_err(|e| Fail::new(STAGE_ARTIFACT, "unknown_coordinate", e.message().to_string()))
    }

    async fn cleanup(&self, build_id: &str, cleanup: &mut Cleanup) -> Vec<String> {
        let mut failed = Vec::new();
        if let Some(d) = cleanup.deployed.take() {
            failed.extend(d.cleanup(&self.runner, &self.cfg.ssh.workdir).await);
        }
        if let Some(dir) = cleanup.build_dir.take() {
            if let Err(e) = self.runner.rm_rf(&dir, &self.cfg.ssh.workdir).await {
                failed.push(format!("{dir}：{e}"));
            }
        }
        // 顺手把上次被 SIGKILL 打断留下的 builds/<id> 也扫掉：进程死在半路时收尾不会跑，
        // 那种目录会一直躺在构建机上并让体检每次报警
        {
            let stale = retention::sweep_stale_remote_builds(&self.db, &self.runner, &self.cfg.ssh.workdir, build_id).await;
            if !stale.is_empty() {
                tracing::info!(build = %build_id, removed = ?stale, "清掉了构建机上的历史残留构建目录");
            }
        }
        failed
    }

    async fn merge_summary(&self, build_id: &str, extra: Value) -> Result<(), Fail> {
        let g = self.db.lock().await;
        let cur: String = g.query_row("SELECT summary FROM builds WHERE id=?1", params![build_id], |r| r.get(0)).unwrap_or_else(|_| "{}".into());
        let mut v: Value = serde_json::from_str(&cur).unwrap_or_else(|_| json!({}));
        if let (Some(obj), Some(add)) = (v.as_object_mut(), extra.as_object()) {
            for (k, val) in add {
                obj.insert(k.clone(), val.clone());
            }
        }
        g.execute("UPDATE builds SET summary=?2 WHERE id=?1", params![build_id, v.to_string()])
            .map_err(|e| Fail::internal(STAGE_CLEAN, e))?;
        Ok(())
    }
}

fn repo_fail(e: repo::RepoError) -> Fail {
    // code 按"用户下一步该查什么"分：地址问题 / 网络问题 / 包本身问题 / 构建机问题
    let code = match &e {
        repo::RepoError::HttpStatus { .. } | repo::RepoError::Download { .. } => "repo_download_failed",
        repo::RepoError::TooLarge { .. } => "repo_too_large",
        repo::RepoError::NoValidPackage { .. } => "repo_no_valid_package",
        repo::RepoError::BadControl { .. } => "repo_invalid_package",
        repo::RepoError::Unpack { .. } => "repo_unpack_failed",
        repo::RepoError::Deploy { .. } => "repo_deploy_failed",
        repo::RepoError::BadUrl { .. } | repo::RepoError::UnsupportedExt { .. } => "repo_bad_url",
        repo::RepoError::Runner(_) => "ssh_failed",
    };
    Fail::new(STAGE_REPO, code, e.to_string())
}

fn run_fail(stage: &'static str, e: &RunError) -> Fail {
    match e {
        RunError::Exit { code, cmd, stderr_first } => Fail::command(stage, "command_failed", cmd, stderr_first, *code),
        other => Fail::new(stage, ssh_code(other.kind()), other.to_string()),
    }
}

/// SSH 层错误的稳定 code。名字与 `/api/env-check` 的 `items[].code` 保持一致 ——
/// 前端一次学会就能在两个地方用，不用记"体检叫 ssh_connect_failed、构建叫 connect_failed"。
fn ssh_code(k: crate::runner::RunErrorKind) -> &'static str {
    use crate::runner::RunErrorKind as K;
    match k {
        K::Connect => "ssh_connect_failed",
        K::Auth => "ssh_auth_failed",
        K::Timeout => "ssh_timeout",
        K::Sftp => "ssh_sftp_failed",
        K::LocalIo => "local_io",
        K::Protocol => "ssh_protocol",
        K::Exit => "command_failed",
    }
}

/// 组镜像时 wget 的重试配置（写进本次构建目录，通过 `WGETRC` 指给它）。
///
/// 为什么需要：实测构建机访问官方站点走的是本地代理（`downloads.immortalwrt.org`
/// 解析到 198.18.x.x），同一条 URL 单发 curl/wget 都正常，并发一上来就有请求挂死或
/// 直接失败 —— `make image` 里 opkg 要连着拉几十个包，一次挂就整个构建失败。
/// 让 wget 自己在原地重试（几秒）比整条流水线重跑一次（几分钟）便宜太多，
/// 所以这里给它 5 次机会、每次 25 s 超时、失败间隔 10 s。
/// 配置文件放在构建目录而不是 `~/.wgetrc`：不碰构建机的用户环境，删构建目录就一起没了。
pub const WGETRC_CONTENT: &str = "# 由 ImmortalWrt-web-builder 生成，见 内部设计记录 04\ntries = 5\ntimeout = 25\nwaitretry = 10\ndns_timeout = 20\nretry_connrefused = on\n";

/// `make image` 实际要装的额外包 = 用户填的可选包 + 从第三方包文件里读出来的包名。
///
/// 这一步不能省，而且省了的现象特别阴：把 ipk/apk 拷进 IB 的 `packages/` 只是把包放进了
/// **本地仓库**，`make image` 仍然只装 `PACKAGES=` 里点名的那些。第一次 25.12 端到端构建
/// 就是这么“成功”的：退出码 0、manifest 173 个包、没有任何一句错，而 htop 根本不在里。
/// 所以第三方包的名字必须一并进 `PACKAGES`（名字取自包自己的元数据，见 `repo::read_meta`）。
/// 去重是因为用户可能把同一个包名既填进“可选包”又递了链接；重复名字传进去只会让日志变长。
pub fn image_packages(requested: &[String], thirdparty: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(requested.len() + thirdparty.len());
    for name in requested.iter().chain(thirdparty.iter()) {
        let name = name.trim();
        if name.is_empty() || out.iter().any(|p| p == name) {
            continue;
        }
        out.push(name.to_string());
    }
    out
}

/// `make image` 的完整命令行。几处刻意的写法（每条都对应一次真机踩坑）：
///
/// - **不用 `EXTRA_IMAGE_NAME`**：它会改产物文件名，产物就对不上官方 `images[]`，对齐校验直接失效。
/// - **`PACKAGES` 是追加语义**（spike 实测：加 curl 之后 luci-light/wpad-openssl 仍在），所以不加 `-k`。
/// - **`BIN_DIR` 指到本次构建目录**：不与 IB 缓存里可能残留的其它产物混在一起。
/// - **`FILES=<overlay 目录>`（参数 `overlay_dir`）决定配置注入进不进固件**：
///   依据是 IB 自己的 Makefile —— usage 第 51 行 `make image FILES="<path>"` → 第 340 行
///   `USER_FILES="$(FILES)"` → 第 262 行 `$(call prepare_rootfs,$(TARGET_DIR),$(USER_FILES),…)`
///   把该目录内容拷进 rootfs。少传它的后果很隐蔽（真机拆包实测抓到过）：退出码 0、
///   manifest 里 curl/htop 都在、固件能刷能启动，唯独 `/etc/uci-defaults/zzz-webbuilder` 不在里面，
///   也就是"包加对了、配置全丢"，用户刷完才发现 LAN IP 和 root 口令都没生效。
pub fn make_image_command(
    ib_root: &str,
    profile: &str,
    packages: &[String],
    out_dir: &str,
    cores: usize,
    wgetrc: &str,
    overlay_dir: Option<&str>,
) -> String {
    let mut cmd = format!(
        "cd {root} && WGETRC={wgetrc} make image PROFILE={profile} BIN_DIR={out} -j{cores}",
        wgetrc = sh_quote(wgetrc),
        root = sh_quote(ib_root),
        profile = sh_quote(profile),
        out = sh_quote(out_dir),
        cores = cores.max(1)
    );
    if !packages.is_empty() {
        // 以 '-' 开头的名字在 IB 语法里是"删掉这个包"（PACKAGES="-pkg"），API 层就该拒掉
        cmd.push_str(&format!(" PACKAGES={}", sh_quote(&packages.join(" "))));
    }
    if let Some(d) = overlay_dir.filter(|d| !d.is_empty()) {
        cmd.push_str(&format!(" FILES={}", sh_quote(d)));
    }
    cmd
}

/// ImageBuilder 的 manifest：每行一个包，形如 `<包名> - <版本>` 或 `<包名>`（也可能带 `arch`）。
pub fn parse_manifest(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let name = match line.split_once(" - ") {
            Some((n, _)) => n,
            None => line,
        };
        let name = name.split('@').next().unwrap_or(name).trim();
        if name.is_empty() || name.starts_with('#') {
            continue;
        }
        out.push(name.to_string());
    }
    out
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> BuildSpec {
        BuildSpec {
            version: "24.10.7".into(),
            target: "ath79".into(),
            subtarget: "generic".into(),
            profile_key: "8dev_carambola2".into(),
            packages: vec!["curl".into(), "htop".into()],
            root_password: "Adm$in'Pw".into(),
            ..Default::default()
        }
    }

    #[test]
    fn image_command_pins_profile_out_dir_and_jobs() {
        let cmd = make_image_command(
            "/opt/wrtbuilder/ib/24.10.7-ath79-generic/immortalwrt-imagebuilder-24.10.7-ath79-generic.Linux-x86_64",
            "8dev_carambola2",
            &["curl".into(), "htop".into()],
            "/opt/wrtbuilder/builds/b1/out",
            32,
            "/opt/wrtbuilder/builds/b1/wgetrc",
            Some("/opt/wrtbuilder/builds/b1/overlay"),
        );
        // FILES 是配置注入进不进固件的唯一开关（IB Makefile 第 51/262/340 行），
        // 少了它：退出码 0、包也在，但 /etc/uci-defaults/zzz-webbuilder 不在固件里
        assert!(cmd.contains("FILES='/opt/wrtbuilder/builds/b1/overlay'"), "{cmd}");
        assert!(cmd.contains("make image PROFILE='8dev_carambola2'"), "{cmd}");
        // 下载抖动交给 wget 自己重试（WGETRC 指到构建目录里那份）
        assert!(cmd.contains("WGETRC='/opt/wrtbuilder/builds/b1/wgetrc' make image"), "{cmd}");
        assert!(cmd.contains("BIN_DIR='/opt/wrtbuilder/builds/b1/out'"), "{cmd}");
        assert!(cmd.contains("-j32"), "{cmd}");
        assert!(cmd.contains("PACKAGES='curl htop'"), "{cmd}");
        // 用了 EXTRA_IMAGE_NAME 的话产物名就对不上官方 images[] 了
        assert!(!cmd.contains("EXTRA_IMAGE_NAME"), "{cmd}");
        // 加了 PACKAGES 也不该带 -k（-k 会把默认包全去掉 → 没有 luci）
        assert!(!cmd.contains(" -k"), "{cmd}");
        for key in ["tries = 5", "timeout = 25", "waitretry = 10", "retry_connrefused = on"] {
            assert!(WGETRC_CONTENT.contains(key), "wget 重试配置少了 {key}：{WGETRC_CONTENT}");
        }
    }

    #[test]
    fn image_command_omits_packages_when_none() {
        let cmd = make_image_command("/ib", "tl_wdr7650", &[], "/b/out", 0, "/b/wgetrc", None);
        assert!(!cmd.contains("PACKAGES"), "{cmd}");
        assert!(cmd.contains("-j1"), "核数读不到时至少 1 路：{cmd}");
    }

    /// 第三方包名必须进 PACKAGES：只把文件拷进 IB 的 packages/ 不会装进固件
    /// （真机踏过：25.12 那次退出码 0、manifest 173 个包、一句错没有，htop 就是不在）
    #[test]
    fn thirdparty_names_join_the_packages_argument() {
        let req: Vec<String> = vec!["curl".into()];
        let tp: Vec<String> = vec!["htop".into()];
        assert_eq!(image_packages(&req, &tp), vec!["curl".to_string(), "htop".to_string()]);
        // 同一个名字既填在可选包里、又递了链接 → 只出现一次
        let dup: Vec<String> = vec!["htop".into()];
        assert_eq!(image_packages(&dup, &tp), vec!["htop".to_string()]);
        // 只有第三方包时也不能空（PACKAGES 压根不传 → 包不会被装）
        assert_eq!(image_packages(&[], &tp), vec!["htop".to_string()]);
        // 空字串/空白不拼进去，否则 PACKAGES='curl ' 这种丑东西会进日志
        let dirty: Vec<String> = vec![" ".into()];
        assert_eq!(image_packages(&dirty, &tp), vec!["htop".to_string()]);
    }

    #[test]
    fn image_command_quotes_paths_with_spaces() {
        let cmd = make_image_command("/ib dir", "p", &[], "/b o/out", 4, "/b o/wgetrc", Some("/b o/overlay"));
        assert!(cmd.contains("'/ib dir'") && cmd.contains("'/b o/out'"), "{cmd}");
    }

    #[test]
    fn manifest_parsing_tolerates_both_layouts() {
        let text = "# comment\nbase-files - 1:24.10.7-r1\nlibc - 1.2.5\nwpad-openssl\n\n  luci-light - 2024.1 \n";
        assert_eq!(parse_manifest(text), vec!["base-files", "libc", "wpad-openssl", "luci-light"]);
        // 契约点名的三个包要能被认出来
        let l = parse_manifest(text);
        for p in ["wpad-openssl", "luci-light"] {
            assert!(l.iter().any(|m| m == p), "{p} 没解析出来");
        }
    }

    /// 真机撞到过一次的网络失败（原文照抄）。挑出来的必须是那句 opkg 的具体报错：
    /// `Collected errors:` 只是小标题，`make: *** [Makefile:337: image] Error 2` 只是记账行，
    /// 两者都不能当"第一条报错"给用户。
    #[test]
    fn first_problem_line_picks_the_real_cause_not_make_bookkeeping() {
        let lines = [
            "Downloading https://downloads.immortalwrt.org/releases/24.10.7/packages/mips_24kc/routing/Packages.gz".into(),
            "Signature check passed.".into(),
            "Installing packages...".into(),
            "Installing libc (1.2.5-r4) to root...".into(),
            "Collected errors:".into(),
            " * opkg_download: Failed to download https://downloads.immortalwrt.org/releases/24.10.7/targets/ath79/generic/packages/libgcc1_13.3.0-r4_mips_24kc.ipk, wget returned 4.".into(),
            " * opkg_install_cmd: Cannot install package libc.".into(),
            "make[2]: *** [Makefile:232: package_install] Error 255".into(),
            "make: *** [Makefile:337: image] Error 2".into(),
        ];
        let got = first_problem_line(&lines);
        assert!(got.contains("opkg_download") && got.contains("wget returned 4"), "{got}");
        assert!(!got.starts_with("Collected"), "{got}");
        // 这种失败要被判成"重跑就好"，否则用户只能自己猜
        assert!(transient_signal(&lines).is_some(), "网络抖动没认出来");
    }

    /// 实测 24.10.7 ath79/generic 撞到的三个"假缺失"，全部来自包名带 ABI 后缀。
    /// 不处理的话每次构建都会冒一条 error 级"少了 3 个出厂包"，用户以为固件坏了。
    #[test]
    fn factory_names_tolerate_abi_suffixes() {
        let m: Vec<String> = ["libc", "libgcc1", "libustream-openssl20201210", "nftables-json", "luci-light", "wpad-openssl"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for (want, ok) in [
            ("libc", true),
            ("libgcc", true),
            ("libustream-openssl", true),
            ("nftables", true),
            ("luci-light", true),
            ("luci", true),
            ("wpad-openssl", true),
            ("firewall4", false),
            ("dnsmasq-full", false),
        ] {
            assert_eq!(provides(&m, want), ok, "provides({m:?}, {want}) 判错了");
        }
        // 后缀只允许数字或 -：允许字母的话 libc 会被 libcap 顶掉，就成了"看着在、其实没有"
        let with_cap: Vec<String> = ["libcap".to_string()].to_vec();
        assert!(!provides(&with_cap, "libc"), "libcap 不该顶掉 libc");
    }

    /// 实测 25.12.2 ath79/generic 冷缓存构建：apk 自己拉包的报错写法与 24.10 的 opkg 不一样。
    /// 只写 `wget returned 4` 的话，这类抖动不会被判成「重跑就好」，用户白等 8 分钟拿到一条红字。
    #[test]
    fn apk_style_network_failure_is_retried() {
        let lines = [
            "Installing packages...".to_string(),
            "( 77/178) Installing kmod-nft-fullcone (6.12.103.2023.05.17~07d93b62-r3)".to_string(),
            "ERROR: wget: exited with error 4".to_string(),
            "ERROR: kmod-nft-fullcone-6.12.103.2023.05.17~07d93b62-r3: unexpected end of file".to_string(),
            "1 error; 20.0 MiB in 177 packages".to_string(),
            "make[2]: *** [Makefile:254: package_install] Error 1".to_string(),
            "make: *** [Makefile:357: image] Error 2".to_string(),
        ];
        let sig = transient_signal(&lines).expect("25.12 的 apk 网络抖动没认出来");
        assert!(sig.contains("wget: exited with error 4"), "{sig}");
    }

    #[test]
    fn configuration_failures_are_not_retried() {
        // profile 拼错、包名不存在这类问题重跑一百次也是同样结果，不能浪费 4 分钟
        let lines = ["make: *** No rule to make target 'not_a_real_profile'.  Stop.".to_string()];
        assert!(transient_signal(&lines).is_none(), "{:?}", transient_signal(&lines));
        assert!(first_problem_line(&lines).contains("No rule to make target"), "{}", first_problem_line(&lines));
    }

    #[test]
    fn silent_make_still_gets_an_explanation() {
        assert!(first_problem_line(&[]).contains("没有任何输出"), "{}", first_problem_line(&[]));
        // 只有已知噪音时也不要装作无事发生
        let only_noise = ["perl: warning: Setting locale failed.".to_string()];
        assert!(!first_problem_line(&only_noise).contains("perl"), "{}", first_problem_line(&only_noise));
    }

    #[test]
    fn command_failure_text_has_the_three_parts() {
        let f = Fail::command(STAGE_IMAGE, "make_image_failed", "cd /ib && make image", "make[3]: *** [image-commands] Error 1", 2);
        assert_eq!(f.code, "make_image_failed");
        assert!(f.text.contains("make image 失败（退出码 2）"), "{}", f.text);
        assert!(f.text.contains("执行的命令：cd /ib && make image"), "{}", f.text);
        assert!(f.text.contains("第一条报错：make[3]"), "{}", f.text);
    }

    #[test]
    fn vault_gives_secrets_exactly_once() {
        let v = SecretVault::new();
        v.put("b1", spec());
        assert_eq!(v.len(), 1);
        assert!(v.take("b1").unwrap().root_password.contains('$'));
        assert!(v.take("b1").is_none(), "第二次拿必须拿不到（口令只允许用一次）");
        v.put("b2", spec());
        v.forget("b2");
        assert!(v.is_empty());
    }

    #[tokio::test]
    async fn missing_vault_entry_fails_with_a_clear_reason() {
        // 服务重启后排队中的构建：拿不到口令要明确失败，不能默默做个没密码的固件
        let db = crate::db::open_memory().unwrap();
        db.lock().await.execute(
            "INSERT INTO builds (id, created_at, status, spec_json) VALUES ('b1',1,'running','{}')",
            [],
        ).unwrap();
        let job = BuildJob {
            cfg: Config::from_env(),
            db,
            meta: Arc::new(MetaService::new(&Config::from_env(), crate::db::open_memory().unwrap())),
            runner: Arc::new(SshRunner::new(Config::from_env().ssh)),
            buses: events::BusRegistry::new(),
            secrets: Arc::new(SecretVault::new()),
        };
        let err = job.load_spec("b1").await.unwrap_err();
        assert_eq!(err.code, "secrets_lost");
        assert!(err.text.contains("重启") && err.text.contains("重新提交"), "{}", err.text);
    }

    #[test]
    fn stored_spec_has_no_plaintext_password() {
        // POST /api/builds 落库前先抹口令（成功标准 7：DB 只有 crypt 哈希）
        let (sanitized, flags) = spec().sanitized_for_recipe();
        let json = serde_json::to_string(&sanitized).unwrap();
        assert!(!json.contains("Adm$in'Pw"), "落库的 spec 里还有明文：{json}");
        assert!(flags.root_password, "要记住'原本填过'，否则前端不知道要重填");
    }
}
