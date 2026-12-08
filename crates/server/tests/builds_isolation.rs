//! 构建历史的**按源隔离**，以及「清除历史」两条新路由的接线。
//!
//! 单独一个文件是因为 `set_app()` 是全局单例：同一个测试二进制里两个测试
//! 各自初始化 App 会直接 panic（"App 被重复初始化"），而 cargo 默认并行跑测试。
//!
//! 用 `BuilderMode::Local` + 临时目录：`clear-preview` 会真去扫 `ib_cache/`，
//! 指到 `/opt/wrtbuilder` 的话这个测试会去连 SSH，既慢又会污染构建机。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use salvo::prelude::*;
use serde_json::Value;

use wrt_web_builder::api;
use wrt_web_builder::app::{set_app, App};
use wrt_web_builder::build::events::BusRegistry;
use wrt_web_builder::build::pipeline::SecretVault;
use wrt_web_builder::build::queue::Wakeup;
use wrt_web_builder::config::{Config, SshConfig};
use wrt_web_builder::db;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::Runtime;

async fn get(base: &str, path: &str) -> (reqwest::StatusCode, String) {
    let r = reqwest::Client::new().get(format!("{base}{path}")).send().await.expect("GET 失败");
    let status = r.status();
    (status, r.text().await.unwrap_or_default())
}

#[tokio::test]
async fn build_history_is_isolated_per_source_and_clear_routes_win_over_id() {
    let d = db::open_memory().unwrap();
    let data_dir = std::env::temp_dir().join(format!("iwrt-builds-isolation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data_dir);
    std::fs::create_dir_all(&data_dir).unwrap();
    let mut cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: data_dir.clone(),
        download_base: "https://downloads.immortalwrt.org".into(),
        openwrt_download_base: "https://downloads.openwrt.org".into(),
        auto_refresh: false,
        refresh_interval_hours: 6,
        snapshots_ttl_hours: 24,
        keep_build_artifacts: 10,
        ib_max_gb: 20,
        repo_cache_max_gb: 2,
        builder_mode: wrt_web_builder::config::BuilderMode::Local,
        workdir: String::new(),
        ib_cache_dir: String::new(),
        build_jobs: None,
        iwrt_common_packages: String::new(),
        openwrt_common_packages: String::new(),
        ssh: SshConfig {
            host: "127.0.0.1".into(),
            port: 2223,
            user: "builder".into(),
            password: String::new(),
            connect_timeout_secs: 5,
        },
    };
    cfg.data_dir = data_dir.clone();
    cfg.derive_paths();
    let runtime = Arc::new(Runtime::with_cfg(cfg.clone()));
    let app = Arc::new(App {
        runtime: runtime.clone(),
        db: d.clone(),
        meta: Arc::new(MetaService::new(runtime, d.clone())),
        // 包名中文显示：基址指黑洞端口，本文件不触发抓取，纯占位保证离线
        i18n: Arc::new(wrt_web_builder::i18n::PkgI18nService::with_base(d.clone(), "http://127.0.0.1:9".into())),
        i18n_updating: Arc::new(AtomicBool::new(false)),
        refreshing: Arc::new(AtomicBool::new(false)),
        prefetching: Arc::new(AtomicBool::new(false)),
        envchecking: Arc::new(AtomicBool::new(false)),
        buses: BusRegistry::new(),
        secrets: Arc::new(SecretVault::new()),
        wake: Wakeup::default(),
    });
    set_app(app.clone());

    let acceptor = TcpListener::new("127.0.0.1:0").bind().await;
    let addr = acceptor.local_addr().expect("拿不到监听地址");
    tokio::spawn(async move {
        Server::new(acceptor).serve(api::router()).await;
    });
    let base = format!("http://{addr}");

    // 两源各一条已完成的构建
    for (sid, source) in [("iw-row", "immortalwrt"), ("ow-row", "openwrt")] {
        let g = d.lock().await;
        g.execute(
            "INSERT INTO builds (id, source, created_at, status, version, target, subtarget, profile_key, spec_json, artifacts_kept, summary)
             VALUES (?1,?2,1700000000,'succeeded','24.10.7','ath79','generic','8dev_carambola2','{}',0,'{}')",
            rusqlite::params![sid, source],
        )
        .unwrap();
    }

    // ── 1. 列表按源隔离：一页看不见另一页的构建 ──────────────────────
    let (_, text) = get(&base, "/api/builds?source=immortalwrt").await;
    let list: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(list["count"], 1, "ImmortalWrt 页只该看到自己那一条：{text}");
    assert_eq!(list["builds"][0]["id"], "iw-row");
    assert_eq!(list["source"], "immortalwrt");

    let (_, text) = get(&base, "/api/builds?source=openwrt").await;
    let list: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(list["count"], 1, "OpenWrt 页只该看到自己那一条：{text}");
    assert_eq!(list["builds"][0]["id"], "ow-row");

    // ── 2. 两条新路由必须打在 `{id}` 前面 ────────────────────────────
    // salvo 按注册顺序试子路由；`clear-preview` 若被 `{id}` 吃掉，
    // 这里会变成 404 build_not_found（"查一条叫 clear-preview 的构建"）。
    let (status, text) = get(&base, "/api/builds/clear-preview?source=openwrt").await;
    assert_eq!(status, reqwest::StatusCode::OK, "clear-preview 被 {{id}} 路由顶掉了：{text}");
    let preview: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(preview["source"], "openwrt");
    assert_eq!(preview["label"], "OpenWrt");
    assert_eq!(preview["builds"], 1, "预览要只数本源：{preview}");
    assert_eq!(preview["blocked"], false);

    // 反过来，真正的构建 id 仍要能查到详情（别让新路由把 `{id}` 遮掉）
    let (status, text) = get(&base, "/api/builds/iw-row").await;
    assert_eq!(status, reqwest::StatusCode::OK, "详情路由被新路由顶掉了：{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["id"], "iw-row");

    // 缺 source 照样 400（新接口也守同一条规矩）
    let (status, text) = get(&base, "/api/builds/clear-preview").await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("source"), "{text}");

    // ── 3. 清除只动本源：OpenWrt 清完，ImmortalWrt 那条还在 ──────────
    let r = reqwest::Client::new()
        .post(format!("{base}/api/builds/clear?source=openwrt"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    let done: Value = r.json().await.unwrap();
    assert_eq!(done["source"], "openwrt");
    assert_eq!(done["deleted_builds"], 1, "{done}");
    assert_eq!(done["ib"], false, "没带 ?ib=1 不该动工具链缓存");

    let (_, text) = get(&base, "/api/builds?source=openwrt").await;
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["count"], 0, "OpenWrt 的记录没清干净：{text}");
    let (_, text) = get(&base, "/api/builds?source=immortalwrt").await;
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["count"], 1, "清 OpenWrt 把 ImmortalWrt 的记录也删了：{text}");

    let _ = std::fs::remove_dir_all(&data_dir);
}
