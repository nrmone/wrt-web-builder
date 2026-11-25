//! `/api` 路由汇总。

use salvo::prelude::*;

pub mod meta;
pub mod recipes;

pub fn router() -> Router {
    Router::new()
        .push(meta::api_router())
        .push(Router::with_path("api").push(recipes::router()))
}
