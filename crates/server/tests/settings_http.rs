//! 设置接口的 HTTP 层验证（plans/feat-settings-page §6 的验收清单）。
//!
//! 和 builds_http.rs 一样不起 worker、不开真构建机：只验「接口约定 + 落库形状」。
//! 刻意钉住这些容易出事的行为：
//! 1. **PATCH 语义**：只发改过的字段；显式 null 恢复默认；空 PATCH 报 400（静默空保存最难查）。
//! 2. **构建在跑不能改**：running 行 → GET `locked=true` + PUT 409 `build_running`。
//! 3. **口令只进不出**：PUT 进去的明文 GET 回显里没有它，但库里就是明文（决策如此，界面上写着）。
//! 4. **data_dir 不在这里**：GET 不带它；PUT 传了也只会被当未知字段忽略，不会被写进任何地方。
//! 5. 校验错误按字段给（前端要标红），且**失败不落库**（半套新值比全套旧值更糟）。
//!
//! `set_app` 是进程级一次性注入（OnceLock），所以本文件只有一个 #[tokio::test]，
//! 场景按小节顺序跑在同一个 app 上。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use salvo::prelude::*;
use serde_json::{json, Value};

use wrt_web_builder::api;
use wrt_web_builder::app::{set_app, App};
use wrt_web_builder::build::events::BusRegistry;
use wrt_web_builder::build::pipeline::SecretVault;
use wrt_web_builder::build::queue::Wakeup;
use wrt_web_builder::config::{BuilderMode, Config, SshConfig};
use wrt_web_builder::db;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::Runtime;

const PW: &str = "TopS3cr3t-ssh";

async fn put(base: &str, body: Value) -> (reqwest::StatusCode, Value) {
    let r = reqwest::Client::new().put(format!("{base}/api/settings")).json(&body).send().await.expect("PUT 失败");
    let status = r.status();
    let v: Value = r.json().await.unwrap_or_else(|_| json!({"_raw": "不是 JSON"}));
    (status, v)
}

async fn post_json(base: &str, path: &str, body: Value) -> (reqwest::StatusCode, Value) {
    let r = reqwest::Client::new().post(format!("{base}{path}")).json(&body).send().await.expect("POST 失败");
    let status = r.status();
    (status, r.json().await.unwrap_or_else(|_| json!({ "_raw": "不是 JSON" })))
}

async fn get(base: &str, path: &str) -> (reqwest::StatusCode, String) {
    let r = reqwest::Client::new().get(format!("{base}{path}")).send().await.expect("GET 失败");
    (r.status(), r.text().await.unwrap_or_default())
}

#[tokio::test]
async fn settings_api_defaults_patching_and_locking() {
    let d = db::open_memory().unwrap();
    let data_dir = std::env::temp_dir().join(format!("iwrt-settings-test-{}", std::process::id()));
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: data_dir.clone(),
        iwrt_download_base: "https://downloads.immortalwrt.org".into(),
        // OpenWrt 源指向黑洞端口：这一文件的 source-test 断言要离线跑，
        // 且"连不上"正是现场最常见的那条分支
        owrt_download_base: "http://127.0.0.1:9".into(),
        auto_refresh: true,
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
        owrt_common_packages: String::new(),
        ssh: SshConfig { host: String::new(), port: 22, user: String::new(), password: String::new(), connect_timeout_secs: 15 },
    };
    let runtime = Arc::new(Runtime::with_cfg(cfg.clone()));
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

    // ── 1. settings 表是空的 → GET 给代码默认值 ─────────────────────────
    let (status, raw) = get(&base, "/api/settings").await;
    assert_eq!(status, reqwest::StatusCode::OK, "{raw}");
    let s: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(s["builder_mode"], "local");
    assert_eq!(s["ib_max_gb"], 20);
    assert_eq!(s["refresh_interval_hours"], 6);
    assert_eq!(s["build_jobs"], Value::Null, "默认按 nproc");
    assert_eq!(s["locked"], false);
    assert_eq!(s["ssh"]["password_set"], false);
    // 只读派生路径在，数据目录本身**不在**（决策：app.db 住在数据目录里，先有鸡先有蛋）
    assert_eq!(s["workdir"], cfg.workdir);
    assert_eq!(s["ib_cache_dir"], cfg.ib_cache_dir);
    assert!(!s.as_object().unwrap().contains_key("data_dir"), "GET 不得回显数据目录：{s}");
    // 范围与后果文案由后端 limits 回显（前端不硬编码，避免两边漂移）
    assert_eq!(s["limits"]["build_jobs"]["max"], 64);
    assert!(s["limits"]["keep_build_artifacts"]["hint"].as_str().unwrap().contains('0'), "设 0 的后果要写清楚");

    // ── 1b. 两个下载源：只读回显 + 逐源测试连接 ──────────────────────
    let srcs = s["sources"].as_array().unwrap().clone();
    assert_eq!(srcs.len(), 2, "设置页要同时列出两个源：{srcs:?}");
    assert_eq!(srcs[0]["source"], "immortalwrt");
    assert_eq!(srcs[0]["label"], "ImmortalWrt");
    assert_eq!(srcs[0]["env_key"], "IWRT_DOWNLOAD_BASE", "要告诉用户去哪儿改");
    assert_eq!(srcs[0]["base_url"], cfg.iwrt_download_base);
    assert_eq!(srcs[1]["env_key"], "OWRT_DOWNLOAD_BASE");
    assert_eq!(srcs[1]["base_url"], cfg.owrt_download_base);
    assert!(srcs.iter().all(|x| x["read_only"] == true), "两行都必须标成只读：{srcs:?}");
    assert_eq!(srcs[1]["using_default"], false, "黑洞地址不等于内置默认，界面要显示「来自 .env」：{:#?}", srcs[1]);

    // 测连接：source 乱填 → 400（和别的接口同一口径），带可选值
    let (status, body) = post_json(&base, "/api/settings/source-test", json!({ "source": "debian" })).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["detail"]["allowed"], json!(["immortalwrt", "openwrt"]), "{body}");

    // 连不上**不能 500**：现场最常见的原因是镜像站挂了 / 没出网，
    // 前端要按 code 给方向（换 .env 里的地址、或先别改），而不是弹"服务器错误"
    let (status, body) = post_json(&base, "/api/settings/source-test", json!({ "source": "openwrt" })).await;
    assert_eq!(status, reqwest::StatusCode::OK, "测连不上也应是 200 + ok:false：{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["code"], "upstream_unreachable", "{body}");
    assert_eq!(body["base_url"], cfg.owrt_download_base, "要回显它实际测的是哪个地址：{body}");

    // 想从设置里改下载源 → 明确拒绝（静默忽略会让人以为改动生效了）
    let (status, body) = put(&base, json!({ "download_base": "https://mirror.invalid" })).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains(".env"), "要指出去哪儿改：{body}");
    let (_, raw) = get(&base, "/api/settings").await;
    assert!(raw.contains(&cfg.iwrt_download_base), "拒绝之后原地址不能被改动：{raw}");

    // ── 2. PUT 改 build_jobs → GET 与内存快照都立刻可见 ──────────────────
    let (status, body) = put(&base, json!({"build_jobs": 3})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(body["build_jobs"], 3, "保存成功后原样回新快照");
    assert_eq!(runtime.cfg().build_jobs, Some(3), "下一条构建/体检不用重启就能看到新值");
    let (_, raw) = get(&base, "/api/settings").await;
    assert!(raw.contains("\"build_jobs\":3"), "{raw}");

    // ── 3. PATCH 语义：只发 keep_build_artifacts，其它字段（含口令）不动 ──
    let (status, body) = put(&base, json!({"ssh_host": "10.0.0.9", "ssh_user": "builder", "ssh_password": PW})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(body["ssh"]["password_set"], true);
    let (status, body) = put(&base, json!({"keep_build_artifacts": 4})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(body["keep_build_artifacts"], 4);
    assert_eq!(body["build_jobs"], 3, "没发的字段保持原值");
    assert_eq!(body["ssh"]["password_set"], true, "只改保留数绝不能把口令清了");
    {
        let g = d.lock().await;
        let stored: String = g
            .query_row("SELECT ssh_password FROM settings WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, PW, "库里就是明文（决策如此，界面上写着「明文存储」）");
    }

    // ── 4. GET 不回显明文口令 ────────────────────────────────────────────
    let (_, raw) = get(&base, "/api/settings").await;
    assert!(!raw.contains(PW), "GET 响应里出现明文口令：{raw}");
    assert!(raw.contains("password_mask"), "要有掩码字段：{raw}");

    // ── 5. 显式 null = 恢复代码默认 ─────────────────────────────────────
    let (status, _) = put(&base, json!({"ib_max_gb": 40})).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    let (status, body) = put(&base, json!({"ib_max_gb": null})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(body["ib_max_gb"], 20, "null 要回到代码默认，而不是保持 40 或 0");

    // ── 6. 空 PATCH → 400（前端漏序列化不能变成静默空保存）──────────────
    let (status, body) = put(&base, json!({})).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    // 只带未知字段（如 data_dir）也算空 PATCH
    let (status, _) = put(&base, json!({"data_dir": "/tmp/evil"})).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "data_dir 被忽略后没有任何有效字段");

    // ── 7. 越界：按字段报错 + 失败不落库 ────────────────────────────────
    let (status, body) = put(&base, json!({"keep_build_artifacts": -1, "refresh_interval_hours": 0})).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");
    let mut fields: Vec<&str> = body["error"]["detail"]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["field"].as_str().unwrap_or_default())
        .collect();
    fields.sort_unstable();
    assert_eq!(fields, vec!["keep_build_artifacts", "refresh_interval_hours"], "{body}");
    let hints: String = body["error"]["detail"]["errors"].as_array().unwrap().iter().map(|p| p["message"].as_str().unwrap()).collect();
    assert!(hints.contains("0-200") && hints.contains("1-168"), "要写允许范围与后果：{hints}");
    let (_, raw) = get(&base, "/api/settings").await;
    assert!(raw.contains("\"keep_build_artifacts\":4"), "校验失败绝不能半套落库：{raw}");

    // ── 8. ssh 模式的跨字段校验在**合并后的状态**上做 ────────────────────
    //（host/user 已有值 → 只切模式必须通过；清空后只切模式要当场拦住，
    //  否则每次构建都停在体检，而设置页看起来是"保存成功"的）
    let (status, body) = put(&base, json!({"builder_mode": "ssh"})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "已存的 host/user 要能兜住：{body}");
    assert_eq!(runtime.cfg().builder_mode, BuilderMode::Ssh);
    let (status, body) = put(&base, json!({"builder_mode": "local"})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    // 空串 = 清除（库里存 NULL）：这是「清除」在字符串字段上的表达
    let (status, body) = put(&base, json!({"ssh_host": "", "ssh_user": ""})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(runtime.cfg().ssh.host, "", "空串要真的清掉，而不是把旧地址留着");
    let (status, body) = put(&base, json!({"builder_mode": "ssh"})).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "缺 host/user 切 ssh 必须当场拦住：{body}");
    let fields: Vec<&str> = body["error"]["detail"]["errors"].as_array().unwrap().iter().map(|p| p["field"].as_str().unwrap()).collect();
    assert!(fields.contains(&"ssh_host") && fields.contains(&"ssh_user"), "{body}");
    assert_eq!(runtime.cfg().builder_mode, BuilderMode::Local, "拦下来后模式不能被切过去");
    // 同一个 PATCH 里补齐 host/user → 合并态校验通过（用户不用分两次保存）
    let (status, body) = put(&base, json!({"builder_mode": "ssh", "ssh_host": "10.0.0.9", "ssh_user": "builder"})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(runtime.cfg().builder_mode, BuilderMode::Ssh);
    put(&base, json!({"builder_mode": "local"})).await;

    // ── 9. 有构建在跑：GET locked=true，PUT 409 build_running ────────────
    {
        let g = d.lock().await;
        g.execute(
            "INSERT INTO builds (id, created_at, status, version, target, subtarget, profile_key, spec_json)
             VALUES ('settings-lock-1',1,'running','24.10.7','ath79','generic','p','{}')",
            [],
        )
        .unwrap();
    }
    let (status, raw) = get(&base, "/api/settings").await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(raw.contains("\"locked\":true"), "前端要拿它置灰：{raw}");
    let (status, body) = put(&base, json!({"build_jobs": 8})).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "build_running", "前端按 code 分支，不按文案：{body}");
    assert_eq!(runtime.cfg().build_jobs, Some(3), "被 409 挡掉的修改不能生效");
    {
        let g = d.lock().await;
        g.execute("DELETE FROM builds WHERE id='settings-lock-1'", []).unwrap();
    }
    let (status, body) = put(&base, json!({"build_jobs": 8})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "构建结束后同一请求要能过：{body}");
    assert_eq!(body["locked"], false);

    // ── 10. data_dir 当未知字段忽略（和有效字段混在一起也不炸）───────────
    let (status, body) = put(&base, json!({"data_dir": "/tmp/evil", "ib_max_gb": 30})).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(body["ib_max_gb"], 30);
    assert_eq!(runtime.cfg().data_dir, data_dir, "PUT 里塞 data_dir 绝不能改数据目录");

    // ── 11. 测试连接：连不上是 200 + ok=false（永不 500）─────────────────
    // 127.0.0.1:1 基本必然被拒；本容器没装 sshpass 也算"连不上"，所以断言只看形状。
    let r = reqwest::Client::new()
        .post(format!("{base}/api/settings/ssh-test"))
        .json(&json!({"ssh_host": "127.0.0.1", "ssh_port": 1, "ssh_user": "nobody", "ssh_password": "x", "ssh_connect_timeout_secs": 1}))
        .send()
        .await
        .expect("POST 失败");
    let status = r.status();
    let body: Value = r.json().await.expect("ssh-test 必须回 JSON");
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "端口 1 不该能连上：{body}");
    assert_ne!(body["code"], "ok");
    assert!(!body["message"].as_str().unwrap().is_empty() && !body["fix"].as_str().unwrap().is_empty(), "失败也要给原因与下一步：{body}");
    assert_eq!(body["addr"], "127.0.0.1:1");
}
