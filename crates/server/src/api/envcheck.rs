//! `GET /api/env-check?source=` —— 构建机体检。
//!
//! 永远返回 200 + 结构化报告（体检没通过不是接口出错，而是数据）；
//! 只有一种情况例外：已经有一次体检在跑，此时返回 409，避免用户狂点把构建机压满。
//!
//! `source` 必填：报告里有两项的结果是按源取的（官方站可达性、`ib/` 缓存统计），
//! 不带就会拿另一个源的结果糊这一页 —— 用户照着"缓存 0 个"去重下 100 MB，
//! 而真实缓存其实在另一个前缀下。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use salvo::prelude::*;

use crate::app::{app, ok_json};
use crate::build::{envcheck, index_fresh};
use crate::error::{ApiError, Code};
use crate::meta::dirindex::is_safe_component;
use crate::settings::make_runner;

/// 体检进行中标记（放进 App，让别的模块也能看出"现在正在体检"）
pub struct CheckGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for CheckGuard {
    fn drop(&mut self) {
        // handler 中途 panic/提前 return 也要把标记放下，否则这个接口会永久 409
        self.0.store(false, Ordering::SeqCst);
    }
}

#[handler]
pub async fn handle(req: &mut Request, res: &mut Response) {
    let app = app();
    if app.envchecking.swap(true, Ordering::SeqCst) {
        crate::app::fail(
            res,
            &ApiError::conflict(Code::InvalidRequest, "已有一次体检在跑，请等它结束", None),
        );
        return;
    }
    let _guard = CheckGuard(app.envchecking.clone());

    let source = match super::meta::need_source(req) {
        Ok(s) => s,
        Err(e) => return crate::app::fail(res, &e),
    };

    // 可选坐标：带了才能比 target / arch 两侧的包索引（见 build::index_fresh）。
    // 不合法或没带就跳过这一项，不影响其它体检项。
    let (v, t, s) = (
        crate::app::query(req, "version").unwrap_or_default(),
        crate::app::query(req, "target").unwrap_or_default(),
        crate::app::query(req, "subtarget").unwrap_or_default(),
    );
    // 每次体检现取配置快照 + 现造执行器：设置页刚切 ssh，下一次体检就打到新地址。
    // 代价是每次多一次 SSH 握手（几十 ms），换来的是「体检打到旧连接」不存在。
    let cfg = app.runtime.cfg();
    let fresh = if [v.as_str(), t.as_str(), s.as_str()].iter().all(|x| is_safe_component(x)) {
        index_fresh::probe(&app.meta, source, &cfg, &v, &t, &s).await
    } else {
        None
    };
    let idx = match &fresh {
        Some(f) => envcheck::IndexCheck::Done(f),
        None => envcheck::IndexCheck::Skipped("本次没带机型坐标（?version=&target=&subtarget=），不知道要比哪个机型的索引"),
    };

    let runner = make_runner(&cfg);
    let report = envcheck::run(source, &cfg, &*runner, idx).await;
    // ok=false 时也返回 200：报告本身就是答案，前端按 items[].status 渲染
    ok_json(res, &report);
}
