//! 包名中文显示数据源的 HTTP / 抓取流程验证（plans/feat-pkg-i18n-cn-display.md §Verification）。
//!
//! 不起真 jsDelivr：用一个手写的本地 HTTP mock 顶替，基址指过去。这样做能钉住四件最容易出事的事：
//! 1. **版本相同就不下载**：第二次 update 只发一次 HEAD，`@<tag>/data/packages.tsv` 的 GET 次数保持 1。
//!    不这样做会怎样：每次定时刷新都全量拉 31 KB，上游没变也白拉。
//! 2. **失败显式告警但不脏数据**：基址指黑洞端口 → update 失败、`last_error` 有原因、已入库行数不变。
//! 3. **SCHEMA_VERSION 前进就拒收**：上游给 `2` → 拒绝入库、旧数据原样、原因写进 status。
//!    不这样做会怎样：上游改列序时把 `note` 当 `cat` 存，界面显示一串错位文本。
//! 4. **接口形状**：lookup 只回命中的、search 的 `zh` 命中/不命中（null）、update 撞车回 409。
//!
//! `set_app` 是进程级一次性注入（OnceLock），所以本文件只有一个 #[tokio::test]，场景按小节顺序跑。
//! 全程离线：mock 只监听 127.0.0.1 的随机端口；黑洞用 127.0.0.1:9（discard 端口，必然连不上）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use salvo::prelude::*;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use wrt_web_builder::api;
use wrt_web_builder::app::{set_app, App};
use wrt_web_builder::build::events::BusRegistry;
use wrt_web_builder::build::pipeline::SecretVault;
use wrt_web_builder::build::queue::Wakeup;
use wrt_web_builder::config::{BuilderMode, Config, Source, SshConfig};
use wrt_web_builder::db;
use wrt_web_builder::i18n::PkgI18nService;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::Runtime;

// ── 上游数据（真实形状裁剪：含大小写敏感包、空 note、alias） ─────────────────

const PACKAGES_TSV: &str = "pkg\tzh\tnote\tcat\n\
    luci-app-ttyd\t终端\tWeb 终端管理\tutilities\n\
    luci-app-LingTiGameAcc\t灵Ti游戏加速\t\tnetwork\n\
    luci-app-tailscale-community\tTailscale\t\tnetwork\n";

const ALIAS_TSV: &str = "alias\tpkg\nTailscale\tluci-app-tailscale-community\n";

/// 黑洞基址：127.0.0.1:9 是 discard 端口，连接必然被拒 —— 走查"连不上"这条分支。
const BLACKHOLE_BASE: &str = "http://127.0.0.1:9/gh/nrmone/wrt-packages-i18n";

// ── 本地 mock jsDelivr ────────────────────────────────────────────────────

/// mock 的行为配置：版本号、版本头类型、SCHEMA_VERSION、两份 TSV。
#[derive(Clone, Copy)]
struct MockCfg {
    version: &'static str,
    version_type: &'static str,
    schema: &'static str,
}

/// 起一个 mock：返回基址 + 「`METHOD path` → 次数」计数表。
///
/// 只处理本流程会用到的三种请求：HEAD `…@latest/data/packages.tsv`（版本解析）、
/// GET `…@<ref>/SCHEMA_VERSION`、GET `…@<ref>/data/{packages,alias}.tsv`。其余一律 404。
async fn spawn_mock(cfg: MockCfg) -> (String, Arc<Mutex<HashMap<String, usize>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    // 外层后台任务拿一份克隆，原始 hits 留在外面返回给断言用（否则 use-after-move）
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let hits_conn = hits_bg.clone();
            tokio::spawn(async move {
                let Some((method, path)) = read_request(&mut sock).await else {
                    return;
                };
                {
                    let mut h = hits_conn.lock().unwrap();
                    *h.entry(format!("{method} {path}")).or_insert(0) += 1;
                }
                route_mock(&mut sock, &cfg, &method, &path).await;
            });
        }
    });
    (format!("http://{addr}/gh/nrmone/wrt-packages-i18n"), hits)
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 65536 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let head = text.split("\r\n\r\n").next().unwrap_or("");
    let mut parts = head.lines().next()?.split_whitespace();
    Some((parts.next()?.to_string(), parts.next()?.to_string()))
}

async fn route_mock(sock: &mut tokio::net::TcpStream, cfg: &MockCfg, method: &str, path: &str) {
    // 路径形态：/gh/nrmone/wrt-packages-i18n@<ref>/<file>。取 @ 之后的部分来路由。
    let Some(after) = path.split_once('@').map(|(_, rest)| rest) else {
        return respond(sock, "404 Not Found", &[], b"").await;
    };
    if after.ends_with("data/packages.tsv") {
        if method == "HEAD" {
            // 版本解析：回 x-jsd-version 头，不带 body
            let headers = vec![
                ("x-jsd-version".to_string(), cfg.version.to_string()),
                ("x-jsd-version-type".to_string(), cfg.version_type.to_string()),
            ];
            respond(sock, "200 OK", &headers, b"").await;
        } else {
            respond(sock, "200 OK", &[("content-type".to_string(), "text/plain".into())], PACKAGES_TSV.as_bytes()).await;
        }
    } else if after.ends_with("data/alias.tsv") {
        respond(sock, "200 OK", &[("content-type".to_string(), "text/plain".into())], ALIAS_TSV.as_bytes()).await;
    } else if after.ends_with("SCHEMA_VERSION") {
        respond(sock, "200 OK", &[("content-type".to_string(), "text/plain".into())], cfg.schema.as_bytes()).await;
    } else {
        respond(sock, "404 Not Found", &[], b"").await;
    }
}

async fn respond(sock: &mut tokio::net::TcpStream, status: &str, extra: &[(String, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("content-length: {}\r\nconnection: close\r\n\r\n", body.len()));
    let _ = sock.write_all(head.as_bytes()).await;
    if !body.is_empty() {
        let _ = sock.write_all(body).await;
    }
    let _ = sock.shutdown().await;
}

fn hit_count(hits: &Arc<Mutex<HashMap<String, usize>>>, key: &str) -> usize {
    hits.lock().unwrap().get(key).copied().unwrap_or(0)
}

// ── 主测试 ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pkg_i18n_fetch_lookup_and_guards() {
    let (mock_base, hits) = spawn_mock(MockCfg { version: "2026.12.6", version_type: "version", schema: "1" }).await;

    let d = db::open_memory().unwrap();
    let data_dir = std::env::temp_dir().join(format!("iwrt-pkg-i18n-test-{}", std::process::id()));
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: data_dir.clone(),
        download_base: "https://downloads.immortalwrt.org".into(),
        openwrt_download_base: "http://127.0.0.1:9".into(),
        auto_refresh: false,
        refresh_interval_hours: 6,
        snapshots_ttl_hours: 24,
        keep_build_artifacts: 10,
        ib_max_gb: 20,
        repo_cache_max_gb: 2,
        builder_mode: BuilderMode::Local,
        workdir: format!("{}/builder", data_dir.display()),
        ib_cache_dir: format!("{}/ib_cache", data_dir.display()),
        build_jobs: None,
        iwrt_common_packages: String::new(),
        openwrt_common_packages: String::new(),
        ssh: SshConfig { host: String::new(), port: 22, user: String::new(), password: String::new(), connect_timeout_secs: 15 },
    };
    let runtime = Arc::new(Runtime::with_cfg(cfg.clone()));
    let app = Arc::new(App {
        runtime: runtime.clone(),
        db: d.clone(),
        meta: Arc::new(MetaService::new(runtime.clone(), d.clone())),
        i18n: Arc::new(PkgI18nService::with_base(d.clone(), mock_base.clone())),
        i18n_updating: Arc::new(AtomicBool::new(false)),
        refreshing: Arc::new(AtomicBool::new(false)),
        prefetching: Arc::new(AtomicBool::new(false)),
        envchecking: Arc::new(AtomicBool::new(false)),
        buses: BusRegistry::new(),
        secrets: Arc::new(SecretVault::new()),
        wake: Wakeup::default(),
    });
    set_app(app.clone());

    // 应用服务器用 salvo 自己的 TcpListener（裸 `TcpListener` 来自 salvo::prelude）
    let acceptor = TcpListener::new("127.0.0.1:0").bind().await;
    let addr = acceptor.local_addr().unwrap();
    tokio::spawn(async move {
        Server::new(acceptor).serve(api::router()).await;
    });
    let base = format!("http://{addr}");

    let client = reqwest::Client::new();

    // ── 1. 首次 update：下载并入库 ────────────────────────────────────────
    let r = client.post(format!("{base}/api/packages/i18n/update")).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["status"], "updated", "{v}");
    assert_eq!(v["version"], "2026.12.6", "{v}");
    assert_eq!(v["row_count"], 3, "三份 TSV 里是 3 个合法包：{v}");

    // ── 2. status：版本 / 行数 / 无错误 / 数据源回显 ──────────────────────
    let r = client.get(format!("{base}/api/packages/i18n/status")).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    let s: Value = r.json().await.unwrap();
    assert_eq!(s["version"], "2026.12.6", "{s}");
    assert_eq!(s["row_count"], 3, "{s}");
    assert_eq!(s["alias_count"], 1, "{s}");
    assert_eq!(s["last_error"], Value::Null, "成功入库后不该有 last_error：{s}");
    assert_eq!(s["updating"], false, "{s}");
    assert_eq!(s["base_url"], mock_base, "{s}");
    assert_eq!(s["env_key"], "IWRT_PKG_I18N_BASE", "{s}");
    assert_eq!(s["using_default"], false, "基址是 mock，不是默认 jsDelivr：{s}");
    assert_eq!(s["supported_schema_version"], 1, "{s}");
    let rows_after_update = s["row_count"].as_i64().unwrap();

    // ── 3. 版本相同 → 不再下载主表（只多一次 HEAD） ───────────────────────
    // hit key 是「METHOD + 请求 path（不含 host）」；tag 限定路径里版本号写死 2026.12.6。
    let tag_pkg_key = "GET /gh/nrmone/wrt-packages-i18n@2026.12.6/data/packages.tsv";
    let tag_pkg_gets_before = hit_count(&hits, tag_pkg_key);
    let r = client.post(format!("{base}/api/packages/i18n/update")).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["status"], "up_to_date", "版本没变应是 up_to_date：{v}");
    let tag_pkg_gets_after = hit_count(&hits, tag_pkg_key);
    assert_eq!(tag_pkg_gets_after, tag_pkg_gets_before, "版本相同却又下载了主表：{hits:?}");
    assert_eq!(tag_pkg_gets_after, 1, "主表总共只该被 GET 一次：{hits:?}");

    // ── 4. lookup：只回命中的，带 zh/note/cat ─────────────────────────────
    let r = client
        .post(format!("{base}/api/packages/i18n/lookup"))
        .json(&json!({ "names": ["luci-app-ttyd", "Tailscale", "nonexistent-xyz"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["version"], "2026.12.6", "{v}");
    let items = v["items"].as_object().unwrap();
    assert_eq!(items.len(), 2, "miss 的不该出现在 items 里：{v}");
    assert_eq!(items["luci-app-ttyd"]["zh"], "终端", "{v}");
    assert_eq!(items["luci-app-ttyd"]["note"], "Web 终端管理", "{v}");
    assert_eq!(items["luci-app-ttyd"]["cat"], "utilities", "{v}");
    // Tailscale 走 alias → luci-app-tailscale-community
    assert_eq!(items["Tailscale"]["zh"], "Tailscale", "{v}");
    assert!(items.get("nonexistent-xyz").is_none(), "miss 的名字不该回：{v}");

    // lookup 超上限 → 400
    let many: Vec<String> = (0..501).map(|i| format!("pkg{i}")).collect();
    let r = client.post(format!("{base}/api/packages/i18n/lookup")).json(&json!({ "names": many })).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::BAD_REQUEST, "超 500 个应 400");

    // ── 5. search 的 zh 注入：命中给真值、miss 给 null（直接调 service，避开抓索引） ──
    {
        let conn = d.lock().await;
        conn.execute(
            "INSERT INTO meta_packages (source,version,arch,target,subtarget,scope,feed,name,version_str)
             VALUES ('immortalwrt','24.10.7','mips_24kc','','','feed','luci','luci-app-ttyd','24.10.7~x'),
                    ('immortalwrt','24.10.7','mips_24kc','','','feed','luci','luci-app-nope','24.10.7~x')",
            [],
        )
        .unwrap();
    }
    let search = app
        .meta
        .search_packages(Source::Immortalwrt, "24.10.7", "mips_24kc", "", "", "luci-app", 50, &[])
        .await
        .unwrap();
    let pkgs = search["packages"].as_array().unwrap();
    let ttyd = pkgs.iter().find(|p| p["name"] == "luci-app-ttyd").expect("应有 ttyd");
    let nope = pkgs.iter().find(|p| p["name"] == "luci-app-nope").expect("应有 nope");
    assert_eq!(ttyd["zh"], "终端", "命中的包要带中文名：{ttyd}");
    assert!(nope["zh"].is_null(), "没命中的包 zh 必须是 null 而不是空串：{nope}");

    // ── 6. update 撞上进行中的更新 → 409 ──────────────────────────────────
    app.i18n_updating.store(true, Ordering::SeqCst);
    let r = client.post(format!("{base}/api/packages/i18n/update")).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::CONFLICT, "进行中再点更新应 409");
    app.i18n_updating.store(false, Ordering::SeqCst);

    // ── 7. 黑洞端口：update 失败、last_error 有原因、已入库行数不变 ─────────
    // 复用同一个库：先有上面入库的数据，再用黑洞基址的服务去更新，验证失败不脏数据。
    let svc_bad = PkgI18nService::with_base(d.clone(), BLACKHOLE_BASE.into());
    let err = svc_bad.update_if_new().await.unwrap_err();
    assert!(!err.message().is_empty(), "失败要给出原因");
    let s: Value = app.i18n.status().await.unwrap();
    assert_eq!(s["row_count"], rows_after_update, "抓取失败不该动已入库的行数：{s}");
    assert_eq!(s["version"], "2026.12.6", "抓取失败不该动版本号：{s}");
    assert!(s["last_error"].as_str().unwrap().len() > 0, "失败原因要写进 last_error：{s}");

    // ── 8. SCHEMA_VERSION=2 → 拒收，旧数据原样，原因可读 ───────────────────
    let (schema_base, _hits2) = spawn_mock(MockCfg { version: "2026.12.6", version_type: "version", schema: "2" }).await;
    let d2 = db::open_memory().unwrap();
    let svc2 = PkgI18nService::with_base(d2.clone(), schema_base.into());
    let err = svc2.update_if_new().await.unwrap_err();
    assert!(err.message().contains("不认识"), "schema 前进要明确说『不认识』：{}", err.message());
    let s2: Value = svc2.status().await.unwrap();
    assert!(s2["last_error"].as_str().unwrap().contains("不认识"), "拒收原因要能读到：{s2}");
    // 拒收时 record_error 会建出 meta 行（row_count 默认 0）——语义是「试过但失败、没有任何包数据」
    assert_eq!(s2["row_count"], 0, "拒收后不该有任何包数据入库：{s2}");
    assert!(s2["version"].is_null(), "拒收后版本号不该被写：{s2}");

    let _ = std::fs::remove_dir_all(&data_dir);
}
