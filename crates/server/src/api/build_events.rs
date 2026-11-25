//! `GET /api/builds/{id}/events` —— 构建日志 SSE。
//!
//! 为什么用 SSE 而不是轮询：构建日志要"边跑边看"，一次构建几万行；轮询要么延迟高要么把
//! 服务器问爆。SSE 一条长连接推到底，浏览器 `EventSource` 自带断线重连。
//!
//! 补发语义（本文件最容易写错的地方）：
//! - 每帧都带 `id: <seq>`，浏览器重连时会自动带上 `Last-Event-ID`，我们据此从 `build_events` 里
//!   把断线期间漏掉的行补上。**不依赖内存缓冲**，所以服务重启后旧日志照样能续。
//! - 流末尾发一帧 `event: done`。浏览器不知道"构建结束了"，不发这帧它会每隔 `retry` 秒重连一次，
//!   永远停不下来（前端收到 done 就 `close()`，并去拉一次 `/api/builds/{id}` 拿最终状态）。
//! - 构建不存在回 404 JSON，而不是给一个空流：空流在浏览器里看不出是 id 打错还是这个构建确实没日志。

use std::io;
use std::time::Duration;

use futures::stream::{self, StreamExt};
use salvo::prelude::*;
use salvo::sse::{SseEvent, SseKeepAlive};
use serde_json::json;

use crate::app::{app, fail, query};
use crate::build::events;
use crate::error::{ApiError, Code};

/// 断线后浏览器等多久重连。2 秒是"点了重试立刻有反应"和"别把服务问出毛刺"之间的折中。
const RETRY: Duration = Duration::from_secs(2);
/// 空闲多久发一帧注释心跳。`make image` 偶尔会安静一两分钟（比如解压大 tar），
/// 中间只要有反向代理/防火墙掐掉空闲连接，浏览器就会开始疯狂重连。
const KEEPALIVE: Duration = Duration::from_secs(15);

#[handler]
pub async fn handle(req: &Request, res: &mut Response) {
    let Some(id) = req.param::<&str>("id").filter(|v| !v.is_empty()).map(|v| v.to_string()) else {
        fail(res, &ApiError::bad("缺少构建 id"));
        return;
    };
    let a = app();
    let status = match events::build_status(&a.db, &id).await {
        Ok(s) => s,
        Err(e) => return fail(res, &e),
    };
    let Some(status) = status else {
        return fail(res, &ApiError::not_found(Code::BuildNotFound, format!("没有 id 为 {id} 的构建")));
    };

    // Last-Event-ID 是浏览器自动带的头；?from= 留给人工 curl 排查用
    let raw = req
        .headers()
        .get("Last-Event-ID")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .or_else(|| query(req, "from"));
    let from = raw.as_deref().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    if raw.is_some() && from == 0 {
        tracing::debug!(build = %id, raw = ?raw, "Last-Event-ID 不是数字，按从头开始处理");
    }

    tracing::debug!(build = %id, from, %status, "SSE 开始推送构建日志");
    let mut first = true;
    let body = events::tail(a.db.clone(), &a.buses, &id, from).map(
        move |ev| -> Result<SseEvent, io::Error> {
            let mut frame = SseEvent::default()
                .id(ev.seq.to_string())
                .json(&ev)
                .map_err(|e| io::Error::other(format!("序列化日志事件失败：{e}")))?;
            if first {
                frame = frame.retry(RETRY);
                first = false;
            }
            Ok(frame)
        },
    );

    // 收尾帧重新查一次状态：流跑完这段时间里构建可能刚好结束，用进入时的旧状态会把"succeeded"说成"running"
    let (db2, id2) = (a.db.clone(), id.clone());
    let done = stream::once(async move {
        let final_status = events::build_status(&db2, &id2)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "unknown".to_string());
        let frame = SseEvent::default()
            .name("done")
            .json(json!({ "build_id": id2, "status": final_status }))
            .map_err(|e| io::Error::other(format!("序列化收尾帧失败：{e}")))?;
        Ok::<_, io::Error>(frame)
    });

    SseKeepAlive::new(body.chain(done)).max_interval(KEEPALIVE).stream(res);
}

/// `/api/builds` 下与日志有关的子路由。2.7 会在这里补 POST/GET 构建列表与产物下载。
pub fn router() -> Router {
    Router::with_path("builds").push(Router::with_path("{id}/events").get(handle))
}
