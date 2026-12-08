//! SSE 接口的 HTTP 层验证。
//!
//! 单元测试（`build/events.rs`）证明了"总线 → 库 → 流"的正确性；这里补上另一截：
//! 真的起一个服务，用 HTTP 客户端把流读回来，检查
//! **响应头、帧格式（`id:`/`event: done`）、`Last-Event-ID` 补发、未知 id 的 404**，
//! 以及最关键的一条：**从接口读回来的日志里 grep 不到明文口令**。
//! 前端只会用到 HTTP 这一层，所以这层错什么，页面就错什么。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use salvo::prelude::*;
use serde_json::Value;

use wrt_web_builder::api;
use wrt_web_builder::app::{set_app, App};
use wrt_web_builder::build::events::{self, BusRegistry, EventBus, Redactor};
use wrt_web_builder::build::Level;
use wrt_web_builder::config::Config;
use wrt_web_builder::db;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::Runtime;

const TIMEOUT: Duration = Duration::from_secs(20);

/// 读完整条流。构建已结束 → 服务端会自然关连接，`text()` 才返回；
/// 包一层 timeout 是防止这里哪一步写错把测试挂成"永远在跑"。
#[derive(Debug)]
struct Resp {
    status: reqwest::StatusCode,
    ctype: String,
    cache: String,
    body: String,
}

async fn read_all(url: String, headers: &[(&str, &str)]) -> Resp {
    let mut req = reqwest::Client::new().get(&url);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let resp = tokio::time::timeout(TIMEOUT, req.send()).await.expect("请求超时").expect("请求失败");
    let hdr = |name: reqwest::header::HeaderName| {
        resp.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_string()
    };
    let r = Resp {
        status: resp.status(),
        ctype: hdr(reqwest::header::CONTENT_TYPE),
        cache: hdr(reqwest::header::CACHE_CONTROL),
        body: String::new(),
    };
    let body = tokio::time::timeout(TIMEOUT, resp.text()).await.expect("读流超时").expect("读流失败");
    Resp { body, ..r }
}

/// 按 SSE 语义解析：一个事件 = 若干 `字段: 值` 行 + 一个空行。
/// 这里刻意自己做解析（而不是拿 data 行凑数）：帧与帧之间没有空行分隔，浏览器就会把两行日志
/// 当成一个事件拼起来 —— 这种错只看服务端代码看不出来，必须从流里读回来验。
/// 返回 `(event 名, data JSON)`；没写 event 名的按 SSE 规定算 `message`。
fn all_frames(body: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let mut name = String::new();
    let mut data = String::new();
    let flush = |name: &str, data: &str, out: &mut Vec<(String, Value)>| {
        if !data.is_empty() {
            let n = if name.is_empty() { "message".to_string() } else { name.to_string() };
            out.push((n, serde_json::from_str(data.trim()).expect("data 不是合法 JSON")));
        }
    };
    for line in body.lines() {
        if line.is_empty() {
            flush(&name, &data, &mut out);
            name.clear();
            data.clear();
            continue;
        }
        if let Some(v) = line.strip_prefix("data:") {
            data.push_str(v.trim());
        } else if let Some(v) = line.strip_prefix("event:") {
            name = v.trim().to_string();
        }
        // id: / retry: / 心跳注释不在本测试关注点里，单独断言
    }
    flush(&name, &data, &mut out);
    out
}

/// 只取日志帧（丢掉末尾的 `done` 帧）
fn log_frames(body: &str) -> Vec<Value> {
    all_frames(body).into_iter().filter(|(n, _)| n == "message").map(|(_, v)| v).collect()
}

#[tokio::test]
async fn sse_endpoint_replays_redacts_and_says_done() {
    let d = db::open_memory().unwrap();
    {
        let g = d.lock().await;
        g.execute(
            "INSERT INTO builds (id, created_at, status, version, target, subtarget, profile_key, spec_json)
             VALUES ('sse-1',1,'running','24.10.7','ath79','generic','8dev_carambola2','{}')",
            [],
        )
        .unwrap();
        for i in 1..=5i64 {
            g.execute(
                "INSERT INTO build_events (build_id, seq, ts, level, stage, line) VALUES ('sse-1',?1,1,'info','工具链',?2)",
                rusqlite::params![i, format!("第 {i} 行")],
            )
            .unwrap();
        }
    }

    let cfg = Config::from_env();
    let runtime = Arc::new(Runtime::with_cfg(cfg));
    let app = Arc::new(App {
        runtime: runtime.clone(),
        db: d.clone(),
        meta: Arc::new(MetaService::new(runtime.clone(), d.clone())),
        // 包名中文显示：基址指黑洞端口，本文件不触发抓取，纯占位保证离线
        i18n: Arc::new(wrt_web_builder::i18n::PkgI18nService::with_base(d.clone(), "http://127.0.0.1:9".into())),
        i18n_updating: Arc::new(AtomicBool::new(false)),
        refreshing: Arc::new(AtomicBool::new(false)),
        prefetching: Arc::new(AtomicBool::new(false)),
        envchecking: Arc::new(AtomicBool::new(false)),
        buses: BusRegistry::new(),
        secrets: Arc::new(wrt_web_builder::build::pipeline::SecretVault::new()),
        wake: wrt_web_builder::build::queue::Wakeup::default(),
    });
    set_app(app.clone());

    // 端口 0 让内核挑，避免跟本机别的服务撞端口导致测试随机失败
    let acceptor = TcpListener::new("127.0.0.1:0").bind().await;
    let addr = acceptor.local_addr().expect("拿不到监听地址");
    tokio::spawn(async move {
        Server::new(acceptor).serve(api::router()).await;
    });
    let base = format!("http://{addr}");

    // ── 1. 未知 id → 404 JSON，而不是一个"看起来正常但什么都没有"的空流
    let r = read_all(format!("{base}/api/builds/no-such-build/events"), &[]).await;
    let (status, ctype, body) = (r.status, r.ctype.clone(), r.body.clone());
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "未知 id 必须 404");
    assert!(ctype.starts_with("application/json"), "{ctype}");
    let j: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(j["error"]["code"], "build_not_found", "{body}");

    // ── 2. 全量流：头 + 帧格式 + 顺序 + done 收尾
    let r = read_all(format!("{base}/api/builds/sse-1/events"), &[]).await;
    assert_eq!(r.status, reqwest::StatusCode::OK);
    assert!(r.ctype.starts_with("text/event-stream"), "浏览器 EventSource 只认这个：{}", r.ctype);
    // 不缓存：nginx/traefik 之类的代理默认会把响应攒到缓冲区满了才吐，日志就变成"一段一段"的
    assert!(r.cache.contains("no-cache"), "Cache-Control 缺失：{}", r.cache);
    let body = r.body.clone();
    let frames = log_frames(&body);
    assert_eq!(frames.len(), 5, "{body}");
    assert_eq!(frames.iter().map(|f| f["seq"].as_u64()).collect::<Vec<_>>(), vec![Some(1), Some(2), Some(3), Some(4), Some(5)]);
    assert_eq!(frames[0]["line"], "第 1 行");
    assert_eq!(frames[0]["level"], "info");
    // id: 必须逐帧带上，浏览器才会自动带 Last-Event-ID 回来
    assert_eq!(body.matches("\nid: ").count(), 5, "每帧都要带 id，浏览器才会带回 Last-Event-ID：{body}");
    assert_eq!(body.matches("retry:").count(), 1, "retry 只在首帧发一次就够：{body}");
    let all = all_frames(&body);
    let (done_name, done_json) = all.last().expect("收尾帧缺失，前端会无限重连");
    assert_eq!(done_name, "done", "收尾帧必须是独立的一帧：{body}");
    assert_eq!(done_json["build_id"], "sse-1");
    assert_eq!(done_json["status"], "running", "收尾帧要给出进入后的最新状态，前端据此决定要不要再拉一次");

    // ── 3. 断线重连：Last-Event-ID 只补没见过的
    let body = read_all(format!("{base}/api/builds/sse-1/events"), &[("Last-Event-ID", "3")]).await.body;
    let frames = log_frames(&body);
    assert_eq!(frames.iter().map(|f| f["seq"].as_u64()).collect::<Vec<_>>(), vec![Some(4), Some(5)]);
    // ?from= 是给人工 curl 用的等价入口
    let body = read_all(format!("{base}/api/builds/sse-1/events?from=4"), &[]).await.body;
    assert_eq!(log_frames(&body).len(), 1);
    // 非法值不至于让接口 500，按"从头开始"处理
    let body = read_all(format!("{base}/api/builds/sse-1/events"), &[("Last-Event-ID", "abc")]).await.body;
    assert_eq!(log_frames(&body).len(), 5);

    // ── 4. 真走一遍总线：明文口令 → emit → 落库 → HTTP 读回来
    //    这是成功标准 7 的最后一环：打码发生在入总线时，所以出口拿到的必然是打码后的。
    const PWD: &str = "Adm$in'Pw`1";
    let bus = EventBus::new("sse-2", d.clone(), Redactor::new());
    {
        let g = d.lock().await;
        g.execute(
            "INSERT INTO builds (id, created_at, status, version, target, subtarget, profile_key, spec_json)
             VALUES ('sse-2',1,'running','24.10.7','ath79','generic','8dev_carambola2','{}')",
            [],
        )
        .unwrap();
    }
    bus.add_secret(PWD);
    bus.emit(Level::Info, "配置注入", &format!("写入 root 口令 {PWD}"), None);
    bus.emit(Level::Info, "第三方包", &format!("curl -u user:{PWD}@mirror.local/x.ipk"), None);
    bus.flush().await;
    drop(bus); // 没有实时总线 → 服务端从库里补

    let body = read_all(format!("{base}/api/builds/sse-2/events"), &[]).await.body;
    let frames = log_frames(&body);
    assert_eq!(frames.len(), 2, "{body}");
    assert!(!body.contains(PWD), "SSE 泄漏了明文口令：{body}");
    assert!(frames[0]["line"].as_str().unwrap().contains("***"));
    // 主机名要留着，否则没法排查"下载被镜像劫了"这类问题
    assert!(frames[1]["line"].as_str().unwrap().contains("mirror.local/x.ipk"), "{}", frames[1]["line"]);
    // 库里同样干净（接口只是把库里的东西搬出来，两边一起验）
    let stored: String = {
        let g = d.lock().await;
        let mut st = g.prepare("SELECT line FROM build_events WHERE build_id='sse-2'").unwrap();
        st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|x| x.unwrap()).collect::<Vec<_>>().join("\n")
    };
    assert!(!stored.contains(PWD), "build_events 泄漏明文：{stored}");

    // ── 5. 没把 P1 的接口顶掉。salvo 是"先匹配先赢"的深度优先，
    //    所以 /api/{**rest} 兜底必须排在所有 /api/* 之后，否则 /api/recipes 会被它整个吞掉。
    // recipes / versions 现在都必须带 source（不带是 400，不是被兜底路由吞掉），
    // 这里带上的目的只是验证路由顺序：兜底 /api/{**rest} 不能排在它们前面
    for (path, want) in [("/api/health", reqwest::StatusCode::OK), ("/api/recipes?source=immortalwrt", reqwest::StatusCode::OK), ("/api/versions?source=immortalwrt", reqwest::StatusCode::OK)] {
        let r = read_all(format!("{base}{path}"), &[]).await;
        assert_eq!(r.status, want, "{path} 被兜底路由顶掉了：{}", r.body);
        assert!(r.ctype.starts_with("application/json"), "{path} → {}", r.ctype);
    }
    let r = read_all(format!("{base}/api/no-such-endpoint"), &[]).await;
    let (status, ctype, body) = (r.status, r.ctype.clone(), r.body.clone());
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{body}");
    assert!(ctype.starts_with("application/json"), "未知接口要回 JSON，别回 HTML：{ctype}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["code"], "invalid_request");
    // 存在构建但没有日志（事件表里没有行）→ 只有 done，不是卡住
    let body = read_all(format!("{base}/api/builds/sse-1/events?from=5"), &[]).await.body;
    assert!(all_frames(&body).iter().any(|(n, _)| n == "done") && log_frames(&body).is_empty(), "{body}");

    let _ = events::build_status(&d, "sse-1").await.unwrap();
}
