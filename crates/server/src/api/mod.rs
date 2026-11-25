//! `/api` 路由汇总。

use salvo::prelude::*;

pub mod build_events;
pub mod builds;
pub mod envcheck;
pub mod meta;
pub mod recipes;

/// 组装 `/api` 路由。
///
/// salvo 不做"最长前缀优先"，而是**按注册顺序深度优先、先匹配先赢**。
/// 所以 `/api/{**rest}` 这条兜底（给未知路径回 JSON 404，而不是 HTML 404 页）
/// 只能挂在所有 `/api/*` 业务节点的**最后** —— 放在任何一个业务节点前面，
/// 后面的接口会全部变成"没有这个接口"，而且不会有任何编译错误提示你。
/// 新增接口时：加在上面，别加在这条之后。
pub fn router() -> Router {
    Router::new()
        .push(meta::api_router())
        .push(Router::with_path("api").push(recipes::router()))
        .push(Router::with_path("api").push(builds::router()))
        .push(Router::with_path("api").push(Router::with_path("{**rest}").get(meta::not_found)))
}
