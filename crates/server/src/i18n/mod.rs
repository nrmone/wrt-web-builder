//! 包名中文显示：接入 `wrt-packages-i18n` 数据源（plans/feat-pkg-i18n-cn-display.md）。
//!
//! 本模块负责**写入侧**：从上游抓 TSV → 校验 SCHEMA_VERSION → 事务落库 → 读状态。
//! **读取侧**（把中文名拼进 search / common-state / device / lookup 的响应）走
//! [`load_snapshot`] / [`resolve_batch`] 这两个吃 `&Db` 的函数 —— 中文名只用于显示，
//! 不参与包名校验 / `PACKAGES=` / 存在性判定。
//!
//! ## 抓取流程（为什么这么绕）
//!
//! 1. **主路**：jsDelivr 元数据接口解析最新 tag（`data.jsdelivr.com` 不被 CDN 边缘缓存，拿到的总是真 tag）。
//!    仅当基址是默认 `cdn.jsdelivr.net` 才走这条路；镜像 / 本地地址直接跳到第 2 步。
//! 2. **兜底**：`HEAD <base>@latest/data/packages.tsv` 读 `x-jsd-version` 头，且**必须**
//!    `x-jsd-version-type: version` 才认为版本可信 —— `@latest` 的解析结果会被 CDN 边缘缓存最长 12 小时，
//!    拿到 `branch` 说明这个版本号是缓存里的旧解析，不可信。
//! 3. 版本可信 → 与本地 `pkg_i18n_meta.version` 比对，**相同就一个后续请求都不发**；
//!    不同才下载（一律用 `<base>@<tag>/…` 的不可变 URL，避开 12 小时缓存）。
//! 4. 版本不可信（只有 `branch`）→ 直接下载主表比 sha256：与本地存的内容哈希相同就跳过。
//!    不这样做会怎样：`data.jsdelivr.com` 被墙而 CDN 通（国内常见）时，界面会永远停在旧数据且没有任何提示。
//!
//! ## 失败口径
//!
//! 抓不到**绝不显示错的东西**（回英文原名），但**显式告警**：失败原因写进 `pkg_i18n_meta.last_error`，
//! 构建页告警条与设置页状态卡都读它。上游 `SCHEMA_VERSION` 前进时**拒绝入库**、继续用旧数据 ——
//! 否则上游改列序时我们会把 `note` 当 `cat` 存进去，界面显示一串错位的文本。

pub mod parse;

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::config::{PKG_I18N_BASE_DEFAULT, PKG_I18N_BASE_ENV_KEY};
use crate::db::{now_ts, Db};
use crate::error::{ApiError, Code};
use crate::meta::http::{FetchError, Http};

use self::parse::{PkgI18nRow, PkgI18nTables};

/// 本程序认识的上游 `SCHEMA_VERSION`。上游前进（>1）时拒绝入库，见模块头注释。
const SUPPORTED_SCHEMA: i32 = 1;

/// 一次更新的结果（`POST /api/packages/i18n/update` 的 `status` 字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// 下载并入库了
    Updated { version: String, rows: usize },
    /// 版本没变（或 branch 兜底比内容相同），没下载
    UpToDate { version: String },
}

/// 版本解析的两种结论。
enum Resolved {
    /// 可信 tag（元数据接口给的，或 HEAD 头里 `type: version` 的）
    Trusted(String),
    /// 不可信（只有 `branch` / 没有版本头）→ 走 sha256 比内容
    Untrusted,
}

/// `pkg_i18n_meta` 的一行（`updated_at` 只写不读，不回显）。
struct MetaRow {
    version: String,
    sha256: String,
    schema_version: i32,
    row_count: i64,
    alias_count: i64,
    fetched_at: i64,
    last_error: String,
}

/// 包名中文显示服务。**不做进程级数据缓存**：一次请求现取几百行装 HashMap 就够
/// （见 [`load_snapshot`]），缓存多一份「更新后何时失效」的状态。
pub struct PkgI18nService {
    db: Db,
    /// 数据源基址（无末尾斜杠）。环境在进程生命周期内不变，构造时定死即可。
    base: String,
}

impl PkgI18nService {
    /// 生产入口：基址读 [`crate::config::pkg_i18n_base`]（`.env` → 校验 → 回落默认）。
    pub fn new(db: Db) -> Self {
        Self::with_base(db, crate::config::pkg_i18n_base())
    }

    /// 测试 / 集成走查入口：基址显式给（指向本地 HTTP 服务器）。
    pub fn with_base(db: Db, base: String) -> Self {
        Self { db, base: base.trim_end_matches('/').to_string() }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    // ---------------- 版本解析 ----------------

    /// 按「主路 → 兜底」解析上游最新版本。两条都拿不到才 Err。
    async fn resolve_latest(&self) -> Result<Resolved, FetchError> {
        // 主路：元数据接口（仅默认 jsDelivr CDN；镜像/本地直接跳过，不算失败）
        match self.metadata_latest().await {
            Ok(Some(tag)) => return Ok(Resolved::Trusted(tag)),
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "包名中文数据源：元数据接口解析版本失败，退回 HEAD 头兜底"),
        }
        // 兜底：HEAD @latest 读 x-jsd-version 头
        let http = self.http_for_ref("latest");
        let (status, ver, vtype) = http.head_jsd_version("data/packages.tsv").await?;
        if !(200..300).contains(&status) {
            return Err(FetchError::HttpStatus { url: http.url("data/packages.tsv"), status });
        }
        match (ver, vtype) {
            (Some(v), Some(t)) if t.eq_ignore_ascii_case("version") && !v.trim().is_empty() => {
                Ok(Resolved::Trusted(v.trim().to_string()))
            }
            // branch / 缺头：版本不可信，交给 sha256 比内容
            _ => Ok(Resolved::Untrusted),
        }
    }

    /// jsDelivr 元数据接口：`{"versions":[{"version":"…"}]}` → 最大版本号。
    ///
    /// 只对默认 `cdn.jsdelivr.net` 基址有意义（数据 API 在 `data.jsdelivr.com`，是 jsDelivr 专属）；
    /// 其它基址返回 `Ok(None)` 直接走 HEAD 兜底。不这样做会怎样：集成走查把基址指到本地服务器时，
    /// 若还去打真的 `data.jsdelivr.com`，会拿到真实 tag 再去本地服务器下载 → 404，走查直接测歪。
    fn metadata_http(&self) -> Option<(Http, String)> {
        let rest = self.base.strip_prefix("https://cdn.jsdelivr.net")?;
        if rest.is_empty() {
            return None;
        }
        Some((Http::for_base("https://data.jsdelivr.com"), format!("v1/packages{rest}")))
    }

    async fn metadata_latest(&self) -> Result<Option<String>, FetchError> {
        let Some((http, path)) = self.metadata_http() else { return Ok(None) };
        let v: Value = http.json(&path).await?;
        let Some(arr) = v.get("versions").and_then(|a| a.as_array()) else { return Ok(None) };
        let versions: Vec<String> = arr
            .iter()
            .filter_map(|e| e.get("version").and_then(|s| s.as_str()))
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        // tags 对 gh 仓库恒为 {}，不能读它（实测）；versions 取数字段最大的一个
        Ok(versions
            .into_iter()
            .max_by_key(|v| version_key(v))
            .filter(|v| !version_key(v).is_empty()))
    }

    // ---------------- 更新 ----------------

    /// 跑一次「比对 → 需要才下载 → 事务入库」。失败会把原因写进 `last_error` 再抛出。
    pub async fn update_if_new(&self) -> Result<UpdateOutcome, ApiError> {
        match self.update_inner().await {
            Ok(outcome) => Ok(outcome),
            Err(e) => {
                // 失败原因必须落库：构建页告警条与设置页状态卡都读它（界面静默回英文，但告警要看得见）
                self.record_error(e.message()).await;
                Err(e)
            }
        }
    }

    async fn update_inner(&self) -> Result<UpdateOutcome, ApiError> {
        let resolved = self.resolve_latest().await?;
        let meta = self.load_meta().await?;
        match resolved {
            Resolved::Trusted(tag) => {
                // 与本地版本相同 → 一个后续请求都不发
                if let Some(m) = &meta {
                    if !tag.is_empty() && m.version == tag {
                        return Ok(UpdateOutcome::UpToDate { version: tag });
                    }
                }
                self.fetch_and_store(&tag, &tag, None).await
            }
            Resolved::Untrusted => {
                // 版本不可信：直接下载主表比 sha256，相同就跳过（data.jsdelivr.com 被墙时的活路）
                let pkg = self.http_for_ref("latest").bytes("data/packages.tsv").await?;
                let hash = sha256_hex(&pkg);
                if let Some(m) = &meta {
                    if !m.sha256.is_empty() && m.sha256 == hash {
                        return Ok(UpdateOutcome::UpToDate { version: m.version.clone() });
                    }
                }
                self.fetch_and_store("latest", "branch", Some(pkg.to_vec())).await
            }
        }
    }

    /// 校验 SCHEMA_VERSION → 下载主表与 alias → 入库。`r` 是 URL 里的版本引用（tag 或 latest），
    /// `version_label` 是写进 `pkg_i18n_meta.version` 的值（不可信时存 `branch`）。
    async fn fetch_and_store(&self, r: &str, version_label: &str, pre_pkg: Option<Vec<u8>>) -> Result<UpdateOutcome, ApiError> {
        let http = self.http_for_ref(r);
        let schema_text = http.text("SCHEMA_VERSION").await?;
        let schema = schema_text.trim().parse::<i32>().map_err(|_| {
            ApiError::upstream(Code::UpstreamParse, format!("SCHEMA_VERSION 解析不出整数：{:?}", schema_text.trim()), None)
        })?;
        if schema > SUPPORTED_SCHEMA {
            // 拒绝入库、继续用旧数据：上游改列序/加列时，入库会把 note 当 cat 存，界面显示错位文本
            return Err(ApiError::upstream(
                Code::UpstreamParse,
                format!("数据格式版本 {schema} 本程序不认识（只支持 ≤{SUPPORTED_SCHEMA}），已拒绝入库，继续用旧数据"),
                None,
            ));
        }
        let pkg_bytes = match pre_pkg {
            Some(b) => b,
            None => http.bytes("data/packages.tsv").await?.to_vec(),
        };
        let alias_bytes = http.bytes("data/alias.tsv").await?;
        let hash = sha256_hex(&pkg_bytes);
        self.store(&pkg_bytes, &alias_bytes, schema, version_label, &hash).await
    }

    /// 解析 + 单事务整表替换。解析在拿锁之前做完：锁里只跑 SQLite 同步写，不跨 await。
    async fn store(&self, pkg_bytes: &[u8], alias_bytes: &[u8], schema: i32, version: &str, sha: &str) -> Result<UpdateOutcome, ApiError> {
        let rep = parse::parse_packages_tsv(pkg_bytes)
            .map_err(|e| ApiError::upstream(Code::UpstreamParse, format!("packages.tsv 解析失败：{e}"), None))?;
        let alias = parse::parse_alias_tsv(alias_bytes)
            .map_err(|e| ApiError::upstream(Code::UpstreamParse, format!("alias.tsv 解析失败：{e}"), None))?;

        let mut conn = self.db.lock().await;
        let tx = conn.transaction().map_err(|e| ApiError::internal(format!("开启事务失败：{e}")))?;
        tx.execute("DELETE FROM pkg_i18n", []).map_err(|e| ApiError::internal(format!("清空 pkg_i18n 失败：{e}")))?;
        {
            let mut stmt = tx
                .prepare("INSERT INTO pkg_i18n(pkg,zh,note,cat) VALUES(?1,?2,?3,?4)")
                .map_err(|e| ApiError::internal(format!("准备 pkg_i18n 插入失败：{e}")))?;
            for r in &rep.rows {
                stmt.execute(params![r.pkg, r.zh, r.note, r.cat])
                    .map_err(|e| ApiError::internal(format!("写入 pkg_i18n 失败：{e}")))?;
            }
        }
        tx.execute("DELETE FROM pkg_i18n_alias", []).map_err(|e| ApiError::internal(format!("清空 pkg_i18n_alias 失败：{e}")))?;
        {
            let mut stmt = tx
                .prepare("INSERT INTO pkg_i18n_alias(alias,pkg) VALUES(?1,?2)")
                .map_err(|e| ApiError::internal(format!("准备 alias 插入失败：{e}")))?;
            for (a, p) in &alias {
                stmt.execute(params![a, p]).map_err(|e| ApiError::internal(format!("写入 alias 失败：{e}")))?;
            }
        }
        let now = now_ts();
        // upsert 单行 meta：成功入库就把 last_error 清空（上一轮的失败原因不该继续挂在界面上）
        tx.execute(
            "INSERT INTO pkg_i18n_meta(id,version,sha256,schema_version,row_count,alias_count,fetched_at,last_error,updated_at)
             VALUES(1,?1,?2,?3,?4,?5,?6,'',?7)
             ON CONFLICT(id) DO UPDATE SET version=excluded.version, sha256=excluded.sha256,
               schema_version=excluded.schema_version, row_count=excluded.row_count,
               alias_count=excluded.alias_count, fetched_at=excluded.fetched_at,
               last_error='', updated_at=excluded.updated_at",
            params![version, sha, schema, rep.rows.len() as i64, alias.len() as i64, now, now],
        )
        .map_err(|e| ApiError::internal(format!("写入 pkg_i18n_meta 失败：{e}")))?;
        tx.commit().map_err(|e| ApiError::internal(format!("提交事务失败：{e}")))?;
        tracing::info!(version, rows = rep.rows.len(), alias = alias.len(), skipped = rep.skipped, "包名中文数据已更新入库");
        Ok(UpdateOutcome::Updated { version: version.to_string(), rows: rep.rows.len() })
    }

    // ---------------- 状态与错误 ----------------

    /// `GET /api/packages/i18n/status`。**只读本地库，不打网络**：构建页每次加载都读它，
    /// 不能让它变成每次打开构建页都去打一遍 jsDelivr。「上游有没有新版」由手动更新接口回答。
    ///
    /// `updating` 不在这儿给 —— 那是 [`crate::app::App::i18n_updating`] 的运行时状态，
    /// 由 API handler 合并进响应（服务本身不持那个 AtomicBool）。
    pub async fn status(&self) -> Result<Value, ApiError> {
        let meta = self.load_meta().await?;
        Ok(json!({
            "base_url": self.base,
            "env_key": PKG_I18N_BASE_ENV_KEY,
            "using_default": self.base == PKG_I18N_BASE_DEFAULT,
            "version": meta.as_ref().filter(|m| !m.version.is_empty()).map(|m| m.version.clone()),
            "schema_version": meta.as_ref().map(|m| m.schema_version),
            "row_count": meta.as_ref().map(|m| m.row_count),
            "alias_count": meta.as_ref().map(|m| m.alias_count),
            "fetched_at": meta.as_ref().map(|m| m.fetched_at),
            "last_error": meta.as_ref().filter(|m| !m.last_error.is_empty()).map(|m| m.last_error.clone()),
            "supported_schema_version": SUPPORTED_SCHEMA,
        }))
    }

    async fn load_meta(&self) -> Result<Option<MetaRow>, ApiError> {
        let db = self.db.lock().await;
        db.query_row(
            "SELECT version,sha256,schema_version,row_count,alias_count,fetched_at,last_error
             FROM pkg_i18n_meta WHERE id=1",
            [],
            |r| {
                Ok(MetaRow {
                    version: r.get(0)?,
                    sha256: r.get(1)?,
                    schema_version: r.get(2)?,
                    row_count: r.get(3)?,
                    alias_count: r.get(4)?,
                    fetched_at: r.get(5)?,
                    last_error: r.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|e| ApiError::internal(format!("读取 pkg_i18n_meta 失败：{e}")))
    }

    /// 失败原因落库（构建页告警条 / 设置页状态卡读它）。行不存在时会带默认值建出来。
    async fn record_error(&self, msg: &str) {
        let db = self.db.lock().await;
        let now = now_ts();
        let res = db.execute(
            "INSERT INTO pkg_i18n_meta(id,last_error,updated_at) VALUES(1,?1,?2)
             ON CONFLICT(id) DO UPDATE SET last_error=?1, updated_at=?2",
            params![msg, now],
        );
        if let Err(e) = res {
            tracing::warn!(error = %e, "包名中文数据源：失败原因都写不进库（数据库坏了？）");
        }
    }

    // ---------------- 抓取 URL ----------------

    /// 按版本引用造访问器：`<base>@<r>`。显式 tag / `latest` 都是不可变或稳定的 jsDelivr 路径形态，
    /// 拼出来的 `data/packages.tsv` 等相对路径由 [`Http::url`] 接上。
    fn http_for_ref(&self, r: &str) -> Http {
        Http::for_base(format!("{}@{}", self.base, r))
    }
}

// ---------------- 读取侧（显示用） ----------------

/// 显示层要的中文名信息。
#[derive(Debug, Clone)]
pub struct PkgI18nInfo {
    pub zh: String,
    pub note: String,
    pub cat: String,
}

/// 从已打开的连接载入快照（**同步**：调用方已持锁时用这个，避免二次加锁死锁）。
pub fn load_snapshot_from(conn: &rusqlite::Connection) -> PkgI18nTables {
    let mut rows = Vec::new();
    if let Ok(mut stmt) = conn.prepare("SELECT pkg,zh,note,cat FROM pkg_i18n") {
        if let Ok(mapped) = stmt.query_map([], |r| {
            Ok(PkgI18nRow { pkg: r.get(0)?, zh: r.get(1)?, note: r.get(2)?, cat: r.get(3)? })
        }) {
            rows.extend(mapped.flatten());
        }
    }
    let mut alias = Vec::new();
    if let Ok(mut stmt) = conn.prepare("SELECT alias,pkg FROM pkg_i18n_alias") {
        if let Ok(mapped) = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))) {
            alias.extend(mapped.flatten());
        }
    }
    PkgI18nTables::build(rows, alias)
}

/// 从库里现取快照（自己加锁）。没抓过/表空 → 空表，解析全 miss，界面回英文。
pub async fn load_snapshot(db: &Db) -> PkgI18nTables {
    let conn = db.lock().await;
    load_snapshot_from(&conn)
}

/// 解析一批包名：返回**命中**的名字 → 中文名信息；miss 的名字不在 map 里（调用方给 null）。
/// 表是空的直接返回空 map（不打数据库之外的任何开销）。
pub async fn resolve_batch(db: &Db, names: &[String]) -> HashMap<String, PkgI18nInfo> {
    let mut out = HashMap::new();
    let tables = load_snapshot(db).await;
    if tables.is_empty() {
        return out;
    }
    for name in names {
        if let Some((row, _rule)) = tables.resolve(name) {
            out.insert(
                name.clone(),
                PkgI18nInfo { zh: row.zh.clone(), note: row.note.clone(), cat: row.cat.clone() },
            );
        }
    }
    out
}

/// `POST /api/packages/i18n/lookup` 的实现：批量解析 → `{version, items}`，**只回命中的**。
///
/// `version` 是本地快照的版本号（没抓过则 null）——前端拿它判断「这批中文名是基于哪一版数据」。
/// 给「已选包 chip」用：草稿/配方里的名字没有别的来路能带中文名。
pub async fn lookup(db: &Db, names: &[String]) -> Result<Value, ApiError> {
    let version = {
        let conn = db.lock().await;
        conn.query_row("SELECT version FROM pkg_i18n_meta WHERE id=1", [], |r| r.get::<_, String>(0))
            .optional()
            .map_err(|e| ApiError::internal(format!("读取本地快照版本失败：{e}")))?
            .filter(|v| !v.is_empty())
    };
    let tables = load_snapshot(db).await;
    let mut items = serde_json::Map::new();
    for name in names {
        if let Some((row, _rule)) = tables.resolve(name) {
            items.insert(name.clone(), json!({ "zh": row.zh, "note": row.note, "cat": row.cat }));
        }
    }
    Ok(json!({ "version": version, "items": Value::Object(items) }))
}

/// 把一个包的中文名并进响应对象。`note`/`cat` 由调用方按需打开：
/// search 三个都要，device 出厂包要 `zh`+`note`，common-state 只要 `zh`。
/// **命中**给真值，**miss 一律 `null`**（前端判空只用看一个字段，不用区分空串和缺失）。
pub fn apply_i18n_fields(
    tables: &PkgI18nTables,
    name: &str,
    obj: &mut serde_json::Map<String, Value>,
    note: bool,
    cat: bool,
) {
    let row = tables.resolve(name).map(|(r, _)| r);
    let put = |obj: &mut serde_json::Map<String, Value>, key: &str, val: Value| {
        obj.insert(key.to_string(), val);
    };
    match row {
        Some(r) => {
            put(obj, "zh", json!(r.zh));
            if note {
                put(obj, "note", json!(r.note));
            }
            if cat {
                put(obj, "cat", json!(r.cat));
            }
        }
        None => {
            put(obj, "zh", Value::Null);
            if note {
                put(obj, "note", Value::Null);
            }
            if cat {
                put(obj, "cat", Value::Null);
            }
        }
    }
}

// ---------------- 小工具 ----------------

/// 版本号 → 数字段元组（`2026.12.6` → `[2026,12,6]`），给 max 比较用。
/// 解析不出的段直接丢：上游 tag 是 `vYYYY.M.D`（月/日不补零），正常都能解析。
fn version_key(v: &str) -> Vec<u64> {
    v.trim().trim_start_matches('v').split('.').filter_map(|p| p.parse::<u64>().ok()).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_key_parses_and_strips_v() {
        assert_eq!(version_key("2026.12.6"), vec![2026, 12, 6]);
        assert_eq!(version_key("v2026.9.1"), vec![2026, 9, 1]);
        assert!(version_key("not-a-version").is_empty());
        // 月/日不补零也要能比大小：12 月 > 9 月
        assert!(version_key("2026.12.6") > version_key("2026.9.1"));
    }

    #[test]
    fn sha256_hex_is_stable() {
        // 已知向量：空串的 sha256
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[tokio::test]
    async fn status_on_empty_db_reports_never_fetched() {
        let db = crate::db::open_memory().unwrap();
        let svc = PkgI18nService::with_base(db, "https://cdn.jsdelivr.net/gh/nrmone/wrt-packages-i18n".into());
        let s = svc.status().await.unwrap();
        assert_eq!(s["version"], Value::Null, "从没抓过：version 是 null 不是空串");
        assert_eq!(s["last_error"], Value::Null);
        assert_eq!(s["row_count"], Value::Null);
        assert_eq!(s["using_default"], true);
        assert_eq!(s["supported_schema_version"], SUPPORTED_SCHEMA);
        assert_eq!(s["env_key"], PKG_I18N_BASE_ENV_KEY);
    }

    #[tokio::test]
    async fn metadata_http_only_for_default_cdn() {
        let db = crate::db::open_memory().unwrap();
        let jsd = PkgI18nService::with_base(db.clone(), "https://cdn.jsdelivr.net/gh/nrmone/wrt-packages-i18n".into());
        let (http, path) = jsd.metadata_http().expect("默认 CDN 基址要解析出元数据接口");
        assert_eq!(http.base, "https://data.jsdelivr.com");
        assert_eq!(path, "v1/packages/gh/nrmone/wrt-packages-i18n");

        // 镜像 / 本地地址：不走元数据接口（集成走查靠这个落在 HEAD 兜底上）
        let mirror = PkgI18nService::with_base(db.clone(), "https://gcore.jsdelivr.net/gh/nrmone/wrt-packages-i18n".into());
        assert!(mirror.metadata_http().is_none());
        let local = PkgI18nService::with_base(db, "http://127.0.0.1:8079/gh/nrmone/wrt-packages-i18n".into());
        assert!(local.metadata_http().is_none());
    }
}
