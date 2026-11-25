use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use salvo::http::{Request, Response, StatusCode};
use salvo::prelude::Json;

use crate::build::events::BusRegistry;
use crate::build::pipeline::SecretVault;
use crate::build::queue::Wakeup;
use crate::config::Config;
use crate::db::Db;
use crate::error::ApiError;
use crate::meta::MetaService;
use crate::runner::ssh::SshRunner;

/// 进程内共享状态。
///
/// 用 `OnceLock` 全局持有而不是 salvo 的 state hoop：本项目单用户单进程，
/// 这样 handler 签名保持简单，也避免不同 salvo 版本 state/depot API 差异带来的返工。
pub struct App {
    pub cfg: Config,
    pub db: Db,
    pub meta: Arc<MetaService>,
    /// 正在刷新版本/targets（避免重复触发）
    pub refreshing: Arc<AtomicBool>,
    /// 正在预取全部机型（"按厂商选机型"入口用）
    pub prefetching: Arc<AtomicBool>,
    /// 构建机执行器（一条 SSH 连接多路复用，P2 全部远端操作都走它）
    pub runner: Arc<SshRunner>,
    /// 正在体检（体检要跑十几条远端命令，不让用户狂点）
    pub envchecking: Arc<AtomicBool>,
    /// 正在跑的构建 → 事件总线（SSE 靠它把实时日志接到浏览器）
    pub buses: BusRegistry,
    /// 构建口令表（root 明文 / PPPoE 口令 / WiFi 密钥）。**只在内存里**，构建跑完即删，见 `build::pipeline`
    pub secrets: Arc<SecretVault>,
    /// 唤醒构建 worker（入队后立刻去取，不用等 2 s 轮询）
    pub wake: Wakeup,
}

static APP: OnceLock<Arc<App>> = OnceLock::new();

pub fn set_app(app: Arc<App>) {
    if APP.set(app).is_err() {
        panic!("App 被重复初始化");
    }
}

pub fn app() -> Arc<App> {
    APP.get().cloned().expect("App 尚未初始化（main 里要先 set_app）")
}

/// 成功响应：直接渲染资源对象（不套 data 外壳），错误才用 `{error:{...}}`。
pub fn ok_json<T: serde::Serialize + Send + Sync>(res: &mut Response, value: &T) {
    res.render_with_status(StatusCode::OK, Json(value));
}

pub fn ok_created<T: serde::Serialize + Send + Sync>(res: &mut Response, value: &T) {
    res.render_with_status(StatusCode::CREATED, Json(value));
}

pub fn fail(res: &mut Response, err: &ApiError) {
    let body = err.to_json();
    tracing::debug!(code = err.code(), message = err.message(), "返回错误响应");
    res.render_with_status(err.status(), Json(&body));
}

/// handler 里统一收口：`route(res, f(req).await)`
pub fn route(res: &mut Response, result: Result<serde_json::Value, ApiError>) {
    match result {
        Ok(v) => ok_json(res, &v),
        Err(e) => fail(res, &e),
    }
}

/// 读查询串参数（去空白，空串视为没填）
pub fn query(req: &Request, key: &str) -> Option<String> {
    req.queries()
        .get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 读 JSON body（空 body 返回 None，方便 PATCH 语义）
pub async fn body_json(req: &mut Request) -> Result<Option<serde_json::Value>, ApiError> {
    let bytes = req
        .payload()
        .await
        .map_err(|e| ApiError::bad(format!("读取请求体失败：{e}")))?;
    if bytes.is_empty() {
        return Ok(None);
    }
    let v: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| ApiError::bad(format!("请求体不是合法 JSON：{e}")))?;
    Ok(Some(v))
}
