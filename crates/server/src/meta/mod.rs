//! 元数据服务：抓取官方目录/文件 → 入库 → 查询时优先走库。
//!
//! **两个源并存**（ImmortalWrt + OpenWrt）：每个方法都带 [`Source`]，
//! 五张 meta 表的主键第一位就是它。**为什么不能只留一个 download_base 字段**：
//! 两个站都有 24.10.7 / 25.12.2 这种同号版本，不带源就会互相覆盖 ——
//! 现象是两个页面看起来都正常，但抓来的是同一个站的机型与包，构建也照错的源走。
//!
//! 抓取策略（为什么不是"启动时全抓完"）：
//! - 版本列表：每次刷新抓 1 个请求
//! - targets/subtargets：每个版本 1 + target数（实测 24.10.7 是 39）个请求，刷新时抓
//! - `profiles.json`（机型）：**按需抓**。全量约 150 个子目标、每版本几十 MB，启动时抓没必要；
//!   但提供 `POST /api/prefetch` 让前端在用户打开"按厂商选机型"前后台补齐
//! - 包索引：**按需建**（每个 version+arch 一份），同样提供预热接口
//!
//! snapshots 的内容每天变，所以 snapshots 的机型/索引数据超过 `snapshots_ttl_hours` 视为过期自动重取；
//! 正式版（x.y.z）内容不变，只会被手动刷新覆盖。

pub mod dirindex;
pub mod http;
pub mod pkgindex;
pub mod profiles;
pub mod targets;
pub mod versions;

use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::config::Source;
use crate::db::{now_ts, Db};
use crate::error::{ApiError, Code};
use crate::settings::Runtime;

use self::dirindex::{is_safe_component, is_valid_version, release_tuple};
use self::http::Http;
use self::profiles::{flatten, ProfilesFile};
use self::versions::{base_url_for, select_versions, VersionEntry};

/// 发现 feed / 抓 subtarget 列表时的并发上限：再高就开始像攻击官方站了
const FETCH_CONCURRENCY: usize = 4;
/// 版本列表的目录路径（相对各源 base）。`api::settings::source_test` 也用它：
/// 测试连接与刷新版本列表必须打同一个路径，否则会出现「测试说通、刷新还是失败」。
pub const RELEASES_INDEX: &str = "releases/";


/// `device_detail` 的一行原始记录（字段多，起个名免得签名里刷一长套元组）：
/// model, vendor, supported_devices, images, device_packages, default_packages,
/// image_prefix, arch_packages, file_size_limits, source_version_number, fetched_at
type DeviceDetailRaw = (String, String, String, String, String, String, String, String, String, String, i64);

pub struct MetaService {
    pub db: Db,
    /// TTL 在 `is_stale` 现读：以前是启动时算死的字段，「改了 TTL，『数据可能过期』判定不变」。
    runtime: Arc<Runtime>,
}

impl MetaService {
    pub fn new(runtime: Arc<Runtime>, db: Db) -> Self {
        Self { db, runtime }
    }

    /// 该源本次生效的下载基址。**现读**而不是烘成字段：
    /// 字段只有一个，两页共用它 = 两个页面抓同一个站（最难查的隐性故障）。
    pub fn base(&self, source: Source) -> String {
        source.base_in(&self.runtime.cfg()).to_string()
    }

    /// 按源造一个访问器。`Http` 只是「共享 Client + 一个 base」的薄壳
    /// （见 [`Http::for_base`]）：连接池、UA、超时都只建一次，
    /// 每次抓取变的只是 base。所以这里可以放心按调用现造。
    pub fn http_for(&self, source: Source) -> Http {
        Http::for_base(self.base(source))
    }

    /// 该源某版本的元数据根地址（前端与日志都会看到它，用来确认「这份数据来自哪个站」）
    pub fn base_for(&self, source: Source, version: &str) -> String {
        base_url_for(&self.base(source), version)
    }

    // ---------------- 参数校验 ----------------

    fn check_version(&self, version: &str) -> Result<(), ApiError> {
        if is_valid_version(version) {
            Ok(())
        } else {
            Err(ApiError::bad_with(
                Code::InvalidRequest,
                "version 只接受 snapshots 或 x.y.z 形式的正式版号",
                json!({ "version": version }),
            ))
        }
    }

    fn check_component(&self, what: &str, value: &str) -> Result<(), ApiError> {
        if is_safe_component(value) {
            Ok(())
        } else {
            Err(ApiError::bad_with(
                Code::InvalidRequest,
                format!("{what} 含有非法字符"),
                json!({ what: value }),
            ))
        }
    }

    // ---------------- 版本列表 ----------------

    /// 抓该源的 `/releases/` 并重写该源在 `meta_versions` 里的那几行。
    /// **只删自己源的行**：删全表会让另一个源的版本列表在刷新瞬间变空。
    pub async fn refresh_versions(&self, source: Source) -> Result<Vec<VersionEntry>, ApiError> {
        let html = self.http_for(source).text(RELEASES_INDEX).await?;
        let base = self.base(source);
        let entries = select_versions(&html, &base, 2);
        if entries.len() < 2 {
            tracing::warn!(source = source.slug(), count = entries.len(), "版本列表异常地短，该源的目录结构可能变了");
        }

        let ts = now_ts();
        let db = self.db.lock().await;
        db.execute("DELETE FROM meta_versions WHERE source=?1", params![source.slug()])?;
        for e in &entries {
            db.execute(
                "INSERT INTO meta_versions(source,channel,display,version_number,series,base_url,fetched_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![source.slug(), e.channel, e.display, e.version_number, e.series, e.base_url, ts],
            )?;
        }
        drop(db);
        tracing::info!(source = source.slug(), versions = ?entries.iter().map(|e| &e.version_number).collect::<Vec<_>>(), "版本列表已刷新");
        Ok(entries)
    }

    /// 读库里该源的版本列表（顺序：snapshots 在前，其余按版本号降序）。
    /// 版本号在两个源之间**可以相同**（24.10.7 两边都有），所以响应里带 source 与 base_url，
    /// 前端不能只按 version_number 认数据。
    pub async fn stored_versions(&self, source: Source) -> Result<Value, ApiError> {
        let db = self.db.lock().await;
        let mut stmt = db.prepare(
            "SELECT channel,display,version_number,series,base_url,fetched_at FROM meta_versions WHERE source=?1",
        )?;
        let mut rows: Vec<Value> = stmt
            .query_map(params![source.slug()], |r| {
                Ok(json!({
                    "channel": r.get::<_, String>(0)?,
                    "display": r.get::<_, String>(1)?,
                    "version_number": r.get::<_, String>(2)?,
                    "series": r.get::<_, Option<String>>(3)?,
                    "base_url": r.get::<_, String>(4)?,
                    "fetched_at": r.get::<_, i64>(5)?,
                }))
            })?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        drop(db);

        rows.sort_by(|a, b| {
            let key = |v: &Value| match v["channel"].as_str() {
                Some("snapshots") => (0u8, (0, 0, 0)),
                _ => (
                    1u8,
                    release_tuple(v["version_number"].as_str().unwrap_or("")).unwrap_or((0, 0, 0)),
                ),
            };
            key(a).cmp(&key(b))
        });
        Ok(json!({ "source": source.slug(), "versions": rows, "count": rows.len() }))
    }

    // ---------------- targets / subtargets ----------------

    pub async fn refresh_targets(&self, source: Source, version: &str) -> Result<usize, ApiError> {
        self.check_version(version)?;
        // Http 的 path 是相对该源 base 的，所以这里要带 releases/<v>/ 或 snapshots/ 前缀
        let http = self.http_for(source);
        let path = targets_path(version);
        let html = http.text(&path).await?;

        let target_names = targets::parse_targets(&html);
        let mut pairs: Vec<(String, String)> = Vec::new();
        for t in &target_names {
            let sub_html = http.text(&format!("{path}{t}/")).await?;
            for s in targets::parse_subtargets(&sub_html) {
                pairs.push((t.clone(), s));
            }
        }

        let ts = now_ts();
        let db = self.db.lock().await;
        // arch / 机型数由 store_subtargets 从 meta_devices 派生，在这里写 NULL 会把包搜索弄坏（见该函数注释）
        let stored = targets::store_subtargets(&db, source, version, &pairs, ts)?;
        drop(db);
        self.set_status(source, version, "targets", json!({ "fetched_at": ts, "count": stored }))
            .await?;
        tracing::info!(source = source.slug(), version, subtargets = stored, "target 列表已刷新");
        Ok(stored)
    }

    /// 库里有就用库里的，没有才抓
    pub async fn ensure_targets(&self, source: Source, version: &str) -> Result<usize, ApiError> {
        self.check_version(version)?;
        let db = self.db.lock().await;
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM meta_targets WHERE source = ?1 AND version = ?2",
            params![source.slug(), version],
            |r| r.get(0),
        )?;
        drop(db);
        if n > 0 {
            return Ok(n as usize);
        }
        self.refresh_targets(source, version).await
    }

    pub async fn list_targets(&self, source: Source, version: &str) -> Result<Value, ApiError> {
        self.ensure_targets(source, version).await?;
        let db = self.db.lock().await;
        let mut stmt = db.prepare(
            "SELECT target, COUNT(subtarget) FROM meta_targets WHERE source = ?1 AND version = ?2 GROUP BY target ORDER BY target",
        )?;
        let out: Vec<Value> = stmt
            .query_map(params![source.slug(), version], |r| {
                Ok(json!({ "target": r.get::<_, String>(0)?, "subtarget_count": r.get::<_, i64>(1)? }))
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(json!({ "source": source.slug(), "version": version, "targets": out }))
    }

    pub async fn list_subtargets(&self, source: Source, version: &str, target: &str) -> Result<Value, ApiError> {
        self.check_component("target", target)?;
        self.ensure_targets(source, version).await?;
        let db = self.db.lock().await;
        let mut stmt = db.prepare(
            "SELECT subtarget, arch_packages, profile_count, fetched_at FROM meta_targets
             WHERE source = ?1 AND version = ?2 AND target = ?3 ORDER BY subtarget",
        )?;
        let out: Vec<Value> = stmt
            .query_map(params![source.slug(), version, target], |r| {
                Ok(json!({
                    "subtarget": r.get::<_, String>(0)?,
                    "arch_packages": r.get::<_, Option<String>>(1)?,
                    "profile_count": r.get::<_, Option<i64>>(2)?,
                    "fetched_at": r.get::<_, i64>(3)?,
                }))
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(json!({ "source": source.slug(), "version": version, "target": target, "subtargets": out }))
    }

    // ---------------- 机型（profiles.json） ----------------

    /// 确保某 subtarget 的机型数据在库里；返回条数。
    pub async fn ensure_profiles(
        &self,
        source: Source,
        version: &str,
        target: &str,
        subtarget: &str,
    ) -> Result<Value, ApiError> {
        self.check_version(version)?;
        self.check_component("target", target)?;
        self.check_component("subtarget", subtarget)?;
        // 先确认这个 scope 真的在这个版本下（targets 有缓存，不费网络）。
        // 不拦的话，一个乱填的 subtarget 也会进状态表，把 coverage 的分子算得比分母还大。
        self.ensure_targets(source, version).await?;
        if !self.scope_known(source, &self.db, version, target, subtarget).await {
            return Err(ApiError::not_found(
                Code::UnknownCoordinate,
                format!("{version} 下没有 {target}/{subtarget}，请重新选择 target / subtarget"),
            ));
        }

        let key = format!("profiles:{target}/{subtarget}");
        let (have, stale, marked_empty) = {
            let db = self.db.lock().await;
            let n: i64 = db.query_row(
                "SELECT COUNT(*) FROM meta_devices WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4",
                params![source.slug(), version, target, subtarget],
                |r| r.get(0),
            )?;
            let status = self.raw_status(source, &db, version, &key)?;
            let fetched_at = status
                .as_ref()
                .and_then(|v| v.get("fetched_at"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let stale = self.is_stale(version, fetched_at);
            let marked_empty = status
                .as_ref()
                .and_then(|v| v.get("empty"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            (n, stale, marked_empty)
        };
        if have > 0 && !stale {
            return Ok(json!({ "count": have, "cached": true }));
        }
        if marked_empty && !stale {
            return Ok(json!({ "count": 0, "cached": true, "empty": true, "note": EMPTY_SUBTARGET_NOTE }));
        }

        let src = match self.fetch_profiles(source, version, target, subtarget).await {
            Ok(s) => s,
            // 官方对这些 subtarget 根本不发布 profiles.json（目录在、里面没机型，
            // 比如 malta/*、lantiq/ase）。不当成“已处理”的话：厂商列表的 complete 永远为 false，
            // 而且每次查这类子目标都会重新去碰一次官方 404。
            Err(e) if e.code() == Code::UpstreamNotFound.as_str() => {
                self.set_status(source, version, &key, json!({ "fetched_at": now_ts(), "count": 0, "empty": true }))
                    .await?;
                return Ok(json!({
                    "count": 0, "cached": false, "empty": true, "note": EMPTY_SUBTARGET_NOTE
                }));
            }
            Err(e) => return Err(e),
        };
        let count = self.store_profiles(source, version, target, subtarget, &src).await?;
        Ok(json!({ "count": count, "cached": false, "arch_packages": src.arch_packages }))
    }

    async fn fetch_profiles(
        &self,
        source: Source,
        version: &str,
        target: &str,
        subtarget: &str,
    ) -> Result<ProfilesFile, ApiError> {
        let path = format!("{}/targets/{target}/{subtarget}/profiles.json", targets_root(version));
        let src: ProfilesFile = self.http_for(source).json(&path).await?;
        Ok(src)
    }

    async fn store_profiles(
        &self,
        source: Source,
        version: &str,
        target: &str,
        subtarget: &str,
        src: &ProfilesFile,
    ) -> Result<usize, ApiError> {
        let ts = now_ts();
        let rows = flatten(src, ts);
        let arch = src.arch_packages.clone();

        let db = self.db.lock().await;
        db.execute(
            "DELETE FROM meta_devices WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4",
            params![source.slug(), version, target, subtarget],
        )?;
        {
            let mut ins = db.prepare(
                "INSERT INTO meta_devices(source,version,target,subtarget,profile_key,model,vendor,
                    supported_devices,images,device_packages,default_packages,image_prefix,arch_packages,
                    file_size_limits,source_version_number,source_version_code,search_blob,fetched_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            )?;
            for r in &rows {
                ins.execute(params![
                    source.slug(),
                    version,
                    target,
                    subtarget,
                    r.profile_key,
                    r.model,
                    r.vendor,
                    r.supported_devices,
                    r.images,
                    r.device_packages,
                    r.default_packages,
                    r.image_prefix,
                    r.arch_packages,
                    r.file_size_limits,
                    r.source_version_number,
                    r.source_version_code,
                    r.search_blob,
                    ts
                ])?;
            }
        }
        db.execute(
            "UPDATE meta_targets SET arch_packages=?1, profile_count=?2, fetched_at=?3
             WHERE source=?4 AND version=?5 AND target=?6 AND subtarget=?7",
            params![arch, rows.len() as i64, ts, source.slug(), version, target, subtarget],
        )?;
        drop(db);

        self.set_status(source, version, &format!("profiles:{target}/{subtarget}"), json!({ "fetched_at": ts, "count": rows.len() }))
            .await?;
        tracing::info!(source = source.slug(), version, target, subtarget, devices = rows.len(), "机型数据已入库");
        Ok(rows.len())
    }

    /// 后台补齐某版本全部 subtarget 的机型数据（"按厂商选机型"入口需要跨 target 的厂商列表）。
    /// 单个 subtarget 失败不中断整体，失败清单一起返回。
    pub async fn prefetch_profiles(&self, source: Source, version: &str) -> Result<Value, ApiError> {
        self.ensure_targets(source, version).await?;
        let scopes: Vec<(String, String)> = {
            let db = self.db.lock().await;
            let mut stmt = db.prepare("SELECT target, subtarget FROM meta_targets WHERE source=?1 AND version=?2 ORDER BY target, subtarget")?;
            let out: Vec<(String, String)> = stmt
                .query_map(params![source.slug(), version], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .filter_map(Result::ok)
                .collect();
            drop(stmt);
            out
        };

        let mut done = 0usize;
        let mut empty: Vec<String> = Vec::new();
        let mut failed: Vec<Value> = Vec::new();
        for chunk in scopes.chunks(FETCH_CONCURRENCY) {
            // 走 ensure_profiles 而不是 fetch+store：同一个子目标重复预取时直接吃缓存，
            // 否则每次预取都是 90 个 profiles.json 重下一遍，对官方站和我们自己都没好处。
            let futs = chunk.iter().map(|(t, s)| {
                let (t, s) = (t.clone(), s.clone());
                async move {
                    let r = self.ensure_profiles(source, version, &t, &s).await;
                    (t, s, r)
                }
            });
            for (t, s, r) in futures::future::join_all(futs).await {
                match r {
                    Ok(v) if v.get("empty").and_then(Value::as_bool).unwrap_or(false) => empty.push(format!("{t}/{s}")),
                    Ok(_) => done += 1,
                    Err(e) => failed.push(json!({ "target": t, "subtarget": s, "error": e.message() })),
                }
            }
        }
        self.set_status(
            source,
            version,
            "prefetch",
            json!({ "fetched_at": now_ts(), "done": done, "empty": empty.len(), "failed": failed.len() }),
        )
        .await?;
        Ok(json!({ "source": source.slug(), "version": version, "done": done, "empty": empty, "failed": failed }))
    }

    // ---------------- 机型查询 ----------------

    pub async fn list_vendors(&self, source: Source, version: &str) -> Result<Value, ApiError> {
        self.check_version(version)?;
        let db = self.db.lock().await;
        let mut stmt = db.prepare(
            "SELECT vendor, COUNT(*) FROM meta_devices WHERE source=?1 AND version=?2 AND vendor <> '' GROUP BY vendor ORDER BY vendor",
        )?;
        let vendors: Vec<Value> = stmt
            .query_map(params![source.slug(), version], |r| {
                Ok(json!({ "vendor": r.get::<_, String>(0)?, "device_count": r.get::<_, i64>(1)? }))
            })?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);

        let (cached, total) = coverage(source, &db, version)?;
        Ok(json!({
            "source": source.slug(),
            "version": version,
            "vendors": vendors,
            "count": vendors.len(),
            // 厂商列表只覆盖"已抓过机型数据"的子目标。不说清这点，用户会以为厂商就这么几个。
            "coverage": { "subtargets_with_profiles": cached, "subtargets_total": total, "complete": cached >= total },
            "hint": if cached < total { Some("厂商列表仅覆盖已加载机型数据的子目标，可调 POST /api/prefetch 补齐") } else { None }
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn search_devices(
        &self,
        source: Source,
        version: &str,
        target: Option<&str>,
        subtarget: Option<&str>,
        vendor: Option<&str>,
        q: Option<&str>,
        limit: i64,
    ) -> Result<Value, ApiError> {
        self.check_version(version)?;
        if let Some(t) = target {
            self.check_component("target", t)?;
        }
        if let Some(s) = subtarget {
            self.check_component("subtarget", s)?;
        }

        // 指定了 target+subtarget 才能确保数据在库里；跨 target 搜索只能查已缓存的部分
        let ensured = match (target, subtarget) {
            (Some(t), Some(s)) => Some(self.ensure_profiles(source, version, t, s).await?),
            _ => None,
        };

        // 上限放到 1000：一个 subtarget 下最多几百个机型，前端选机型时希望一次拿全，
        // 而不是“还有 300 条你没看到”——真超了会把 total/has_more 说清。
        let limit = limit.clamp(1, 1000);
        let like = q.map(|s| format!("%{}%", s.trim().to_lowercase()));
        let vnd = vendor.map(|s| s.to_lowercase());

        let db = self.db.lock().await;
        // source 永远是第一个条件：漏掉它就是跨源搜索（两个源的同名机型混在一份列表里）
        let mut where_sql = String::from(" WHERE source=?1 AND version=?2");
        let mut args: Vec<String> = vec![source.slug().to_string(), version.to_string()];
        // 绑定顺序必须与拼出来的 ? 顺序一致，所以筛选条件与参数一起加
        if let Some(t) = target {
            where_sql.push_str(" AND target=?");
            args.push(t.to_string());
        }
        if let Some(s) = subtarget {
            where_sql.push_str(" AND subtarget=?");
            args.push(s.to_string());
        }
        if let Some(v) = &vnd {
            where_sql.push_str(" AND lower(vendor)=?");
            args.push(v.clone());
        }
        if let Some(l) = &like {
            where_sql.push_str(" AND search_blob LIKE ?");
            args.push(l.clone());
        }

        // total 单独数：不这样前端只能看到“本次返了几条”，不知道是不是被 limit 截了
        let count_args: Vec<&dyn rusqlite::ToSql> = args.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let total: i64 = db
            .query_row(
                &format!("SELECT COUNT(*) FROM meta_devices{where_sql}"),
                rusqlite::params_from_iter(count_args),
                |r| r.get(0),
            )
            .unwrap_or(0);

        let sql = format!(
            "SELECT target,subtarget,profile_key,model,vendor,arch_packages FROM meta_devices{where_sql}
             ORDER BY profile_key LIMIT ?"
        );

        let mut stmt = db.prepare(&sql)?;
        let mut param_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        param_refs.push(&limit);
        let items: Vec<Value> = stmt
            .query_map(rusqlite::params_from_iter(param_refs), |r| {
                Ok(json!({
                    "target": r.get::<_, String>(0)?,
                    "subtarget": r.get::<_, String>(1)?,
                    "profile_key": r.get::<_, String>(2)?,
                    "model": r.get::<_, String>(3)?,
                    "vendor": r.get::<_, String>(4)?,
                    "arch_packages": r.get::<_, String>(5)?,
                }))
            })?
            .filter_map(Result::ok)
            .collect();
        let items_len = items.len();
        drop(stmt);

        let (cached, scopes_total) = coverage(source, &db, version)?;
        Ok(json!({
            "source": source.slug(),
            "version": version,
            "devices": items,
            "returned": items_len,
            "total": total,
            "limit": limit,
            "has_more": total > items_len as i64,
            "scope_ensured": ensured.is_some(),
            "coverage": { "subtargets_with_profiles": cached, "subtargets_total": scopes_total },
        }))
    }

    /// 单机型完整信息（出厂包分组、images、arch、file_size_limits）
    pub async fn device_detail(
        &self,
        source: Source,
        version: &str,
        target: &str,
        subtarget: &str,
        profile: &str,
    ) -> Result<Value, ApiError> {
        self.check_component("profile", profile)?;
        self.ensure_profiles(source, version, target, subtarget).await?;

        let db = self.db.lock().await;
        let row: Option<DeviceDetailRaw> = db
            .query_row(
                "SELECT model,vendor,supported_devices,images,device_packages,default_packages,
                        image_prefix,arch_packages,file_size_limits,source_version_number,fetched_at
                 FROM meta_devices WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4 AND profile_key=?5",
                params![source.slug(), version, target, subtarget, profile],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                    ))
                },
            )
            .optional()?;

        let Some((model, vendor, aliases, images, device_pkgs, default_pkgs, prefix, arch, fsl, src_ver, fetched)) = row
        else {
            return Err(ApiError::not_found(
                Code::UnknownCoordinate,
                format!("该版本该子目标下没有机型 {profile}（可能官方改名或 snapshots 已移除）"),
            ));
        };

        let default_list: Vec<String> = serde_json::from_str(&default_pkgs).unwrap_or_default();
        let device_list: Vec<String> = serde_json::from_str(&device_pkgs).unwrap_or_default();
        // 出厂包 = 镜像默认 + 机型专属（去重，标注来源，前端灰显用）
        let factory: Vec<Value> = default_list
            .iter()
            .chain(device_list.iter().filter(|p| !default_list.contains(p)))
            .map(|p| {
                let source = if default_list.contains(p) { "image_default" } else { "device" };
                json!({ "name": p, "source": source })
            })
            .collect();
        let images_val: Vec<Value> = serde_json::from_str(&images).unwrap_or_default();
        let aliases_val: Vec<String> = serde_json::from_str(&aliases).unwrap_or_default();
        let fsl_val: Value = serde_json::from_str(&fsl).unwrap_or(json!({}));

        Ok(json!({
            "source": source.slug(),
            "version": version,
            "target": target,
            "subtarget": subtarget,
            "profile_key": profile,
            "model": model,
            "vendor": vendor,
            "supported_devices": aliases_val,
            "image_prefix": prefix,
            "arch_packages": arch,
            "file_size_limits": fsl_val,
            "images": images_val,
            "factory_packages": factory,
            "factory_package_count": factory.len(),
            "default_packages": default_list,
            "device_packages": device_list,
            "source_version_number": src_ver,
            "profiles_fetched_at": fetched,
            // 出问题时先看这两个字段：机型列表混了两个源，
            // image_prefix 会出现 immortalwrt-… 与 openwrt-… 并存
            "distro_source": source.slug(),
            "download_base": self.base(source),
        }))
    }

    // ---------------- 包索引 ----------------

    /// 发现该源某 arch 下有哪些 feed（不写死 base/packages/luci/…，官方加了新 feed 也能看见）。
    /// 实测两边列表同名（base/packages/luci/routing/telephony，OpenWrt 25.12 多一个 video），
    /// 所以这段逻辑对两个源都一样用，但**必须按各自的站发现**：第三方镜像站常裁 feed。
    pub async fn discover_feeds(&self, source: Source, version: &str, arch: &str) -> Result<Vec<String>, ApiError> {
        self.check_component("arch", arch)?;
        let http = self.http_for(source);
        let path = format!("{}/packages/{arch}/", targets_root(version));
        let html = http.text(&path).await?;
        let mut feeds = dirindex::dir_names(&html);
        feeds.sort();
        feeds.dedup();
        if feeds.is_empty() {
            return Err(ApiError::upstream(
                Code::UpstreamParse,
                format!("{} 的 {arch} 下没发现任何 feed，该源仓库结构可能变了", source.label()),
                Some(json!({ "url": http.url(&path), "source": source.slug() })),
            ));
        }
        Ok(feeds)
    }

    /// 确保 (source, version, arch) 的包索引已入库；已建且不过期就直接返回。
    /// 索引必须按源分开：同名包在两边版本不同（实测 wpad-openssl 在 ImmortalWrt 是
    /// 2.10-r1、在 OpenWrt 24.10.8 是 2.11-r1），混在一起搜索与告警都会指错地方。
    pub async fn ensure_pkg_index(
        &self,
        source: Source,
        version: &str,
        arch: &str,
        force: bool,
    ) -> Result<Value, ApiError> {
        self.check_version(version)?;
        let key = format!("pkgindex:{arch}");
        let existing = {
            let db = self.db.lock().await;
            let st = self.raw_status(source, &db, version, &key)?;
            let fetched_at = st.as_ref().and_then(|v| v.get("fetched_at")).and_then(Value::as_i64).unwrap_or(0);
            let count: i64 = db.query_row(
                "SELECT COUNT(*) FROM meta_packages WHERE source=?1 AND version=?2 AND arch=?3",
                params![source.slug(), version, arch],
                |r| r.get(0),
            )?;
            (!force && count > 0 && !self.is_stale(version, fetched_at)).then(|| json!({ "count": count, "cached": true }))
        };
        if let Some(v) = existing {
            return Ok(v);
        }

        let feeds = self.discover_feeds(source, version, arch).await?;
        let mut results = Vec::new();
        for chunk in feeds.chunks(FETCH_CONCURRENCY) {
            let futs = chunk.iter().map(|f| {
                let http = self.http_for(source);
                let version = version.to_string();
                let arch = arch.to_string();
                let f = f.clone();
                async move {
                    let dir = format!("{}/packages/{arch}/{f}/", targets_root(&version));
                    // 先试 ipk 索引，404 再试 apk 索引 —— 不用从版本号猜包格式
                    if let Ok(body) = http.text(&format!("{dir}{}", pkgindex::IPK_INDEX_FILE)).await {
                        return (f, Ok::<_, ApiError>((pkgindex::parse_manifest(&body), "ipk")));
                    }
                    match http.bytes(&format!("{dir}{}", pkgindex::APK_INDEX_FILE)).await {
                        Ok(b) => match pkgindex::parse_index_json(&b) {
                            Ok(rows) => (f, Ok((rows, "apk"))),
                            Err(e) => {
                                // 先把错误造好再把 feed 名放进元组，否则 f 先被移动走了
                                let err = ApiError::upstream(
                                    Code::UpstreamParse,
                                    e,
                                    Some(json!({ "feed": f.clone(), "arch": arch })),
                                );
                                (f, Err(err))
                            }
                        },
                        Err(e) => (f, Err(e.into())),
                    }
                }
            });
            results.extend(futures::future::join_all(futs).await);
        }

        let mut per_feed: Vec<Value> = Vec::new();
        let mut failed: Vec<Value> = Vec::new();
        let mut all: Vec<(String, String, String, String)> = Vec::new(); // feed,name,version,format
        for (feed, res) in results {
            match res {
                Ok((rows, fmt)) => {
                    for (n, v) in rows {
                        all.push((feed.clone(), n, v, fmt.to_string()));
                    }
                }
                Err(e) => failed.push(json!({ "feed": feed, "error": e.message() })),
            }
        }
        if all.is_empty() {
            return Err(ApiError::upstream(
                Code::UpstreamNotFound,
                format!("{arch} 的所有 feed 都没取到包索引"),
                Some(json!({ "failed": failed })),
            ));
        }

        let ts = now_ts();
        let total = all.len();
        {
            let db = self.db.lock().await;
            db.execute(
                "DELETE FROM meta_packages WHERE source=?1 AND version=?2 AND arch=?3",
                params![source.slug(), version, arch],
            )?;
            let mut ins = db.prepare(
                "INSERT OR REPLACE INTO meta_packages(source,version,arch,feed,name,version_str) VALUES(?1,?2,?3,?4,?5,?6)",
            )?;
            for (feed, n, v, _fmt) in &all {
                ins.execute(params![source.slug(), version, arch, feed, n, v])?;
            }
        }
        per_feed.push(json!({ "packages": total, "feeds": feeds.len() }));
        self.set_status(source, version, &key, json!({ "fetched_at": ts, "count": total, "feeds": feeds, "failed": failed.len() }))
            .await?;
        tracing::info!(source = source.slug(), version, arch, packages = total, feeds = feeds.len(), "包索引已入库");

        Ok(json!({
            "source": source.slug(), "version": version, "arch": arch, "count": total, "feeds": feeds, "indexed_at": ts,
            "failed_feeds": failed, "summary": per_feed, "cached": false
        }))
    }

    pub async fn arch_for(&self, source: Source, version: &str, target: &str, subtarget: &str) -> Result<String, ApiError> {
        self.ensure_profiles(source, version, target, subtarget).await?;
        let db = self.db.lock().await;
        let arch: Option<String> = db
            .query_row(
                "SELECT arch_packages FROM meta_targets WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4",
                params![source.slug(), version, target, subtarget],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        drop(db);
        arch.filter(|a| !a.is_empty()).ok_or_else(|| {
            ApiError::not_found(
                Code::UnknownCoordinate,
                format!("{} 的 {version} {target}/{subtarget} 没有 arch 信息，请刷新 target 列表", source.label()),
            )
        })
    }

    /// 可选包搜索。`exclude` 传出厂包，避免同一个包既能"加"又已经在固件里。
    pub async fn search_packages(
        &self,
        source: Source,
        version: &str,
        arch: &str,
        q: &str,
        limit: i64,
        exclude: &[String],
    ) -> Result<Value, ApiError> {
        let limit = limit.clamp(1, 50);
        let needle = q.trim().to_lowercase();
        if needle.is_empty() {
            return Err(ApiError::bad("q 不能为空；包候选集有上万个名字，不支持空查询列全表"));
        }
        let like = format!("%{needle}%");
        let prefix = format!("{needle}%");

        let db = self.db.lock().await;
        let mut stmt = db.prepare(
            "SELECT name, version_str, feed FROM meta_packages
             WHERE source=?1 AND version=?2 AND arch=?3 AND lower(name) LIKE ?4
             ORDER BY (lower(name) LIKE ?5) DESC, length(name), name
             LIMIT ?6",
        )?;
        let rows: Vec<(String, String, String)> = stmt
            .query_map(params![source.slug(), version, arch, like, prefix, limit], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        let total: i64 = db.query_row(
            "SELECT COUNT(*) FROM meta_packages WHERE source=?1 AND version=?2 AND arch=?3 AND lower(name) LIKE ?4",
            params![source.slug(), version, arch, like],
            |r| r.get(0),
        )?;

        let items: Vec<Value> = rows
            .into_iter()
            .filter(|(n, _, _)| !exclude.iter().any(|e| e == n))
            .map(|(n, v, feed)| json!({ "name": n, "version": v, "feed": feed }))
            .collect();
        Ok(json!({ "source": source.slug(), "version": version, "arch": arch, "query": q, "packages": items, "matched_total": total }))
    }

    /// 该 (target, subtarget) 是否在这个版本的 targets 列表里
    async fn scope_known(&self, source: Source, db: &Db, version: &str, target: &str, subtarget: &str) -> bool {
        let db = db.lock().await;
        db.query_row(
            "SELECT COUNT(*) FROM meta_targets WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4",
            params![source.slug(), version, target, subtarget],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    }

    /// 该机型是否已在库里（**不**触发抓取，给 apply 复查用）
    pub async fn device_exists(&self, source: Source, version: &str, target: &str, subtarget: &str, profile: &str) -> bool {
        let db = self.db.lock().await;
        db.query_row(
            "SELECT COUNT(*) FROM meta_devices WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4 AND profile_key=?5",
            params![source.slug(), version, target, subtarget, profile],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    }

    /// 该子目标的出厂包（镜像默认部分）。
    /// 出厂包按 subtarget 一致，所以取该子目标任意一行的 default_packages 即可，不必全表扫。
    /// 某机型的官方 `images[]` 原始 JSON（产物对齐与下载列表的数据源）。
    /// 返回 `"[]"` 表示库里没有这个机型；调用方应先 `device_exists` 拦住。
    pub async fn device_images_json(
        &self,
        source: Source,
        version: &str,
        target: &str,
        subtarget: &str,
        profile: &str,
    ) -> Result<String, ApiError> {
        self.ensure_profiles(source, version, target, subtarget).await?;
        let db = self.db.lock().await;
        let raw: Option<String> = db
            .query_row(
                "SELECT images FROM meta_devices WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4 AND profile_key=?5",
                params![source.slug(), version, target, subtarget, profile],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.unwrap_or_else(|| "[]".into()))
    }

    /// 该源该子目标的出厂包。**两边差别很大**（实测 24.10 ath79/generic：
    /// ImmortalWrt 38 个含 luci，OpenWrt 29 个不含 luci）—— 所以必须按源取，
    /// 拿错源的出厂包会让告警把「固件里其实没有 LuCI」判成正常。
    pub async fn factory_packages(&self, source: Source, version: &str, target: &str, subtarget: &str) -> Vec<String> {
        let db = self.db.lock().await;
        let raw: Option<String> = db
            .query_row(
                "SELECT default_packages FROM meta_devices WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4 LIMIT 1",
                params![source.slug(), version, target, subtarget],
                |r| r.get(0),
            )
            .ok();
        raw.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default()
    }

    /// 某包在该 (source, version, arch) 是否存在（配方 apply / 构建提交都要用）。
    /// `None` = 该源该 arch 还没建索引（调用方给「未校验」而不是「包不存在」）。
    pub async fn packages_exist(
        &self,
        source: Source,
        version: &str,
        arch: &str,
        names: &[String],
    ) -> Result<Option<Vec<String>>, ApiError> {
        if names.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let db = self.db.lock().await;
        let indexed: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM meta_packages WHERE source=?1 AND version=?2 AND arch=?3",
                params![source.slug(), version, arch],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if indexed == 0 {
            return Ok(None); // 没索引 → 无法判断，让调用方给"未校验"警告
        }
        let mut missing = Vec::new();
        for n in names {
            let hit: Option<String> = db
                .query_row(
                    "SELECT name FROM meta_packages WHERE source=?1 AND version=?2 AND arch=?3 AND name=?4",
                    params![source.slug(), version, arch, n],
                    |r| r.get(0),
                )
                .optional()?;
            if hit.is_none() {
                missing.push(n.clone());
            }
        }
        Ok(Some(missing))
    }

    // ---------------- 状态 / 过期 ----------------

    fn is_stale(&self, version: &str, fetched_at: i64) -> bool {
        if version != "snapshots" {
            return false; // 正式版内容不变
        }
        let ttl_secs = self.runtime.cfg().snapshots_ttl_hours.max(1) * 3600;
        fetched_at == 0 || now_ts() - fetched_at > ttl_secs
    }

    fn raw_status(&self, source: Source, db: &rusqlite::Connection, version: &str, kind: &str) -> Result<Option<Value>, ApiError> {
        let raw: Option<String> = db
            .query_row(
                "SELECT data FROM meta_status WHERE source=?1 AND version=?2 AND kind=?3",
                params![source.slug(), version, kind],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    async fn set_status(&self, source: Source, version: &str, kind: &str, data: Value) -> Result<(), ApiError> {
        let db = self.db.lock().await;
        db.execute(
            "INSERT INTO meta_status(source,version,kind,data,updated_at) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(source,version,kind) DO UPDATE SET data=excluded.data, updated_at=excluded.updated_at",
            params![source.slug(), version, kind, data.to_string(), now_ts()],
        )?;
        Ok(())
    }

    pub async fn meta_status(&self, source: Source, version: &str) -> Result<Value, ApiError> {
        self.check_version(version)?;
        let db = self.db.lock().await;
        let mut stmt = db.prepare("SELECT kind,data,updated_at FROM meta_status WHERE source=?1 AND version=?2 ORDER BY kind")?;
        let rows: Vec<Value> = stmt
            .query_map(params![source.slug(), version], |r| {
                let raw: String = r.get(1)?;
                Ok(json!({ "kind": r.get::<_, String>(0)?, "data": serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null), "updated_at": r.get::<_, i64>(2)? }))
            })?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        let (cached, total) = coverage(source, &db, version)?;
        Ok(json!({
            "source": source.slug(),
            "version": version,
            "download_base": self.base(source),
            "entries": rows,
            "coverage": { "subtargets_with_profiles": cached, "subtargets_total": total }
        }))
    }
}

/// 该源已缓存机型数据的子目标数 / 该源该版本子目标总数。
/// 两边都必须限定同一个源，否则 OpenWrt 页会拿 ImmortalWrt 的 94 个子目标当分母。
fn coverage(source: Source, db: &rusqlite::Connection, version: &str) -> Result<(i64, i64), ApiError> {
    let total: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM meta_targets WHERE source=?1 AND version=?2",
            params![source.slug(), version],
            |r| r.get(0),
        )
        .unwrap_or(0);
    // 只数“targets 列表里真存在的”子目标：不然状态表里多出一条乱填的 scope，
    // 就会出现 coverage 91/90 这种颜面扫地的数字。
    let cached: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM meta_targets mt
             WHERE mt.source=?1 AND mt.version=?2 AND (
                 EXISTS (SELECT 1 FROM meta_devices d
                          WHERE d.source=mt.source AND d.version=mt.version AND d.target=mt.target AND d.subtarget=mt.subtarget)
                 OR EXISTS (SELECT 1 FROM meta_status s
                             WHERE s.source=mt.source AND s.version=mt.version
                               AND s.kind='profiles:' || mt.target || '/' || mt.subtarget
                               AND json_extract(s.data,'$.empty') = 1)
             )",
            params![source.slug(), version],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Ok((cached, total))
}

/// 官方没有 profiles.json 的子目标（无机型镜像）的统一说明
const EMPTY_SUBTARGET_NOTE: &str = "官方未发布该子目标的 profiles.json，通常这个 subtarget 没有机型镜像";

/// `snapshots` 与 `releases/<v>` 的路径前缀（`build::index_fresh` 也要用：拼漏了就是 404）
pub(crate) fn targets_root(version: &str) -> String {
    if version == "snapshots" {
        "snapshots".to_string()
    } else {
        format!("releases/{version}")
    }
}

/// targets 列表的相对路径
fn targets_path(version: &str) -> String {
    format!("{}/targets/", targets_root(version))
}

pub type MetaRef = Arc<MetaService>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_helpers_match_official_layout() {
        assert_eq!(targets_root("snapshots"), "snapshots");
        assert_eq!(targets_root("24.10.7"), "releases/24.10.7");
        assert_eq!(targets_path("snapshots"), "snapshots/targets/");
        assert_eq!(targets_path("24.10.7"), "releases/24.10.7/targets/");
    }
}
