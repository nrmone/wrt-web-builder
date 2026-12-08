//! 元数据相关接口。除 `refresh` / `prefetch` 两个显式触发抓取的动作外都是只读。
//!
//! **每个接口都必须带 `?source=immortalwrt|openwrt`**（连 `?version=` 一样是必填）。
//! 为什么不给默认值：两个站都有 24.10.7 / 25.12.2 这种同号版本，
//! "缺了就默认 ImmortalWrt" 的结果是 OpenWrt 页面看起来一切正常，
//! 但下拉里、机型列表里、包搜索结果里全是 ImmortalWrt 的数据，
//! 提交构建后才在工具链阶段 404 —— 用户完全无法从现象倒推原因。
//! 缺参数或值不认识一律 400，并在消息里列出可选值。

use salvo::prelude::*;
use serde_json::{json, Value};

use crate::app::{app, body_json, ok_created, ok_json, query, route};
use crate::config::Source;
use crate::error::{ApiError, Code};

/// `/api/**` 里属于元数据层的那部分路由。
///
/// 注意这里**不含** `/api/{**rest}` 兜底：salvo 匹配是"先匹配先赢"的深度优先，
/// 兜底一旦挂在本节点上，就会把同级后面所有 `/api/*` 节点（recipes、builds）整个吞掉
/// —— 表现是那些接口全返回"没有这个接口"。兜底由 [`super::router`] 统一挂在最末尾。
pub fn api_router() -> Router {
    Router::with_path("api")
        .push(Router::with_path("health").get(health))
        .push(Router::with_path("versions").get(list_versions))
        .push(Router::with_path("refresh").post(refresh))
        .push(Router::with_path("targets").get(list_targets))
        .push(Router::with_path("subtargets").get(list_subtargets))
        .push(Router::with_path("vendors").get(list_vendors))
        .push(Router::with_path("devices").get(search_devices))
        .push(Router::with_path("device").get(device_detail))
        .push(
            Router::with_path("packages")
                .push(Router::with_path("search").get(search_packages))
                .push(Router::with_path("index").post(index_packages))
                .push(Router::with_path("common-state").get(common_packages_state))
                // 包名中文显示（plans/feat-pkg-i18n-cn-display.md）：只读 lookup/status + 手动 update
                .push(
                    Router::with_path("i18n")
                        .push(Router::with_path("lookup").post(pkg_i18n_lookup))
                        .push(Router::with_path("status").get(pkg_i18n_status))
                        .push(Router::with_path("update").post(pkg_i18n_update)),
                ),
        )
        .push(Router::with_path("prefetch").post(prefetch_profiles))
        .push(Router::with_path("meta-status").get(meta_status))
        .push(Router::with_path("env-check").get(super::envcheck::handle))
}

#[handler]
pub(crate) async fn not_found(req: &Request, res: &mut Response) {
    let path = req.uri().path().to_string();
    crate::app::fail(
        res,
        &ApiError::not_found(Code::InvalidRequest, format!("没有这个接口：{path}")),
    );
}

#[handler]
async fn health(res: &mut Response) {
    ok_json(
        res,
        &json!({
            "ok": true,
            "service": "wrt-web-builder",
            "part": "P1-元数据层 + P2-构建引擎",
            "time": crate::db::now_ts(),
            // 部署后第一件事就是看这两行：填错 base 的话这里就会显示回落后的真实值
            // 与设置页同一个函数：两个接口对"当前生效地址/它是哪来的"必须口径一致
            "sources": super::settings::sources_json(&app().runtime.cfg()),
            "hint": "所有 /api 元数据接口都要带 ?source=",
        }),
    );
}

/// 版本下拉数据（最多 3 条：snapshots + 最新两系列的最新补丁版）
#[handler]
async fn list_versions(req: &mut Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    route(res, app().meta.stored_versions(source).await);
}

/// `POST /api/refresh?source=&scope=versions|targets&version=`
#[handler]
async fn refresh(req: &mut Request, res: &mut Response) {
    let a = app();
    let scope = query(req, "scope").unwrap_or_else(|| "versions".to_string());
    let version = query(req, "version");
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };

    if a.refreshing.swap(true, std::sync::atomic::Ordering::SeqCst) {
        crate::app::fail(
            res,
            &ApiError::conflict(Code::InvalidRequest, "已有一次刷新在跑（两个源共用一把锁），稍后再试", None),
        );
        return;
    }
    let result: Result<Value, ApiError> = async {
        match scope.as_str() {
            "versions" => {
                let list = a.meta.refresh_versions(source).await?;
                Ok(json!({ "refreshed": "versions", "source": source.slug(), "count": list.len(), "versions": list }))
            }
            "targets" => {
                let v = version.ok_or_else(|| ApiError::bad("scope=targets 需要带 version 参数"))?;
                let n = a.meta.refresh_targets(source, &v).await?;
                Ok(json!({ "refreshed": "targets", "source": source.slug(), "version": v, "subtarget_count": n }))
            }
            other => Err(ApiError::bad(format!("未知 scope：{other}（可用 versions|targets）"))),
        }
    }
    .await;
    a.refreshing.store(false, std::sync::atomic::Ordering::SeqCst);
    route(res, result);
}

#[handler]
async fn list_targets(req: &mut Request, res: &mut Response) {
    let (source, version) = match (need_source(req), need(req, "version")) {
        (Ok(s), Ok(v)) => (s, v),
        (Err(e), _) | (_, Err(e)) => return crate::app::fail(res, &e),
    };
    route(res, app().meta.list_targets(source, &version).await);
}

#[handler]
async fn list_subtargets(req: &mut Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    let version = match need(req, "version") {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    let target = match need(req, "target") {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    route(res, app().meta.list_subtargets(source, &version, &target).await);
}

/// 厂商列表（跨 target 汇总；覆盖度不足时响应里明说，不让用户以为厂商就这么几个）
#[handler]
async fn list_vendors(req: &mut Request, res: &mut Response) {
    let (source, version) = match (need_source(req), need(req, "version")) {
        (Ok(s), Ok(v)) => (s, v),
        (Err(e), _) | (_, Err(e)) => return crate::app::fail(res, &e),
    };
    route(res, app().meta.list_vendors(source, &version).await);
}

/// 机型查询：三级级联用 target+subtarget、按厂商用 vendor、关键字用 q
#[handler]
async fn search_devices(req: &mut Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    let version = match need(req, "version") {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    let limit = query(req, "limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(50);
    let r = app()
        .meta
        .search_devices(
            source,
            &version,
            query(req, "target").as_deref(),
            query(req, "subtarget").as_deref(),
            query(req, "vendor").as_deref(),
            query(req, "q").as_deref(),
            limit,
        )
        .await;
    route(res, r);
}

#[handler]
async fn device_detail(req: &mut Request, res: &mut Response) {
    let f = |k: &str| need(req, k);
    let (source, version, target, subtarget, profile) =
        match (need_source(req), f("version"), f("target"), f("subtarget"), f("profile")) {
            (Ok(so), Ok(v), Ok(t), Ok(s), Ok(p)) => (so, v, t, s, p),
            (Err(e), ..) | (_, Err(e), ..) | (_, _, Err(e), ..) | (_, _, _, Err(e), ..) | (_, _, _, _, Err(e)) => {
                return crate::app::fail(res, &e)
            }
        };
    route(res, app().meta.device_detail(source, &version, &target, &subtarget, &profile).await);
}

/// 可选包搜索：只返回"包名 + 版本"（外加 feed 便于排错；需求明确不要描述）
#[handler]
async fn search_packages(req: &mut Request, res: &mut Response) {
    let f = |k: &str| need(req, k);
    let (source, version, target, subtarget) = match (need_source(req), f("version"), f("target"), f("subtarget")) {
        (Ok(so), Ok(v), Ok(t), Ok(s)) => (so, v, t, s),
        _ => {
            return crate::app::fail(
                res,
                &ApiError::bad(format!("需要 source（{}）与 version/target/subtarget 三个参数（候选包严格绑定源、版本与架构）", Source::slugs_joined())),
            )
        }
    };
    let q = query(req, "q").unwrap_or_default();
    let limit = query(req, "limit").and_then(|s| s.parse::<i64>().ok()).unwrap_or(30);

    let meta = app().meta.clone();
    // arch 一律取官方 profiles.json 的 arch_packages，不从版本号猜
    let arch = match meta.arch_for(source, &version, &target, &subtarget).await {
        Ok(a) => a,
        Err(e) => return crate::app::fail(res, &e),
    };
    // 首次查某个 (version, arch) 会下载该 arch 的 5 个 feed 索引，可能要几十秒
    if let Err(e) = meta.ensure_pkg_index(source, &version, &arch, false).await {
        return crate::app::fail(res, &e);
    }
    // 机型专属 / kmods 两类索引顺带预热（实测两个请求合计 <1 s，见 plans/feat-common-packages.md 事实表）。
    // 失败**不报错**：kmod 搜不到只是少一类候选，而 feed 索引已经成功；
    // 把这两类的失败变成搜索接口的 4xx/5xx，用户会看到「搜索失败」而失去本来能搜的几千个包。
    let _ = meta.ensure_target_packages(source, &version, &target, &subtarget, false).await;
    let _ = meta.ensure_kmods_index(source, &version, &target, &subtarget, false).await;
    // 出厂包按源取：同名机型在两边的出厂包差别很大（24.10 ath79/generic 实测 38 vs 29 个），
    // 拿错源的清单会把「其实没装 LuCI」判成正常、把「本来就有」报成重复
    let factory = meta.factory_packages(source, &version, &target, &subtarget).await;
    route(res, meta.search_packages(source, &version, &arch, &target, &subtarget, &q, limit, &factory).await);
}

/// 预热包索引：`POST /api/packages/index?version=&arch=`（可选 `force=1`；
/// 可选 `target` + `subtarget`：两个都给了就顺带抓机型专属与 kmods 两类索引，
/// 响应里的 `scopes[]` 逐类说明结果）。不带机型坐标时保持旧行为（只抓 feed）。
#[handler]
async fn index_packages(req: &mut Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    let version = match need(req, "version") {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    let arch = match need(req, "arch") {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    let force = matches!(query(req, "force").as_deref(), Some("1") | Some("true"));
    let target = query(req, "target").unwrap_or_default();
    let subtarget = query(req, "subtarget").unwrap_or_default();
    // 只给一个不算数：这两类索引的路径就是 targets/<t>/<sub>/…，缺一半只能拼出一个 404 的 URL。
    let with_scopes = !target.is_empty() && !subtarget.is_empty();
    let meta = app().meta.clone();
    let feed_raw = match meta.ensure_pkg_index(source, &version, &arch, force).await {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    if !with_scopes {
        // 只传 arch 的旧调用方：响应**原样**是 ensure_pkg_index 的结果（含 feeds[] / failed_feeds[] /
        // indexed_at）。把它改写成 {scope,status,count} 的话，前端「部分 feed 抓取失败」那句提示
        // 就永远读不到数据了（现有走查钉过这条文案）。
        return ok_created(res, &feed_raw);
    }
    let mut scopes = vec![json!({
        "scope": "feed",
        "status": "ok",
        "count": feed_raw.get("count").and_then(Value::as_i64).unwrap_or(0),
        "cached": feed_raw.get("cached").and_then(Value::as_bool).unwrap_or(false),
    })];
    // 这两类失败只记进 scopes，不变成整个接口的错误：feed 已经建好了，
    // 报 5xx 会让前端把"索引已就绪"的提示也吞掉。
    match meta.ensure_target_packages(source, &version, &target, &subtarget, force).await {
        Ok(v) => scopes.push(json!({
            "scope": "target", "status": "ok",
            "count": v.get("count").and_then(Value::as_i64).unwrap_or(0),
            "cached": v.get("cached").and_then(Value::as_bool).unwrap_or(false),
        })),
        Err(e) => scopes.push(json!({ "scope": "target", "status": "failed", "error": e.message() })),
    }
    match meta.ensure_kmods_index(source, &version, &target, &subtarget, force).await {
        Ok(v) => scopes.push(json!({
            "scope": "kmods", "status": "ok",
            "count": v.get("count").and_then(Value::as_i64).unwrap_or(0),
            "cached": v.get("cached").and_then(Value::as_bool).unwrap_or(false),
            "kmods_dir": v.get("kmods_dir").cloned().unwrap_or(Value::Null),
        })),
        Err(e) => scopes.push(json!({ "scope": "kmods", "status": "failed", "error": e.message() })),
    }
    // 在 feed 那份结果上补 scopes：`count` 仍是 feed 的包数（老前端的提示照旧读它），
    // 三类加起来放 `total`。丢了 feeds[] / failed_feeds[] 的话，"部分 feed 抓取失败"就没法显示。
    let total: i64 = scopes.iter().filter_map(|s| s.get("count").and_then(Value::as_i64)).sum();
    let mut out = feed_raw;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("target".to_string(), json!(target));
        obj.insert("subtarget".to_string(), json!(subtarget));
        obj.insert("scopes".to_string(), Value::Array(scopes));
        obj.insert("total".to_string(), json!(total));
    }
    ok_created(res, &out);
}

/// 「可能与出厂包冲突」的经验对（决策 11）。
///
/// 注意这**不是**从索引里的 `Provides`/`Conflicts` 来的 —— ImmortalWrt 给工具的
/// `index.json` 只有「包名 → 版本」，没有依赖字段。这两对来自实测（原
/// `docs/常用包清单-ImmortalWrt官方包核实.md` §10.5，文档已删）：官方镜像默认带 `dnsmasq`，
/// 想换成 `dnsmasq-full` 必须同时减掉 `dnsmasq`，否则两个包抢 53 端口。
/// 硬编码的代价是多一处要人工维护的表；好处是不会因为上游索引少字段就整块失效。
fn conflict_counterpart(name: &str) -> Option<&'static str> {
    match name {
        "dnsmasq-full" => Some("dnsmasq"),
        "apk-openssl" => Some("apk-mbedtls"),
        _ => None,
    }
}

/// 「常用包」区每个名字在当前机型下的状态（**只读**：不改 spec、不抓取）。
///
/// 状态判定顺序（plans/feat-common-packages.md §5）：
/// `invalid` → `factory`（已在出厂包）→ 查不到时按"该看哪一类索引"分：
/// 那一类索引没就绪 → `unverified`（未校验），三类都 ok → `not_in_index` → 否则 `selectable`。
///
/// 「已填写」（这个名字已经在 spec.packages 里）**不在这里判**：spec 的当前内容以前端为准，
/// 后端再判一次会出现"两个地方各自算已选"的并发不一致。
#[handler]
async fn common_packages_state(req: &mut Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    let (version, target, subtarget) = match (need(req, "version"), need(req, "target"), need(req, "subtarget")) {
        (Ok(v), Ok(t), Ok(s)) => (v, t, s),
        (Ok(_), Ok(_), Err(e)) | (Ok(_), Err(e), _) | (Err(e), _, _) => return crate::app::fail(res, &e),
    };
    // profile 可选：给了就把该机型专属的 device_packages 也算进出厂包判据（决策 9）
    let profile = query(req, "profile").unwrap_or_default();
    let meta = app().meta.clone();
    let cfg = app().runtime.cfg();
    let raw = cfg.common_packages(source);
    // arch 取不到（targets 列表还没刷新过）时**不报错**：整块标「未校验」并说明原因。
    // 报错的后果是「常用包」区直接空掉，用户分不清"这里没配置"与"暂时判不了"。
    let (arch, arch_error) = match meta.arch_for(source, &version, &target, &subtarget).await {
        Ok(a) => (a, None),
        Err(e) => (String::new(), Some(e.message().to_string())),
    };

    // 归档一次，顺便兜住"老库里存着非法名字"的情况：保存时已校验过，
    // 这里再判一次是为了界面能明确指出是哪一行有问题，而不是整块空白。
    let (names, bad) = crate::pkglist::normalize(raw);
    let index = match meta.package_index_states(source, &version, &target, &subtarget).await {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    let factory = meta.factory_packages_for(source, &version, &target, &subtarget, &profile).await;
    // Ok(None) = 连 arch 级 feed 索引都没有 → 整块「未校验」，一个"不存在"都不能说
    let missing: Option<Vec<String>> = match meta.packages_exist(source, &version, &arch, &target, &subtarget, &names).await {
        Ok(Some(m)) => Some(m),
        Ok(None) => None,
        Err(e) => return crate::app::fail(res, &e),
    };
    let missing_set: std::collections::HashSet<&str> = missing.iter().flatten().map(|s| s.as_str()).collect();
    let scope_status = |scope: &str| -> &str {
        index.get(scope).and_then(|v| v.get("status")).and_then(Value::as_str).unwrap_or("missing")
    };

    // 中文名只用于显示：现取一份快照（本 handler 不持 db 锁，load_snapshot 自行加锁安全）。
    let i18n_tables = crate::i18n::load_snapshot(&app().db).await;
    let zh_of = |n: &str| i18n_tables.resolve(n).map(|(r, _)| json!(r.zh)).unwrap_or(Value::Null);

    let mut items: Vec<Value> = Vec::new();
    // 先列非法名字（兜底），再按归一化后的顺序列全部
    for b in &bad {
        items.push(json!({ "name": b.token, "state": "invalid", "reason": b.message(), "zh": Value::Null }));
    }
    for n in &names {
        let conflict = conflict_counterpart(n).filter(|c| factory.iter().any(|f| f == c));
        let state = if factory.iter().any(|f| f == n) {
            "factory"
        } else if missing.is_none() {
            "unverified"
        } else if !missing_set.contains(n.as_str()) {
            "selectable"
        } else {
            // 查不到时，要看"这个名字该在哪一类索引里"：
            // kmod-* 只在内核模块仓库里，autocore* 只在机型专属仓库里，其余看 feed。
            // 那一类索引没就绪就只能标「未校验」—— 直接说「不存在」是假红。
            let scope = expected_scope(n);
            if scope_status(scope) == "ok" && scope_status("feed") == "ok" {
                "not_in_index"
            } else {
                "unverified"
            }
        };
        let mut item = json!({ "name": n, "state": state, "scope": expected_scope(n), "zh": zh_of(n) });
        if let Some(c) = conflict {
            item["conflict"] = json!(c);
        }
        items.push(item);
    }
    ok_json(
        res,
        &json!({
            "source": source.slug(),
            "version": version,
            "target": target,
            "subtarget": subtarget,
            "profile": profile,
            // 生效清单（已归一化，前端只渲染，不再自己判三态）
            "list": { "value": names.join(" "), "count": names.len(), "empty": names.is_empty() },
            "index": index,
            // arch 判不出来时（targets 列表未刷新）给一句人话，界面原样显示
            "arch_error": arch_error,
            // 出厂包判据是近似的，界面要按这个字段说明判据来源（决策 9）
            "factory_basis": if profile.is_empty() { "default_packages" } else { "default_packages+device_packages" },
            "factory_count": factory.len(),
            "items": items,
        }),
    );
}

/// `POST /api/packages/i18n/lookup`，body = `{"names":[…]}`（≤500 个）→ `{"version":…,"items":{name:{zh,note,cat}}}`。
/// **只回命中的**名字；miss 的不进 `items`（前端按 null 处理）。给「已选包 chip」用：
/// 草稿/配方里的名字没有别的来路能带中文名。
#[handler]
async fn pkg_i18n_lookup(req: &mut Request, res: &mut Response) {
    let body = match body_json(req).await {
        Ok(Some(b)) => b,
        Ok(None) => return crate::app::fail(res, &ApiError::bad("请求体为空；应为 {\"names\":[…]}")),
        Err(e) => return crate::app::fail(res, &e),
    };
    let names: Vec<String> = match body.get("names").and_then(Value::as_array) {
        Some(arr) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        None => return crate::app::fail(res, &ApiError::bad("缺 names 字段（应为字符串数组）")),
    };
    // 上限是防滥用：中文名表就几百行，一次塞几千个名字没有合理场景，只会拖慢每个请求
    if names.len() > 500 {
        return crate::app::fail(res, &ApiError::bad(format!("names 超过上限 500 个（当前 {} 个）", names.len())));
    }
    route(res, crate::i18n::lookup(&app().db, &names).await);
}

/// `GET /api/packages/i18n/status`：本地快照状态 + 数据源配置。
///
/// `updating` 在这儿合并而不是 service 里给 —— 那是 [`crate::app::App::i18n_updating`] 的运行时锁，
/// service 本身不持它。**只读本地库，不打网络**（构建页每次加载都读，不能让它打 jsDelivr）。
#[handler]
async fn pkg_i18n_status(res: &mut Response) {
    let a = app();
    match a.i18n.status().await {
        Ok(mut v) => {
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "updating".to_string(),
                    json!(a.i18n_updating.load(std::sync::atomic::Ordering::SeqCst)),
                );
            }
            ok_json(res, &v);
        }
        Err(e) => crate::app::fail(res, &e),
    }
}

/// `POST /api/packages/i18n/update`：手动「立即更新」。撞上进行中的更新 → 409（与 `refresh` 同口径）。
/// 回 `{"status":"updated|up_to_date","version":…,"row_count":…}`。
#[handler]
async fn pkg_i18n_update(res: &mut Response) {
    let a = app();
    if a.i18n_updating.swap(true, std::sync::atomic::Ordering::SeqCst) {
        crate::app::fail(
            res,
            &ApiError::conflict(Code::InvalidRequest, "已有一次包名中文数据更新在跑，稍后再试", None),
        );
        return;
    }
    let result: Result<Value, ApiError> = async {
        let outcome = a.i18n.update_if_new().await?;
        let body = match &outcome {
            crate::i18n::UpdateOutcome::Updated { version, rows } => {
                json!({ "status": "updated", "version": version, "row_count": *rows as i64 })
            }
            crate::i18n::UpdateOutcome::UpToDate { version } => {
                // up_to_date 也把当前行数带上：前端提示「已是最新（N 行）」比只给版本号有用
                let row_count = a
                    .i18n
                    .status()
                    .await
                    .ok()
                    .and_then(|v| v.get("row_count").and_then(Value::as_i64));
                json!({ "status": "up_to_date", "version": version, "row_count": row_count })
            }
        };
        Ok(body)
    }
    .await;
    a.i18n_updating.store(false, std::sync::atomic::Ordering::SeqCst);
    route(res, result);
}

/// 这个名字**应该**在哪一类索引里找（决定"查不到"是「不存在」还是「未校验」）。
/// `kmod-*` 只存在于 `targets/<t>/<sub>/kmods/`（实测：31 个 kmod 不在任何 feed 里）；
/// `autocore` 只在机型专属仓库里，且不是每个机型都编（同一批实测）。
fn expected_scope(name: &str) -> &'static str {
    if name.starts_with("kmod") {
        "kmods"
    } else if name.starts_with("autocore") {
        "target"
    } else {
        "feed"
    }
}

/// 后台补齐该版本全部子目标的机型数据（"按厂商选机型"入口需要跨 target 的厂商列表）
#[handler]
async fn prefetch_profiles(req: &mut Request, res: &mut Response) {
    let source = match need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };
    let version = match need(req, "version") {
        Ok(v) => v,
        Err(e) => return crate::app::fail(res, &e),
    };
    use std::sync::atomic::Ordering;
    let a = app();
    if a.prefetching.swap(true, Ordering::SeqCst) {
        return crate::app::fail(res, &ApiError::conflict(Code::InvalidRequest, "已有一次预取在跑（两个源共用一把锁）", None));
    }
    let meta = a.meta.clone();
    let flag = a.prefetching.clone();
    let v = version.clone();
    tokio::spawn(async move {
        match meta.prefetch_profiles(source, &v).await {
            Ok(done) => tracing::info!(source = source.slug(), version = %v, result = %done, "机型数据预取完成"),
            Err(e) => tracing::warn!(source = source.slug(), version = %v, error = %e, "该源机型数据预取失败"),
        }
        flag.store(false, Ordering::SeqCst);
    });
    ok_created(
        res,
        &json!({
            "started": true,
            "source": source.slug(),
            "version": version,
            "hint": "后台执行中；进度看 GET /api/meta-status?source=<同值>&version=<同值>"
        }),
    );
}

#[handler]
async fn meta_status(req: &mut Request, res: &mut Response) {
    let (source, version) = match (need_source(req), need(req, "version")) {
        (Ok(s), Ok(v)) => (s, v),
        (Err(e), _) | (_, Err(e)) => return crate::app::fail(res, &e),
    };
    route(res, app().meta.meta_status(source, &version).await);
}

/// 必填查询参数
fn need(req: &Request, key: &str) -> Result<String, ApiError> {
    query(req, key).ok_or_else(|| ApiError::bad(format!("缺少必填参数 {key}")))
}

/// 必填的 `source` 参数。大小写严格：URL 里 `source=OpenWrt` 是笔误而不是"另一种写法"，
/// 认它就会让前端两个页面看起来"都能用"，而缓存 key 已经分叉了。
pub(crate) fn need_source(req: &Request) -> Result<Source, ApiError> {
    let raw = query(req, "source").ok_or_else(|| {
        ApiError::bad(format!("缺少必填参数 source（可选：{}）", Source::slugs_joined()))
    })?;
    Source::parse_strict(&raw).ok_or_else(|| {
        ApiError::bad_with(
            Code::InvalidRequest,
            format!("source 只能是 {}，收到的是「{raw}」", Source::slugs_joined()),
            json!({ "source": raw, "allowed": ["immortalwrt", "openwrt"] }),
        )
    })
}
