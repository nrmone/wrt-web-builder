//! `GET /api/env-check` —— 构建机体检。
//!
//! 永远返回 200 + 结构化报告（体检没通过不是接口出错，而是数据）；
//! 只有一种情况例外：已经有一次体检在跑，此时返回 409，避免用户狂点把构建机压满。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use salvo::prelude::*;

use crate::app::{app, ok_json};
use crate::build::envcheck;
use crate::error::{ApiError, Code};

/// 体检进行中标记（放进 App，让别的模块也能看出"现在正在体检"）
pub struct CheckGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for CheckGuard {
    fn drop(&mut self) {
        // handler 中途 panic/提前 return 也要把标记放下，否则这个接口会永久 409
        self.0.store(false, Ordering::SeqCst);
    }
}

#[handler]
pub async fn handle(res: &mut Response) {
    let app = app();
    if app.envchecking.swap(true, Ordering::SeqCst) {
        crate::app::fail(
            res,
            &ApiError::conflict(Code::InvalidRequest, "已有一次体检在跑，请等它结束", None),
        );
        return;
    }
    let _guard = CheckGuard(app.envchecking.clone());

    let report = envcheck::run(&app.cfg, &app.runner).await;
    // ok=false 时也返回 200：报告本身就是答案，前端按 items[].status 渲染
    ok_json(res, &report);
}
