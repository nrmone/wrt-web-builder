//! 构建接口的 HTTP 层验证（task-2.7 契约：POST 校验 → 入队 → 列表/详情 → 产物下载）。
//!
//! 这里**不起构建 worker**，所以提交后的构建停在 `queued`：这一层只验接口与落库形状，
//! 真跑一次构建属于 `pipeline_ssh.rs` 与端到端（task-2.9）。
//!
//! 刻意验了四件容易出事的事：
//! 0. `source` 是必填的：不带或不认识都直接 400（不给默认源，否则会静默构建另一源的固件）；
//! 1. 校验不过的请求要给出**按字段的问题清单**，而不是"参数错误"；
//! 2. 提交成功的构建，库里那份 `spec_json` **不能有明文口令**（成功标准 7 的入口就在这里）；
//! 3. 产物下载的 400/404/409/200 四种结果要分得清，且带 `../` 的产物名进不去路径；
//! 4. P1 的接口不能被新路由顶掉；
//! 5. 「必然零产物」的组合（虚拟盘没有 squashfs/ext4 底盘）要在入队之前被打回，不烧一轮真构建。

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use salvo::prelude::*;
use serde_json::{json, Value};

use wrt_web_builder::api;
use wrt_web_builder::app::{set_app, App};
use wrt_web_builder::build::events::BusRegistry;
use wrt_web_builder::build::pipeline::SecretVault;
use wrt_web_builder::build::queue::Wakeup;
use wrt_web_builder::config::{Config, SshConfig};
use wrt_web_builder::db;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::Runtime;

const ID: &str = "24.10.7";
const ROOT_PW: &str = "Adm$in'Pw`1";

fn spec_body() -> Value {
    json!({
        "source": "immortalwrt",
        "version": ID,
        "target": "ath79",
        "subtarget": "generic",
        "profile_key": "8dev_carambola2",
        "hostname": "gw-home",
        "lan_ip": "192.168.1.50",
        "pppoe": { "enabled": true, "username": "isp-user", "password": "ppp$ecret" },
        "root_password": ROOT_PW,
        "packages": []
    })
}

async fn post(base: &str, body: Value) -> (reqwest::StatusCode, Value) {
    let r = reqwest::Client::new().post(format!("{base}/api/builds")).json(&body).send().await.expect("POST 失败");
    let status = r.status();
    let v: Value = r.json().await.unwrap_or_else(|_| json!({"_raw": "不是 JSON"}));
    (status, v)
}

async fn get(base: &str, path: &str) -> (reqwest::StatusCode, String, String) {
    let r = reqwest::Client::new().get(format!("{base}{path}")).send().await.expect("GET 失败");
    let ctype = r.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    (r.status(), ctype, r.text().await.unwrap_or_default())
}

#[tokio::test]
async fn builds_api_validates_enqueues_and_serves_artifacts() {
    let d = db::open_memory().unwrap();
    let data_dir = std::env::temp_dir().join(format!("iwrt-builds-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data_dir);
    let cfg = Config {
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
        builder_mode: wrt_web_builder::config::BuilderMode::Ssh,
        workdir: "/opt/wrtbuilder".into(),
        ib_cache_dir: "/opt/wrtbuilder/ib".into(),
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

    // ── 1. 校验：一次给出全部问题，按字段 ──────────────────────────
    // ── 0. source 必填 ────────────────────────────────────────────
    // 不给默认源是刻意的：默认值会让"在 OpenWrt 页点了构建、实际下载了 ImmortalWrt"
    // 变成一次**成功**的构建，事后只能从产物名前缀反推。
    let (status, body) = post(&base, json!({})).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");
    assert!(body["error"]["message"].as_str().unwrap().contains("source"), "缺 source 要明说：{body}");

    let (status, body) = post(&base, json!({ "source": "debian" })).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["detail"]["allowed"], json!(["immortalwrt", "openwrt"]), "错误要带可选值：{body}");

    let (status, body) = post(&base, json!({ "source": "immortalwrt" })).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");
    let codes: Vec<&str> = body["error"]["detail"]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"required") && codes.contains(&"invalid_version"), "{body}");
    let fields: Vec<&str> = body["error"]["detail"]["errors"].as_array().unwrap().iter().map(|p| p["field"].as_str().unwrap()).collect();
    assert!(fields.contains(&"target") && fields.contains(&"profile_key"), "{body}");

    // PACKAGES 里 `-curl` 在 IB 语法里是"删掉 curl"，必须当场拒（契约：包名不许以 - 开头）
    let mut bad = spec_body();
    bad["packages"] = json!(["-curl"]);
    let (status, body) = post(&base, bad.clone()).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "以 - 开头的包名没拦住：{body}");
    let e = body["error"]["detail"]["errors"].as_array().unwrap().iter().find(|p| p["code"] == "package_starts_with_dash").unwrap_or_else(|| panic!("{}", body.to_string()));
    assert!(e["message"].as_str().unwrap().contains("删掉"), "错误要说清为什么危险：{e}");

    // 包名里的空格会把一条拆成两条
    bad["packages"] = json!(["curl htop"]);
    let (status, body) = post(&base, bad).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["detail"]["errors"].as_array().unwrap().iter().any(|p| p["code"] == "package_name_has_space"), "{body}");

    // 机型不在官方元数据里 → 404，并且要说"先刷新机型列表"
    let (status, body) = post(&base, spec_body()).await;
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "unknown_coordinate");
    assert!(body["error"]["message"].as_str().unwrap().contains("刷新"), "{body}");

    // ── 2. 有这台机型之后：提交成功 ────────────────────────────────
    {
        let g = d.lock().await;
        g.execute(
            "INSERT INTO meta_devices (source,version,target,subtarget,profile_key,model,vendor,default_packages,images,fetched_at)
             VALUES ('immortalwrt',?1,'ath79','generic','8dev_carambola2','Carambola2 8dev','8dev','[\"luci-light\",\"wpad-openssl\"]','[]',1)",
            rusqlite::params![ID],
        )
        .unwrap();
    }
    let (status, body) = post(&base, spec_body()).await;
    assert_eq!(status, reqwest::StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().expect("没返回 id").to_string();
    assert_eq!(body["status"], "queued");
    assert_eq!(body["queue_pos"], 1);
    assert_eq!(body["secret_flags"]["root_password"], true, "要告诉前端'口令收到了但没存'");
    assert!(body["log_url"].as_str().unwrap().ends_with(&format!("/api/builds/{id}/events")), "{body}");

    // 口令只在内存里等流水线取
    assert_eq!(app.secrets.len(), 1, "完整 spec 应留在口令表里等 worker 取一次");

    // ── 3. 库里没有明文（成功标准 7 的入口） ───────────────────────
    {
        let g = d.lock().await;
        let stored: String = g.query_row("SELECT spec_json FROM builds WHERE id=?1", rusqlite::params![id], |r| r.get(0)).unwrap();
        let hash: Option<String> = g.query_row("SELECT root_pw_hash FROM builds WHERE id=?1", rusqlite::params![id], |r| r.get(0)).unwrap();
        assert!(!stored.contains(ROOT_PW), "spec_json 里还有明文 root 口令：{stored}");
        assert!(!stored.contains("ppp$ecret"), "spec_json 里还有明文 PPPoE 口令：{stored}");
        // 非秘密字段要完整留着，否则详情页面没法回填
        assert!(stored.contains("192.168.1.50") && stored.contains("gw-home"), "{stored}");
        assert!(hash.is_none(), "哈希要等构建机算完才有，提交阶段不该有值");
    }

    // ── 4. 列表与详情 ─────────────────────────────────────────────
    // 列表也必须带 source：漏了就 400，而不是把两个源的构建混在一起返回
    let (status, _, text) = get(&base, "/api/builds").await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "不带 source 的列表该 400：{text}");

    let (status, ctype, text) = get(&base, "/api/builds?source=immortalwrt").await;
    assert_eq!(status, reqwest::StatusCode::OK, "{text}");
    assert!(ctype.starts_with("application/json"));
    let list: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(list["count"], 1);
    assert_eq!(list["builds"][0]["id"], id.as_str());
    assert_eq!(list["builds"][0]["queue_position"], 1, "排队名次要在列表里就能显示");
    assert_eq!(list["queue"]["queued"][0]["id"], id.as_str());
    assert!(list["builds"][0].get("err_text").is_some(), "失败原因字段要一直在（现在是 null）");
    assert_eq!(list["source"], "immortalwrt", "列表要说明这是哪一源的构建");

    let (status, _, text) = get(&base, &format!("/api/builds/{id}")).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{text}");
    let detail: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(detail["source"], "immortalwrt", "详情也要带 source，另一页才知道这条不是自己的");
    assert_eq!(detail["status"], "queued");
    assert_eq!(detail["spec"]["pppoe"]["username"], "isp-user");
    assert_eq!(detail["spec"]["pppoe"]["password"], "", "详情接口也不能回吐明文口令：{detail}");
    assert_eq!(detail["spec"]["root_password"], "", "{detail}");
    assert_eq!(detail["secret_flags"]["root_password"], true);
    assert_eq!(detail["artifacts"], json!([]), "还没跑过，产物清单应为空");
    assert_eq!(detail["event_count"], 0);

    let (status, _, text) = get(&base, "/api/builds/nope").await;
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["error"]["code"], "build_not_found");

    // ── 5. 产物下载：400 / 404 / 409 / 200 ─────────────────────────
    let name = "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin";
    let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    // 路径穿越：先被名字白名单挡掉，压根不拼路径
    let (status, _, _) = get(&base, &format!("/api/builds/{id}/artifacts/..%2f..%2f..%2fetc%2fpasswd")).await;
    assert!(status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::NOT_FOUND, "穿越名不该被当普通产物：{status}");

    // 清单里没有 → 404
    let (status, _, text) = get(&base, &format!("/api/builds/{id}/artifacts/{name}")).await;
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{text}");

    // 有记录但没产出（present=0）→ 409，文案要说明"没产出不能下载"
    async fn ins(d: &db::Db, id: &str, present: i64, sha: &str, kept: i64) {
        let g = d.lock().await;
        g.execute("UPDATE builds SET artifacts_kept=?2 WHERE id=?1", rusqlite::params![id, kept]).unwrap();
        g.execute(
            "INSERT OR REPLACE INTO artifacts (build_id,name,kind,filesystem,size,sha256,path,present) VALUES (?1,?2,'sysupgrade','squashfs',3,?3,'/x',?4)",
            rusqlite::params![id, name_owned(), sha, present],
        )
        .unwrap();
    }
    fn name_owned() -> String {
        // 闭包借不到外面那个 name，这里重新拼一次（同一个常量串）
        "immortalwrt-24.10.7-ath79-generic-8dev_carambola2-squashfs-sysupgrade.bin".to_string()
    }
    ins(&d, &id, 0, sha, 1).await;
    let (status, _, text) = get(&base, &format!("/api/builds/{id}/artifacts/{name}")).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT, "{text}");
    assert!(text.contains("没有产出"), "{text}");

    // present=1 但本地文件不在（保留策略清过）→ 409 + "已清理"
    ins(&d, &id, 1, sha, 0).await;
    let (status, _, text) = get(&base, &format!("/api/builds/{id}/artifacts/{name}")).await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT, "{text}");
    assert!(text.contains("清理"), "{text}");

    // present=1 + 文件在 → 200，字节与 sha256 头一致
    let dir = data_dir.join("builds").join(&id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), b"abc").unwrap();
    ins(&d, &id, 1, sha, 1).await;
    let r = reqwest::Client::new().get(format!("{base}/api/builds/{id}/artifacts/{name}")).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    assert_eq!(r.headers().get("x-sha256").and_then(|v| v.to_str().ok()), Some(sha));
    assert_eq!(r.headers().get("x-artifact-size").and_then(|v| v.to_str().ok()), Some("3"));
    assert!(r.headers().get(reqwest::header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()).unwrap().contains(name), "要带下载文件名");
    let bytes = r.bytes().await.unwrap();
    assert_eq!(&bytes[..], b"abc");
    // 与 sha256sum -c 对得上
    assert_eq!(sha256_of(&bytes), sha);

    // ── 6. P1 接口没被顶掉 ────────────────────────────────────────
    for p in ["/api/health", "/api/recipes?source=immortalwrt", "/api/versions?source=immortalwrt"] {
        let (status, ctype, text) = get(&base, p).await;
        assert_eq!(status, reqwest::StatusCode::OK, "{p} 被顶掉了：{text}");
        assert!(ctype.starts_with("application/json"), "{p} → {ctype}");
    }
    let (status, _, _) = get(&base, "/api/definitely-not-here").await;
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND);

    // ── 7. 离线复现 2026-12-04 线上现场（构建 b20261204-102121-a8717d）──────
    // x86/64/generic 只勾 `grub_efi` + `vmdk`、`partsize=512`，squashfs / ext4 两档底盘都没勾。
    // 这种组合必然零产物（combined / ISO / 虚拟盘都从 root.<fs> 派生）而 `make image` 退出码 0 ——
    // 当时页面显示「校验通过」、构建报 succeeded、产物只剩 kernel.bin。现在必须在**入队之前**打回。
    {
        let g = d.lock().await;
        g.execute(
            "INSERT INTO meta_devices (source,version,target,subtarget,profile_key,model,vendor,default_packages,images,fetched_at)
             VALUES ('immortalwrt','25.12.2','x86','64','generic','Generic x86-64','','[]','[]',1)",
            rusqlite::params![],
        )
        .unwrap();
    }
    let incident = json!({
        "source": "immortalwrt", "version": "25.12.2", "target": "x86", "subtarget": "64", "profile_key": "generic",
        "image_formats": {
            "grub_images": false, "grub_efi_images": true,
            "iso_images": false, "qcow2_images": false, "vdi_images": false,
            "vmdk_images": true, "vhdx_images": false,
            "target_rootfs_squashfs": false, "target_rootfs_ext4fs": false, "target_rootfs_targz": false,
            "target_rootfs_partsizes": 512
        }
    });
    let (status, body) = post(&base, incident.clone()).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "vmdk 无底盘必须提交时打回：{body}");
    assert_eq!(body["error"]["code"], "invalid_request");
    let errs = body["error"]["detail"]["errors"].as_array().unwrap_or_else(|| panic!("{body}"));
    let hit = errs.iter().find(|p| p["code"] == "image_format_needs_rootfs").unwrap_or_else(|| panic!("缺底盘错误：{body}"));
    assert_eq!(hit["field"], "image_formats.rootfs", "挂在「镜像格式」分组下");
    let msg = hit["message"].as_str().unwrap();
    for frag in ["squashfs", "ext4", "rootfs.tar.gz"] {
        assert!(msg.contains(frag), "message 要点名 squashfs / ext4 / targz 的边界：{msg}");
    }
    // 拦在入队之前：列表仍只有前面那一条 queued
    let (status, _, text) = get(&base, "/api/builds?source=immortalwrt").await;
    assert_eq!(status, reqwest::StatusCode::OK, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["count"], 1, "校验不过的 spec 不得入队：{text}");

    // 同一份补上 `target_rootfs_ext4fs=true` → 校验层通过（这个测试不起 worker，停在 queued 不会真跑）
    let mut fixed = incident;
    fixed["image_formats"]["target_rootfs_ext4fs"] = json!(true);
    let (status, body) = post(&base, fixed).await;
    assert_eq!(status, reqwest::StatusCode::CREATED, "补上 ext4 底盘就该通过校验：{body}");

    let _ = std::fs::remove_dir_all(&data_dir);
    let _: Option<PathBuf> = None;
}

fn sha256_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut s = String::new();
    for b in Sha256::digest(bytes) {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}
