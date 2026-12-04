//! 构建配方：把一次构建的配置命名存下来，以后一键套回表单。
//!
//! 存取都在这一层（`Db` 作为参数传入，因此集成测试可以不启 HTTP 直接调）。
//! 三条硬规则：
//! 1. 存之前必过 [`BuildSpec::sanitized_for_recipe`] —— 配方库里不允许出现任何密码；
//! 2. apply 必须逐项校验"当初存的坐标今天还在不在"（内部需求记录 01 §5.3 的五种失效情形），
//!    不能让用户套用一条半年前的配方、按构建键才发现机型已经没了；
//! 3. **配方按源隔离**：列表与创建都带 source，唯一约束是 `(source, name)`。
//!    两边版本号相同（24.10.7 都有），不分源的话 ImmortalWrt 页存的「路由器」
//!    会直接挡掉 OpenWrt 页存同名配方（409），或者更糟 —— 在 OpenWrt 页套用一条
//!    ImmortalWrt 的配方，坐标看起来都在，构建时才因为包缺失失败。
//!    跨源复制由前端做：读过来 → 换个 source 再存一份（同名在另一源是合法的）。

use rusqlite::{params, OptionalExtension};
use salvo::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};

use crate::app::{app, body_json, ok_created, ok_json, route};
use crate::db::{now_ts, Db};
use crate::config::Source;
use crate::error::{ApiError, Code};
use crate::meta::dirindex::release_tuple;
use crate::meta::MetaService;
use crate::spec::{BuildSpec, SecretFlags};

/// 一条配方的对外表示。注意 `spec` 是**已经脱敏**的那份。
#[derive(Debug, Clone, Serialize)]
pub struct Recipe {
    pub id: String,
    /// 这条配方属于哪个源（`immortalwrt` | `openwrt`）。
    /// 随响应一起出去：前端在两页之间切来切去，只靠"我是哪个页面"推不出这条是谁的。
    pub source: String,
    pub name: String,
    pub note: String,
    pub version: String,
    pub target: String,
    pub subtarget: String,
    pub profile_key: String,
    pub spec: Value,
    pub secret_flags: Value,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: Option<i64>,
}

/// 路由片段（挂在 `/api` 下）
pub fn router() -> Router {
    Router::with_path("recipes")
        .get(list)
        .post(create)
        .push(Router::with_path("{id}").get(get_one).put(update).delete(remove))
        .push(Router::with_path("{id}/apply").post(apply))
}

// ---------------- handler ----------------

#[handler]
async fn list(req: &mut Request, res: &mut Response) {
    let source = match super::meta::need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    route(res, list_recipes(&app().db, source).await);
}

#[handler]
async fn create(req: &mut Request, res: &mut Response) {
    let body = match body_json(req).await {
        Ok(Some(b)) => b,
        Ok(None) => return crate::app::fail(res, &ApiError::bad("请求体不能为空，需要 {name, spec, note?}")),
        Err(e) => return crate::app::fail(res, &e),
    };
    // source 走 body（与 name/note/spec 同一层），不走查询串：这个接口所有输入都在 body 里，
    // 拆成两处会出现「查询串说 openwrt、spec 是 immortalwrt 的坐标」这种自相矛盾的请求
    let source = match body.get("source").and_then(Value::as_str).map(str::trim) {
        Some(s) if !s.is_empty() => match Source::parse_strict(s) {
            Some(so) => so,
            None => {
                return crate::app::fail(
                    res,
                    &ApiError::bad_with(
                        Code::InvalidRequest,
                        format!("source 只能是 {}，收到的是「{s}」", Source::slugs_joined()),
                        json!({ "source": s, "allowed": ["immortalwrt", "openwrt"] }),
                    ),
                )
            }
        },
        _ => return crate::app::fail(res, &ApiError::bad(format!("配方必须带 source（可选：{}）", Source::slugs_joined()))),
    };
    let name = match body.get("name").and_then(Value::as_str) {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => return crate::app::fail(res, &ApiError::bad("配方必须有名字")),
    };
    let note = body.get("note").and_then(Value::as_str).unwrap_or("").to_string();
    let overwrite = matches!(
        body.get("overwrite").and_then(Value::as_bool).or_else(|| body.get("overwrite").and_then(|v| v.as_str()).map(|s| s == "1" || s == "true")),
        Some(true)
    );
    let spec = match spec_from_value(body.get("spec")) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    match create_recipe(&app().db, source, &name, &note, &spec, overwrite).await {
        Ok(r) => ok_created(res, &r),
        Err(e) => crate::app::fail(res, &e),
    }
}

#[handler]
async fn get_one(req: &mut Request, res: &mut Response) {
    let id = match req.param::<String>("id") {
        Some(v) => v,
        None => return crate::app::fail(res, &ApiError::bad("缺少配方 id")),
    };
    match get_recipe(&app().db, &id).await {
        Ok(r) => ok_json(res, &r),
        Err(e) => crate::app::fail(res, &e),
    }
}

#[handler]
async fn update(req: &mut Request, res: &mut Response) {
    let id = match req.param::<String>("id") {
        Some(v) => v,
        None => return crate::app::fail(res, &ApiError::bad("缺少配方 id")),
    };
    let body = match body_json(req).await {
        Ok(Some(b)) => b,
        Ok(None) => return crate::app::fail(res, &ApiError::bad("请求体不能为空")),
        Err(e) => return crate::app::fail(res, &e),
    };
    let name = body.get("name").and_then(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let note = body.get("note").and_then(Value::as_str).map(|s| s.to_string());
    let spec = match body.get("spec") {
        Some(v) if !v.is_null() => match spec_from_value(Some(v)) {
            Ok(s) => Some(s),
            Err(e) => return crate::app::fail(res, &e),
        },
        _ => None,
    };
    match update_recipe(&app().db, &id, name.as_deref(), note.as_deref(), spec.as_ref()).await {
        Ok(r) => ok_json(res, &r),
        Err(e) => crate::app::fail(res, &e),
    }
}

#[handler]
async fn remove(req: &mut Request, res: &mut Response) {
    let id = match req.param::<String>("id") {
        Some(v) => v,
        None => return crate::app::fail(res, &ApiError::bad("缺少配方 id")),
    };
    match delete_recipe(&app().db, &id).await {
        Ok(()) => ok_json(res, &json!({ "deleted": id })),
        Err(e) => crate::app::fail(res, &e),
    }
}

#[handler]
async fn apply(req: &mut Request, res: &mut Response) {
    let id = match req.param::<String>("id") {
        Some(v) => v,
        None => return crate::app::fail(res, &ApiError::bad("缺少配方 id")),
    };
    route(res, apply_recipe(&app().meta, &app().db, &id).await);
}

// ---------------- 逻辑（不依赖 HTTP，测试直接调） ----------------

fn spec_from_value(v: Option<&Value>) -> Result<BuildSpec, ApiError> {
    let v = v.ok_or_else(|| ApiError::bad("请求里必须有 spec 字段"))?;
    let spec: BuildSpec = serde_json::from_value(v.clone())
        .map_err(|e| ApiError::bad(format!("spec 结构与后端不一致：{e}")))?;
    Ok(spec)
}

/// 某一页的配方列表：**只列这个源的**。
/// 不滤源的话，OpenWrt 页会看到一堆 ImmortalWrt 的配方，套上去坐标全"存在"
/// （两源版本号相同），直到构建阶段才发现包缺失。
pub async fn list_recipes(db: &Db, source: Source) -> Result<Value, ApiError> {
    let sql = format!("{SELECT_SQL} WHERE source = ?1 ORDER BY last_used_at IS NULL, last_used_at DESC, updated_at DESC");
    let db = db.lock().await;
    let mut stmt = db.prepare(&sql)?;
    let items: Vec<Recipe> = stmt
        .query_map(params![source.slug()], row_to_recipe)?
        .filter_map(Result::ok)
        .collect();
    drop(stmt);
    Ok(json!({ "source": source.slug(), "recipes": items, "count": items.len() }))
}

pub async fn get_recipe(db: &Db, id: &str) -> Result<Recipe, ApiError> {
    let db = db.lock().await;
    db.query_row(&format!("{SELECT_SQL} WHERE id = ?1"), params![id], row_to_recipe)
        .optional()?
        .ok_or_else(|| ApiError::not_found(Code::RecipeNotFound, format!("没有 id 为 {id} 的配方")))
}

/// 存配方。**同名只在同一个源内算冲突**（`UNIQUE(source,name)`），
/// 重名默认报 409（让前端弹"是否覆盖"），`overwrite=true` 才更新。
pub async fn create_recipe(
    db: &Db,
    source: Source,
    name: &str,
    note: &str,
    spec: &BuildSpec,
    overwrite: bool,
) -> Result<Recipe, ApiError> {
    let check = spec.check();
    if !check.is_valid() {
        return Err(ApiError::bad_with(
            Code::InvalidRequest,
            "这份配置本身有错，先修掉再存配方",
            json!({ "errors": check.errors }),
        ));
    }
    let (clean, flags) = spec.sanitized_for_recipe();
    let ts = now_ts();
    let spec_json = serde_json::to_string(&clean).map_err(|e| ApiError::internal(e.to_string()))?;
    let flags_json = serde_json::to_string(&flags).map_err(|e| ApiError::internal(e.to_string()))?;

    // 先拿到 Arc，写完释放锁再回读——锁不能跟到 await 后面去
    let db_arc: Db = db.clone();
    let written_id = {
        let guard = db_arc.lock().await;
        let existing: Option<String> = guard
            .query_row(
                "SELECT id FROM recipes WHERE source = ?1 AND name = ?2",
                params![source.slug(), name],
                |r| r.get(0),
            )
            .optional()?;

        match existing {
            Some(old_id) => {
                if !overwrite {
                    return Err(ApiError::conflict(
                        Code::RecipeNameConflict,
                        format!(
                            "{} 这边已存在同名配方「{name}」；确认覆盖请带 overwrite=true（另一个源的同名配方不算冲突）",
                            source.label()
                        ),
                        Some(json!({ "existing_id": old_id, "source": source.slug() })),
                    ));
                }
                guard.execute(
                    "UPDATE recipes SET note=?1, spec_json=?2, version=?3, target=?4, subtarget=?5, profile_key=?6,
                            secret_flags=?7, updated_at=?8 WHERE id=?9",
                    params![note, spec_json, clean.version, clean.target, clean.subtarget, clean.profile_key, flags_json, ts, old_id],
                )?;
                old_id
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                guard.execute(
                    "INSERT INTO recipes(id,source,name,note,spec_json,version,target,subtarget,profile_key,secret_flags,created_at,updated_at)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                    params![id, source.slug(), name, note, spec_json, clean.version, clean.target, clean.subtarget, clean.profile_key, flags_json, ts, ts],
                )?;
                id
            }
        }
    };
    get_recipe(&db_arc, &written_id).await
}

pub async fn update_recipe(
    db: &Db,
    id: &str,
    name: Option<&str>,
    note: Option<&str>,
    spec: Option<&BuildSpec>,
) -> Result<Recipe, ApiError> {
    // 改名要在**同源的范围内**查重：库里那条的源由 id 决定，不能由请求改
    let row_source = {
        let db = db.lock().await;
        db.query_row("SELECT source FROM recipes WHERE id = ?1", params![id], |r| r.get::<_, String>(0))
            .optional()?
            .ok_or_else(|| ApiError::not_found(Code::RecipeNotFound, format!("没有 id 为 {id} 的配方")))?
    };
    if let Some(n) = name {
        let clash: Option<String> = {
            let db = db.lock().await;
            db.query_row(
                "SELECT id FROM recipes WHERE source=?1 AND name=?2 AND id<>?3",
                params![&row_source, n, id],
                |r| r.get(0),
            )
            .optional()?
        };
        if let Some(other) = clash {
            return Err(ApiError::conflict(
                Code::RecipeNameConflict,
                format!("这一源已有另一条同名配方「{}」；确认覆盖请改存而不是改名", n),
                Some(json!({ "existing_id": other, "source": row_source })),
            ));
        }
    }

    let ts = now_ts();
    let mut sets: Vec<String> = vec!["updated_at=?".to_string()];
    let mut args: Vec<String> = Vec::new();
    if let Some(n) = name {
        sets.push("name=?".into());
        args.push(n.to_string());
    }
    if let Some(n) = note {
        sets.push("note=?".into());
        args.push(n.to_string());
    }
    if let Some(s) = spec {
        let (clean, flags) = s.sanitized_for_recipe();
        sets.extend(
            ["spec_json=?", "version=?", "target=?", "subtarget=?", "profile_key=?", "secret_flags=?"]
                .iter()
                .map(|s| s.to_string()),
        );
        args.push(serde_json::to_string(&clean).unwrap());
        args.push(clean.version.clone());
        args.push(clean.target.clone());
        args.push(clean.subtarget.clone());
        args.push(clean.profile_key.clone());
        args.push(serde_json::to_string(&flags).unwrap());
    }
    let sql = format!("UPDATE recipes SET {} WHERE id=?", sets.join(","));
    {
        let db = db.lock().await;
        // 绑定顺序必须与 SET 子句一致：updated_at → 各字段 → WHERE id
        let mut bind: Vec<String> = vec![ts.to_string()];
        bind.extend(args);
        bind.push(id.to_string());
        let refs: Vec<&dyn rusqlite::ToSql> = bind.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let hits = db.execute(&sql, rusqlite::params_from_iter(refs))?;
        if hits == 0 {
            return Err(ApiError::not_found(Code::RecipeNotFound, format!("没有 id 为 {id} 的配方")));
        }
    }
    get_recipe(db, id).await
}

pub async fn delete_recipe(db: &Db, id: &str) -> Result<(), ApiError> {
    let hits = {
        let db = db.lock().await;
        db.execute("DELETE FROM recipes WHERE id = ?1", params![id])?
    };
    if hits == 0 {
        return Err(ApiError::not_found(Code::RecipeNotFound, format!("没有 id 为 {id} 的配方")));
    }
    Ok(())
}

/// 套用配方：把存下来的 spec 对齐到"今天的官方元数据"，并逐项说明哪些已经不成立了。
/// 套用配方：把存下来的 spec 对齐到"今天的官方元数据"，并逐项说明哪些已经不成立了。
///
/// 校验一律用**这条配方自己的源**（`recipe.source`），不是"当前页面在看哪个源"：
/// 从另一页误点套用时报出来的缺失项才是真的缺（否则 ImmortalWrt 的配方
/// 在 OpenWrt 页上会显示"一切正常"，构建时才挂在包上）。
pub async fn apply_recipe(meta: &MetaService, db: &Db, id: &str) -> Result<Value, ApiError> {
    let recipe = get_recipe(db, id).await?;
    let source = Source::parse_strict(&recipe.source).ok_or_else(|| {
        ApiError::internal(format!("配方 {} 的 source「{}」不认识，无法校验坐标", recipe.id, recipe.source))
    })?;
    let mut spec: BuildSpec = serde_json::from_value(recipe.spec.clone())
        .map_err(|e| ApiError::internal(format!("配方 spec 解析失败：{e}")))?;

    let mut warnings: Vec<Value> = Vec::new();
    let mut missing = json!({ "scope": null, "profile": null, "packages": [] });

    // 情形①②：版本还在不在？不在就试同系列最新版
    let (resolved, upgrade_note) = resolve_version(db, source, &spec.version).await?;
    if let Some(note) = upgrade_note {
        warnings.push(json!({ "field": "version", "code": "version_upgraded", "message": note }));
    }
    spec.version = resolved.clone();

    // 情形③：target/subtarget 还在不在
    meta.ensure_targets(source, &resolved).await?;
    let scope_ok = {
        let db = db.lock().await;
        db.query_row(
            "SELECT COUNT(*) FROM meta_targets WHERE source=?1 AND version=?2 AND target=?3 AND subtarget=?4",
            params![source.slug(), resolved, spec.target, spec.subtarget],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    };
    if !scope_ok {
        missing["scope"] = json!({ "target": spec.target, "subtarget": spec.subtarget });
        warnings.push(json!({
            "field": "subtarget", "code": "scope_missing",
            "message": format!("{} 的 {resolved} 下已经没有 {}/{}，请重选机型", source.label(), spec.target, spec.subtarget)
        }));
    }

    // 情形④：机型还在不在（snapshots 每天变，改名/下架都可能）
    if scope_ok {
        let have = meta.device_exists(source, &resolved, &spec.target, &spec.subtarget, &spec.profile_key).await;
        // 库里没有不一定是“没了”，也可能这个子目标的 profiles.json 还没抓过，先确保抓过再判
        let still = have
            || meta
                .ensure_profiles(source, &resolved, &spec.target, &spec.subtarget)
                .await
                .is_ok()
                && meta.device_exists(source, &resolved, &spec.target, &spec.subtarget, &spec.profile_key).await;
        if !still {
            missing["profile"] = json!(spec.profile_key);
            warnings.push(json!({
                "field": "profile_key", "code": "profile_missing",
                "message": format!("机型 {} 在 {} 的 {resolved} 里已经找不到了（官方可能改名或下架）", spec.profile_key, source.label())
            }));
        }
    }

    // 情形⑤：可选包还在不在（没建索引时只报"未校验"，不假装通过）
    // 「-dnsmasq」是减包写法（ImageBuilder 语法），不是要查的名字：不滤掉的话配方页会把
    // 每一条减包都标成「这些可选包已经不存在」，用户根本不敢用减包功能。
    let adds: Vec<String> = spec.packages.iter().filter(|p| !p.starts_with('-')).cloned().collect();
    if !adds.is_empty() && scope_ok {
        match meta.arch_for(source, &resolved, &spec.target, &spec.subtarget).await {
            Ok(arch) => {
                let _ = meta.ensure_pkg_index(source, &resolved, &arch, false).await;
                // 机型专属 / kmods 两类也顺带预热（<1 s）：否则配方页会把清单里那些
                // `kmod-*` 说成「已经不存在」，而它们其实装得上。
                let _ = meta.ensure_target_packages(source, &resolved, &spec.target, &spec.subtarget, false).await;
                let _ = meta.ensure_kmods_index(source, &resolved, &spec.target, &spec.subtarget, false).await;
                match meta.packages_exist(source, &resolved, &arch, &spec.target, &spec.subtarget, &adds).await? {
                    None => warnings.push(json!({
                        "field": "packages", "code": "packages_not_checked",
                        "message": format!("{arch} 的包索引还没建立，本次未能校验可选包是否存在")
                    })),
                    Some(gone) if !gone.is_empty() => {
                        missing["packages"] = json!(gone.clone());
                        warnings.push(json!({
                            "field": "packages", "code": "packages_missing",
                            "message": format!("这些可选包在 {} 的 {resolved}/{arch} 里已经不存在：{}（有些包只在另一个源有）", source.label(), gone.join(", "))
                        }));
                    }
                    Some(_) => {}
                }
            }
            Err(e) => warnings.push(json!({ "field": "packages", "code": "packages_not_checked", "message": e.message() })),
        }
    }

    // 密码：配方里本来就没有，这里只负责把"需要重新填"讲清楚
    let flags: SecretFlags = serde_json::from_value(recipe.secret_flags.clone()).unwrap_or_default();
    let mut need_fill: Vec<&str> = Vec::new();
    if flags.pppoe_password {
        need_fill.push("pppoe.password");
    }
    if flags.root_password {
        need_fill.push("root_password");
    }
    if !need_fill.is_empty() {
        warnings.push(json!({
            "field": "secrets", "code": "secrets_not_stored",
            "message": format!("配方不保存密码，请重新填写：{}", need_fill.join(", "))
        }));
    }

    let check = spec.check();
    let _ = touch_used(db, id).await;

    Ok(json!({
        "recipe_id": recipe.id,
        "source": recipe.source.clone(),
        "name": recipe.name,
        "resolved_version": resolved,
        "spec": spec,
        "missing": missing,
        "warnings": warnings,
        "spec_check": { "errors": check.errors, "warnings": check.warnings },
    }))
}

/// 版本解析：精确命中 → 同系列最新 → 都没有则报错
/// 版本解析：精确命中 → 同系列最新 → 都没有则报错。
/// **只在这一条配方所属的源里解析**：两源都有 24.10.7，但"同系列最新"可能不同
/// （一边出了 24.10.8、另一边还没出），跨源挑版本会把配方升到另一个站的版本号上。
async fn resolve_version(db: &Db, source: Source, want: &str) -> Result<(String, Option<String>), ApiError> {
    let rows: Vec<(String, Option<String>)> = {
        let db = db.lock().await;
        let mut stmt = db.prepare("SELECT version_number, series FROM meta_versions WHERE source=?1")?;
        let out: Vec<(String, Option<String>)> = stmt
            .query_map(params![source.slug()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        out
    };

    if rows.iter().any(|(v, _)| v == want) {
        return Ok((want.to_string(), None));
    }
    if want == "snapshots" {
        return Err(ApiError::not_found(
            Code::UnknownCoordinate,
            "这个源的版本列表里没有 snapshots，请先刷新版本列表",
        ));
    }
    let want_series = crate::meta::dirindex::series_of(want);
    let mut same: Vec<String> = rows
        .iter()
        .filter(|(_, s)| *s == want_series)
        .map(|(v, _)| v.clone())
        .collect();
    same.sort_by_key(|v| std::cmp::Reverse(release_tuple(v).unwrap_or((0, 0, 0))));
    match same.first() {
        Some(newest) => Ok((
            newest.clone(),
            Some(format!(
                "配方里的 {want} 已不在版本下拉里，已自动改用同系列最新的 {newest}；机型与包清单可能有变化，请复查"
            )),
        )),
        None => Err(ApiError::not_found(
            Code::UnknownCoordinate,
            format!("配方里的版本 {want}（系列 {}）已不在支持的版本列表里，请重选版本", want_series.unwrap_or_default()),
        )),
    }
}

async fn touch_used(db: &Db, id: &str) -> Result<(), ApiError> {
    let db = db.lock().await;
    db.execute("UPDATE recipes SET last_used_at=?1 WHERE id=?2", params![now_ts(), id])?;
    Ok(())
}

const SELECT_SQL: &str = "SELECT id,name,note,version,target,subtarget,profile_key,spec_json,secret_flags,created_at,updated_at,last_used_at,source FROM recipes";

fn row_to_recipe(r: &rusqlite::Row<'_>) -> rusqlite::Result<Recipe> {
    Ok(Recipe {
        id: r.get(0)?,
        name: r.get(1)?,
        source: r.get(12)?,
        note: r.get(2)?,
        version: r.get(3)?,
        target: r.get(4)?,
        subtarget: r.get(5)?,
        profile_key: r.get(6)?,
        spec: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or(Value::Null),
        secret_flags: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or(json!({})),
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        last_used_at: r.get(11)?,
    })
}
