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

use crate::app::{app, ok_created, ok_json, query, route};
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
                .push(Router::with_path("index").post(index_packages)),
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
    // 出厂包按源取：同名机型在两边的出厂包差别很大（24.10 ath79/generic 实测 38 vs 29 个），
    // 拿错源的清单会把「其实没装 LuCI」判成正常、把「本来就有」报成重复
    let factory = meta.factory_packages(source, &version, &target, &subtarget).await;
    route(res, meta.search_packages(source, &version, &arch, &q, limit, &factory).await);
}

/// 预热包索引：`POST /api/packages/index?version=&arch=`（可选 `force=1`）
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
    match app().meta.ensure_pkg_index(source, &version, &arch, force).await {
        Ok(v) => ok_created(res, &v),
        Err(e) => crate::app::fail(res, &e),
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
