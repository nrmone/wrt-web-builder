//! `/api` 路由汇总 + 前端静态兜底（P4）。

use salvo::prelude::*;

pub mod build_events;
pub mod builds;
pub mod envcheck;
pub mod meta;
pub mod recipes;
pub mod settings;

/// 组装整个 HTTP 路由表：`/api/*` 全部业务接口，其余路径交给内嵌的前端。
///
/// salvo 不做"最长前缀优先"，而是**按注册顺序深度优先、先匹配先赢**。
/// 所以两条兜底（`/api/{**rest}` 回 JSON 404、`{**rest}` 回前端页面）
/// 只能挂在所有业务节点的**最后** —— 放在任何一个业务节点前面，
/// 后面的接口会全部变成"没有这个接口"，而且不会有任何编译错误提示你。
/// 新增接口时：加在上面，别加在这两条之后。
pub fn router() -> Router {
    Router::new()
        .push(meta::api_router())
        .push(Router::with_path("api").push(recipes::router()))
        .push(Router::with_path("api").push(builds::router()))
        // 设置页接口（必须在 `{**rest}` JSON 404 兜底之前，见上面注释）
        .push(Router::with_path("api").push(settings::router()))
        .push(Router::with_path("api").push(Router::with_path("{**rest}").get(meta::not_found)))
        // 前端（P4）：`{**rest}` 连根路径 `/` 也吃（rest 为空），所以不用为 `/` 单挂一条。
        // 这条挂在最后，`/api/…` 已经在上面被截住了，不会被它吞成 HTML。
        .push(Router::with_path("{**rest}").get(crate::web::spa))
}
