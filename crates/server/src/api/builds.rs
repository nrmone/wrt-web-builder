//! 构建相关接口。
//!
//! | 接口 | 用途 |
//! |---|---|
//! | `POST /api/builds` | 提交 spec → 校验 → 入队（口令只在内存里留给流水线用一次，**不入库**） |
//! | `GET /api/builds` | 构建列表（含排队名次、产物是否已清理） |
//! | `GET /api/builds/clear-preview` | 「清除历史」的预览（只读，告诉你将删掉什么） |
//! | `POST /api/builds/clear` | 执行「清除历史」：删掉某一源的记录 + 产物 + （可选）工具链缓存 |
//! | `GET /api/builds/{id}` | 单条详情：spec（脱敏）、产物、告警、错误 |
//! | `GET /api/builds/{id}/events` | SSE 日志流（见 `api/build_events.rs`） |
//! | `GET /api/builds/{id}/artifacts/{name}` | 下载产物 |
//!
//! 安全边界：所有响应里都不会出现 PPPoE 口令、root 明文口令 ——
//! 库里存的那份 `spec_json` 本来就是脱敏后的（`BuildSpec::sanitized_for_recipe`），
//! 接口只是把它原样吐出来，所以"忘了打码"这件事在结构上就不成立。

use rusqlite::params;
use salvo::http::ResBody;
use salvo::prelude::*;
use serde_json::{json, Value};

use crate::api::meta::need_source;
use crate::app::{app, body_json, fail, ok_created, ok_json};
use crate::build::events::build_status;
use crate::build::{artifact, queue, retention};
use crate::config::Source;
use crate::db::Db;
use crate::error::{ApiError, Code};
use crate::settings::make_runner;
use crate::spec::{BuildSpec, SecretFlags};

/// `/api/builds` 路由（`{id}/events` 也在这里，实现放在 `super::build_events`）。
///
/// **两条 `clear*` 必须注册在 `{id}` 之前**：salvo 按注册顺序逐个试子路由，
/// `{id}` 会先把 `clear` / `clear-preview` 当成构建 id 吃掉，
/// 于是请求变成"查一条叫 clear 的构建"→ 404 `build_not_found`，
/// 而不是真正打到清除接口上。
pub fn router() -> Router {
    Router::with_path("builds")
        .post(create)
        .get(list)
        .push(Router::with_path("clear-preview").get(clear_preview))
        .push(Router::with_path("clear").post(clear))
        .push(Router::with_path("{id}").get(detail))
        .push(Router::with_path("{id}/events").get(super::build_events::handle))
        .push(Router::with_path("{id}/artifacts/{name}").get(download))
}

// ─────────────────────────── POST /api/builds ───────────────────────────

#[handler]
async fn create(req: &mut Request, res: &mut Response) {
    let body = match body_json(req).await {
        Ok(Some(b)) => b,
        Ok(None) => return fail(res, &ApiError::bad("请求体不能为空：直接放构建配置（version/target/subtarget/profile_key/…）")),
        Err(e) => return fail(res, &e),
    };
    // 这条构建属于哪个源：**必须写在 body 顶层**，且不在 spec 的字段里。
    // 为什么不塞进 spec：spec 描述的是"构出来长什么样"，源是"从哪拿工具链与包"；
    // 混进去的话所有老配方/老草稿都没有这个字段，解析直接失败，
    // 而且 spec 的校验（spec.check()）也得跟着多一条与表单无关的规则。
    let source = match body_source(&body) {
        Ok(s) => s,
        Err(e) => return fail(res, &e),
    };
    // 兼容两种写法：直接放 spec，或者 {"spec": {...}}（跟 /api/recipes 的形状对齐）
    let spec_value = body.get("spec").filter(|v| v.is_object()).cloned().unwrap_or(body);
    let mut spec: BuildSpec = match serde_json::from_value(spec_value) {
        Ok(s) => s,
        Err(e) => return fail(res, &ApiError::bad(format!("构建配置格式不对：{e}"))),
    };
    match create_build(&app().db, source, &mut spec).await {
        Ok(v) => ok_created(res, &v),
        Err(e) => fail(res, &e),
    }
}

/// 校验 → 落库（脱敏 spec）→ 完整 spec 进内存口令表 → 唤醒 worker。
///
/// 校验顺序是"便宜的先跑"：本地正则 → 机型是否存在 → 官方包索引（要联网/建索引，最贵）。
async fn create_build(db: &Db, source: Source, spec: &mut BuildSpec) -> Result<Value, ApiError> {
    let a = app();
    let check = spec.check();
    if !check.errors.is_empty() {
        return Err(ApiError::bad_with(
            Code::InvalidRequest,
            "构建配置有问题，改完再提交",
            json!({ "errors": problems(&check.errors), "warnings": problems(&check.warnings) }),
        ));
    }
    if !a.meta.device_exists(source, &spec.version, &spec.target, &spec.subtarget, &spec.profile_key).await {
        return Err(ApiError::not_found(
            Code::UnknownCoordinate,
            format!(
                "{} 的官方元数据里没有 {}/{}/{} 这个机型，先在页面里刷新该版本的机型列表",
                source.label(),
                spec.version,
                spec.target,
                spec.subtarget
            ),
        ));
    }
    // 官方包名校验：查得到索引时才查；查不到的名字不硬拦，因为第三方仓库里可能有同名包
    let mut warnings: Vec<Value> = check.warnings.iter().map(problem_json).collect();
    warnings.extend(package_name_warnings(&app(), source, spec).await);

    let (sanitized, flags) = spec.sanitized_for_recipe();
    let spec_json = serde_json::to_string(&sanitized).map_err(|e| ApiError::internal(format!("序列化构建配置失败：{e}")))?;
    let id = new_build_id();
    queue::insert_queued(
        db,
        &queue::NewBuild {
            id: id.clone(),
            // 入库即定死：这条构建属于哪个源，之后改 env 也不会把它换到另一个站
            source: source.slug().to_string(),
            spec_json,
            version: spec.version.clone(),
            target: spec.target.clone(),
            subtarget: spec.subtarget.clone(),
            profile_key: spec.profile_key.clone(),
            // 只存哈希占位：真正的 crypt 哈希在构建机上算（见 pipeline 的"配置注入"阶段）
            root_pw_hash: None,
            secret_flags: serde_json::to_string(&flags).unwrap_or_else(|_| "{}".into()),
        },
    )
    .await?;

    // 口令只进内存，构建跑完即删。重启会丢 → 那条构建以 secrets_lost 失败，不会静默做出没密码的固件
    a.secrets.put(&id, spec.clone());
    a.wake.wake();

    let pos = queue::queue_position(db, &id).await?;
    tracing::info!(build = %id, source = source.slug(), profile = %spec.profile_key, version = %spec.version, "构建已入队");
    Ok(json!({
        "id": id,
        "source": source.slug(),
        "status": "queued",
        "queue_pos": pos,
        "created_at": crate::db::now_ts(),
        "secret_flags": flags,
        "warnings": warnings,
        "log_url": format!("/api/builds/{id}/events"),
    }))
}

/// 可选包名 vs 该源的官方包索引。
///
/// **必须按源比**：有些包只在 ImmortalWrt 有（`default-settings-chn`、
/// `luci-app-attendedsysupgrade`、`wpad-openssl`），OpenWrt 索引里根本没有。
/// 拿错索引的结果是把 ImmortalWrt 的合法包名报成"官方索引里没有"，
/// 或者反过来让 OpenWrt 上真不存在的名字悄悄过关。
async fn package_name_warnings(a: &crate::app::App, source: Source, spec: &BuildSpec) -> Vec<Value> {
    if spec.packages.is_empty() {
        return Vec::new();
    }
    // 「-dnsmasq」这种是**减包**写法（ImageBuilder 的语法，设置页的提示也让用户这样填）。
    // 不先滤掉的后果：每按提示减一次包都会收到「官方索引里找不到 -dnsmasq」这种假告警。
    let adds: Vec<String> = spec.packages.iter().filter(|p| !p.starts_with('-')).cloned().collect();
    if adds.is_empty() {
        return Vec::new();
    }
    let arch = match a.meta.arch_for(source, &spec.version, &spec.target, &spec.subtarget).await {
        Ok(v) => v,
        // 没有 arch 就没法查索引，别把提交卡住
        Err(_) => return vec![json!({"code":"package_index_unavailable","message":"这个组合还没有包索引，可选包名未校验（构建时若包名不对，make image 会失败）"})],
    };
    // 机型专属 / kmods 两类索引顺带确保（实测两个请求合计 <1 s）。
    // 不做的后果：默认清单里那 14（ImmortalWrt）/ 12（OpenWrt）个 `kmod-*` 会被这条告警
    // 报成「官方包索引里找不到」，而它们其实装得上 —— 用户看到一片假红。
    // 抓失败也不拦提交：`packages_exist` 自然退化成只按 feed 判。
    let _ = a.meta.ensure_target_packages(source, &spec.version, &spec.target, &spec.subtarget, false).await;
    let _ = a.meta.ensure_kmods_index(source, &spec.version, &spec.target, &spec.subtarget, false).await;
    match a.meta.packages_exist(source, &spec.version, &arch, &spec.target, &spec.subtarget, &adds).await {
        // None = 这个 (version, arch) 还没建索引 → 没法判断，只提示"未校验"
        Ok(None) => vec![json!({"code":"package_index_unavailable","message":format!("版本 {} 的 {arch} 包索引还没建，可选包名未校验（不建索引也能构建，只是包名写错要等到 make image 才知道）", spec.version)})],
        Ok(Some(missing)) if missing.is_empty() => Vec::new(),
        Ok(Some(missing)) => vec![json!({
            // 只警告不拦：官方索引里没有的名字，很可能来自用户自己的第三方仓库
            "code": "packages_not_in_official_index",
            "names": missing,
            "message": format!(
                "{} 的官方包索引（feed {arch} + {}/{} 的机型专属仓库与内核模块仓库）里找不到：{}。如果它们来自你的第三方仓库就没问题，否则 make image 会失败；换个源试试（有些包只在其中一个源有）",
                source.label(), spec.target, spec.subtarget, missing.join("、")
            ),
        })],
        Err(_) => vec![json!({"code":"package_index_unavailable","message":"包索引查询失败，可选包名未校验（构建时若包名不对，make image 会失败）"})],
    }
}

/// POST body 里的 `source`（必填，值必须是 `immortalwrt` | `openwrt`）。
///
/// 放在 body 而不是查询串：与 `/api/recipes` 读 `body.name` 的写法一致，
/// 也让"提交的源"与"入库的源"是同一个字段 —— 用查询串的话会出现
/// URL 写 openwrt、body 里 spec 是 immortalwrt 的坐标这种自相矛盾的请求。
fn body_source(body: &Value) -> Result<Source, ApiError> {
    let raw = match body.get("source") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            return Err(ApiError::bad(format!(
                "构建必须带 source（可选：{}）；它决定从哪个下载源取工具链与包",
                Source::slugs_joined()
            )))
        }
    };
    Source::parse_strict(&raw).ok_or_else(|| {
        ApiError::bad_with(
            Code::InvalidRequest,
            format!("source 只能是 {}，收到的是「{raw}」", Source::slugs_joined()),
            json!({ "source": raw, "allowed": ["immortalwrt", "openwrt"] }),
        )
    })
}

/// 构建 id：日期在前，人工翻目录时按时间排序直观；后缀 6 位防同秒撞车。
fn new_build_id() -> String {
    let now = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let rand = uuid::Uuid::new_v4().simple().to_string();
    format!("b{now}-{}", &rand[..6])
}

fn problems(items: &[crate::spec::Problem]) -> Vec<Value> {
    items.iter().map(problem_json).collect()
}

fn problem_json(p: &crate::spec::Problem) -> Value {
    json!({ "field": p.field, "code": p.code, "message": p.message })
}

// ─────────────────────────── GET /api/builds ───────────────────────────

#[handler]
async fn list(req: &Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return fail(res, &e),
    };
    let limit = crate::app::query(req, "limit").and_then(|v| v.parse::<i64>().ok()).unwrap_or(30).clamp(1, 200);
    match list_builds(&app().db, source, limit).await {
        Ok(v) => ok_json(res, &v),
        Err(e) => fail(res, &e),
    }
}

// ─────────────────── GET /api/builds/clear-preview ───────────────────

/// 「清除历史」的预览。**只读**，一个字节都不删。
///
/// 前端在打开确认框前调它，把"会删掉多少条记录、多少产物、多少工具链缓存"
/// 摆在用户面前 —— 这个操作不可逆，先看清楚再点确认。
#[handler]
async fn clear_preview(req: &Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return fail(res, &e),
    };
    let a = app();
    let cfg = a.runtime.cfg();
    let runner = make_runner(&cfg);
    match retention::clear_preview(&cfg, &a.db, runner.as_ref(), source).await {
        Ok(v) => ok_json(res, &v),
        Err(e) => fail(res, &e),
    }
}

// ─────────────────────── POST /api/builds/clear ───────────────────────

/// 执行「清除历史」：删掉**这一个源**的构建记录、本地产物、构建机残留目录，
/// 以及（`?ib=1` 时）该源的工具链缓存。另一源的东西一个都不碰。
///
/// 为什么没有"删除单条构建"接口：单条删除要回答"它的产物文件删不删"
/// "日志留着算不算"，每个问题都得再配一个开关；而用户真正的诉求是
/// "这一页的历史我不要了"。整页清除只有一个边界（源），好解释也好测。
#[handler]
async fn clear(req: &mut Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return fail(res, &e),
    };
    // 是否连工具链缓存一起清。**默认不清**：删了下次构建要重新下载工具链
    // （约 120 MB，慢线可能几十分钟），这个代价得由用户显式点头。
    let ib = crate::app::query(req, "ib").map(|v| v == "1" || v == "true").unwrap_or(false);
    let a = app();
    let cfg = a.runtime.cfg();
    let runner = make_runner(&cfg);
    match retention::clear_source(&cfg, &a.db, runner.as_ref(), source, ib).await {
        Ok(v) => ok_json(res, &v),
        Err(e) => fail(res, &e),
    }
}

/// 某一页的历史列表：**只列这个源的构建**，别的源的历史在另一页。
/// `queue` 是全队的（串行队列本身是全局的），跨源提示靠 `queue.running.source`。
async fn list_builds(db: &Db, source: Source, limit: i64) -> Result<Value, ApiError> {
    // 注意：rusqlite 的 Statement/连接守卫**不能跨 await 存活**（不是 Send），
    // 所以列表先在一个块里读完，出了块再调 queue::status()。
    let items = {
        let g = db.lock().await;
        let mut stmt = g
        .prepare(
            "SELECT b.id, b.status, b.stage, b.version, b.target, b.subtarget, b.profile_key,
                    b.created_at, b.started_at, b.finished_at, b.err_code, b.err_text, b.queue_pos,
                    CASE WHEN b.status='queued' THEN
                      (SELECT COUNT(*)+1 FROM builds q WHERE q.status='queued'
                         AND (q.queue_pos < b.queue_pos OR (q.queue_pos = b.queue_pos AND q.created_at < b.created_at)))
                    END,
                    b.artifacts_kept,
                    (SELECT COUNT(*) FROM artifacts a WHERE a.build_id=b.id AND a.present=1),
                    b.summary
             FROM builds b WHERE b.source=?1 ORDER BY b.created_at DESC LIMIT ?2",
    )
    .map_err(|e| ApiError::internal(format!("读取构建列表失败：{e}")))?;
        let rows = stmt
        .query_map(params![source.slug(), limit], |r| {
            let summary: String = r.get(16)?;
            let s: Value = serde_json::from_str(&summary).unwrap_or_else(|_| json!({}));
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "source": source.slug(),
                "status": r.get::<_, String>(1)?,
                "stage": r.get::<_, String>(2)?,
                "version": r.get::<_, String>(3)?,
                "target": r.get::<_, String>(4)?,
                "subtarget": r.get::<_, String>(5)?,
                "profile_key": r.get::<_, String>(6)?,
                "created_at": r.get::<_, i64>(7)?,
                "started_at": r.get::<_, Option<i64>>(8)?,
                "finished_at": r.get::<_, Option<i64>>(9)?,
                "err_code": r.get::<_, Option<String>>(10)?,
                "err_text": r.get::<_, Option<String>>(11)?,
                "queue_pos": r.get::<_, i64>(12)?,
                "queue_position": r.get::<_, Option<i64>>(13)?,
                "artifacts_kept": r.get::<_, i64>(14)? != 0,
                "artifact_count": r.get::<_, i64>(15)?,
                "duration_secs": s.get("duration_secs"),
                "first_boot_install": s.get("first_boot_install").cloned().unwrap_or(json!(false)),
                "warning_codes": s.get("warnings").cloned().unwrap_or(json!([])),
            }))
        })
        .map_err(|e| ApiError::internal(format!("读取构建列表失败：{e}")))?;
        rows.map(|x| x.map_err(|e| ApiError::internal(format!("读取构建列表失败：{e}")))).collect::<Result<Vec<_>, _>>()?
    };
    let q = queue::status(db).await?;
    Ok(json!({ "source": source.slug(), "count": items.len(), "builds": items, "queue": q }))
}

// ─────────────────────────── GET /api/builds/{id} ───────────────────────────

#[handler]
async fn detail(req: &Request, res: &mut Response) {
    let Some(id) = req.param::<&str>("id").map(|v| v.to_string()) else {
        return fail(res, &ApiError::bad("缺少构建 id"));
    };
    match build_detail(&app().db, &id).await {
        Ok(Some(v)) => ok_json(res, &v),
        Ok(None) => fail(res, &ApiError::not_found(Code::BuildNotFound, format!("没有 id 为 {id} 的构建"))),
        Err(e) => fail(res, &e),
    }
}

/// (spec_json, stage, started_at, finished_at, queue_pos, created_at, err_code, err_text,
///  root_pw_hash, summary, artifacts_kept) —— 太长，起个名字免得 clippy 一路报警
/// 末尾多出来的 `String` 是这条构建的源（`immortalwrt` | `openwrt`）。
type DetailRow = (String, String, Option<i64>, Option<i64>, i64, i64, Option<String>, Option<String>, Option<String>, String, i64, String, String);

async fn build_detail(db: &Db, id: &str) -> Result<Option<Value>, ApiError> {
    let Some(status) = build_status(db, id).await? else { return Ok(None) };
    let artifacts = artifact::list(db, id).await?;
    let g = db.lock().await;
    // (spec_json, stage, started_at, finished_at, queue_pos, created_at, err_code, err_text,
    //  root_pw_hash, summary, artifacts_kept)
    let row: DetailRow = g
        .query_row(
            "SELECT spec_json, stage, started_at, finished_at, queue_pos, created_at, err_code, err_text, root_pw_hash, summary, artifacts_kept, secret_flags, source
             FROM builds WHERE id=?1",
            params![id],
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
                    r.get::<_, Option<String>>(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                ))
            },
        )
        .map_err(|e| ApiError::internal(format!("读取构建详情失败：{e}")))?;
    drop(g);
    let (spec_json, stage, started_at, finished_at, queue_pos, created_at, err_code, err_text, root_pw_hash, summary, artifacts_kept, flags_json, source) = row;

    let spec: BuildSpec = serde_json::from_str(&spec_json).unwrap_or_default();
    // 口令填没填过只能问当初记下的那列：库里那份 spec 的三类口令是空串
    let flags: SecretFlags = serde_json::from_str(&flags_json).unwrap_or_default();
    let pos = queue::queue_position(db, id).await?;
    let events = events_count(db, id).await?;
    let s: Value = serde_json::from_str(&summary).unwrap_or_else(|_| json!({}));

    Ok(Some(json!({
        "id": id,
        "source": source,
        "status": status,
        "stage": stage,
        "version": spec.version,
        "target": spec.target,
        "subtarget": spec.subtarget,
        "profile_key": spec.profile_key,
        "created_at": created_at,
        "started_at": started_at,
        "finished_at": finished_at,
        "queue_pos": queue_pos,
        "queue_position": pos,
        "err_code": err_code,
        "err_text": err_text,
        "spec": spec,
        "secret_flags": flags,
        "root_pw_hash_set": root_pw_hash.is_some(),
        "artifacts": artifacts,
        "artifacts_kept": artifacts_kept != 0,
        "event_count": events,
        "summary": s,
        "log_url": format!("/api/builds/{id}/events"),
    })))
}

async fn events_count(db: &Db, id: &str) -> Result<u64, ApiError> {
    crate::build::events::count(db, id).await
}

// ─────────────────────────── GET /api/builds/{id}/artifacts/{name} ───────────────────────────

#[handler]
async fn download(req: &Request, res: &mut Response) {
    let Some(id) = req.param::<&str>("id").map(|v| v.to_string()) else {
        return fail(res, &ApiError::bad("缺少构建 id"));
    };
    let Some(name) = req.param::<&str>("name").map(|v| v.to_string()) else {
        return fail(res, &ApiError::bad("缺少产物名"));
    };
    let f = match serve_artifact(&app().runtime.cfg(), &app().db, &id, &name).await {
        Ok(f) => f,
        Err(e) => return fail(res, &e),
    };
    use salvo::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
    use salvo::http::HeaderValue;
    let len = f.bytes.len();
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    res.headers_mut().insert(CONTENT_DISPOSITION, HeaderValue::from_str(&format!("attachment; filename=\"{}\"", f.name)).unwrap_or_else(|_| HeaderValue::from_static("attachment")));
    // 下载完直接 sha256sum -c 就能对；前端也省一次本地计算
    res.headers_mut().insert("X-Sha256", HeaderValue::from_str(&f.sha256).unwrap_or_else(|_| HeaderValue::from_static("")));
    res.headers_mut().insert("X-Artifact-Size", HeaderValue::from_str(&len.to_string()).unwrap_or_else(|_| HeaderValue::from_static("0")));
    tracing::info!(build = %id, artifact = %f.name, size = len, "产物已下发");
    res.body(ResBody::Once(bytes::Bytes::from(f.bytes)));
}

/// 产物文件（读好了字节，交给 handler 挂头）。
/// 把"查库 + 读文件"和"挂响应头"分开，前者就能在单测里直接调，不用起 HTTP。
#[derive(Debug)]
pub struct ArtifactFile {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub name: String,
}

/// 取一个产物文件。四种结果要分得很清，前端的提示才不会有歧义：
/// 404 构建/产物不存在、409 产物未产出（构建失败或对不上官方清单）、
/// 410/409 产物已按保留策略清理、200 正常。
async fn serve_artifact(cfg: &crate::config::Config, db: &Db, id: &str, name: &str) -> Result<ArtifactFile, ApiError> {
    if artifact::base_name_safe(name).is_none() {
        return Err(ApiError::bad(format!("产物名不合法：{name}")));
    }
    let row: Option<(i64, String, i64, String, String)> = {
        let g = db.lock().await;
        g.query_row(
            "SELECT a.present, a.sha256, b.artifacts_kept, a.origin, a.note FROM artifacts a JOIN builds b ON b.id=a.build_id WHERE a.build_id=?1 AND a.name=?2",
            params![id, name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()
    };
    let Some((present, sha, kept, origin, note)) = row else {
        let exists = build_status(db, id).await?.is_some();
        return Err(if exists {
            ApiError::not_found(Code::BuildNotFound, format!("构建 {id} 的产物清单里没有 {name}"))
        } else {
            ApiError::not_found(Code::BuildNotFound, format!("没有 id 为 {id} 的构建"))
        });
    };
    if present == 0 {
        // 两种"没有"要分开说：IB 没做出来（我们去抓官方原件也没抓到）和用户自己没构建成功，
        // 用户下一步该做的事完全不同（前者重试/查网络，后者看构建日志）
        let why = if note == "compressed_variant" {
            // 官方清单的未压缩名，实际落盘的是同名 .gz（armsr ext4 虚拟盘实测）：
            // 文件在，只是名字不同 —— 指用户去下配对的压缩名那条
            format!("{name}：官方清单里的这个未压缩名没有直接落盘，IB 实际保存的是 {name}.gz —— 产物列表里找这一条下载")
        } else if origin == "official" {
            format!("{name} 是 ImageBuilder 不产出的官方原件，本次抓取失败，不能下载（原因见构建日志「产物/回传」阶段）")
        } else {
            format!("{name} 没有产出，不能下载（构建可能失败，或该文件对不上官方清单）")
        };
        return Err(ApiError::conflict(Code::InvalidRequest, why, None));
    }
    let path = artifact::local_path(cfg, id, name);
    if !path.exists() {
        if kept == 0 {
            return Err(ApiError::conflict(
                Code::InvalidRequest,
                format!("{name} 的产物文件已按保留策略清理（记录与日志还在），需要的话请重新构建"),
                None,
            ));
        }
        return Err(ApiError::conflict(
            Code::InvalidRequest,
            format!("{name} 记录里写着已产出，但本地文件不见了（{}）；请重新构建", path.display()),
            None,
        ));
    }
    let bytes = tokio::fs::read(&path).await.map_err(|e| ApiError::internal(format!("读取产物失败 {}：{e}", path.display())))?;
    Ok(ArtifactFile { bytes, sha256: sha, name: name.to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_id_sorts_by_time_and_is_unique() {
        let a = new_build_id();
        let b = new_build_id();
        assert!(a.starts_with('b'), "{a}");
        assert_ne!(a, b);
        assert!(a.len() > 15, "{a}");
        // 目录名安全：只有字母数字和 -
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{a}");
    }

    #[tokio::test]
    async fn download_rejects_traversal_and_unknown_rows() {
        let db = crate::db::open_memory().unwrap();
        let cfg = crate::config::Config::from_env();
        // 名字里带 ../ 必须当场拒掉，不能拼路径
        let e = serve_artifact(&cfg, &db, "b1", "..%2f..%2fetc%2fpasswd").await.unwrap_err();
        assert_eq!(e.status(), salvo::http::StatusCode::BAD_REQUEST, "{e}");
        // 构建不存在 → build_not_found
        let e = serve_artifact(&cfg, &db, "b1", "x.bin").await.unwrap_err();
        assert_eq!(e.code(), "build_not_found");
        let e = serve_artifact(&cfg, &db, "b1", "../../etc/passwd").await.unwrap_err();
        assert_eq!(e.status(), salvo::http::StatusCode::BAD_REQUEST, "带 ../ 的名字必须当场拒");
    }
}
