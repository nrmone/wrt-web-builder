//! 配方存取与 apply 的集成测试。
//!
//! 全部走内存 SQLite + 预置元数据，**不碰网络**：`download_base` 指向黑洞端口，
//! 一旦哪天代码改成"该走缓存的时候去联网"，测试会立刻以 upstream_unreachable 失败，
//! 而不是悄悄在 CI 里多打官方站。
//!
//! 覆盖 内部需求记录 01 §5.3 的失效情形：版本被补丁版顶掉 / 系列整体淘汰 / subtarget 没了 /
//! 机型改名下架 / 可选包不存在；外加"配方里绝不存明文密码"这条硬约束。

use std::sync::{Arc, OnceLock};

use rusqlite::params;
use serde_json::{json, Value};

use wrt_web_builder::api::recipes;
use wrt_web_builder::config::{Config, Source};
use wrt_web_builder::db::{self, now_ts, Db};
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::Runtime;
use wrt_web_builder::spec::{BuildSpec, Pppoe};

const VER: &str = "24.10.7";
const OTHER_SERIES: &str = "25.12.2";

fn base_config() -> Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(Config::from_env).clone()
}

/// 预置好"官方元数据已在库里"的状态，让 apply 全程命中缓存
async fn seeded() -> (MetaService, Db) {
    let mut cfg = base_config();
    // 黑洞端口：任何真联网尝试都会立刻失败并被断言捕获。
    // 两个源都要指到黑洞 —— 只挡一个的话，另一页的代码路径会真的去打官方站，
    // 测试就从"几秒"变成"看网络脸色"，而且哪天误联网也不会被发现。
    cfg.iwrt_download_base = "http://127.0.0.1:9".into();
    cfg.owrt_download_base = "http://127.0.0.1:9".into();

    let db = db::open_memory().expect("内存库创建失败");
    let ts = now_ts();
    {
        let c = db.lock().await;
        c.execute(
            "INSERT INTO meta_versions(source,channel,display,version_number,series,base_url,fetched_at)
             VALUES('immortalwrt','release',?1,?1,'24.10',?2,?3)",
            params![VER, "https://example.invalid/releases/24.10.7", ts],
        )
        .unwrap();
        c.execute(
            "INSERT INTO meta_versions(source,channel,display,version_number,series,base_url,fetched_at)
             VALUES('immortalwrt','release',?1,?1,'25.12',?2,?3)",
            params![OTHER_SERIES, "https://example.invalid/releases/25.12.2", ts],
        )
        .unwrap();
        // target 表里只有 ath79/generic，arch 也已回填（apply 用它决定查哪个包的索引）
        c.execute(
            "INSERT INTO meta_targets(source,version,target,subtarget,arch_packages,profile_count,fetched_at)
             VALUES('immortalwrt',?1,'ath79','generic','mips_24kc',1,?2)",
            params![VER, ts],
        )
        .unwrap();
        // 机型行：存在 8dev_carambola2；"no_such_router_v9" 故意不插
        c.execute(
             "INSERT INTO meta_devices(source,version,target,subtarget,profile_key,model,vendor,arch_packages,
                                      default_packages,search_blob,fetched_at)
             VALUES('immortalwrt',?1,'ath79','generic','8dev_carambola2','Carambola2','8devices','mips_24kc','[\"luci\"]','8dev_carambola2 carambola2 8devices',?2)",
            params![VER, ts],
        )
        .unwrap();
        // 包索引：curl / luci 存在，no-such-pkg-zz 故意不插
        for (name, ver) in [("curl", "8.9.0-r1"), ("luci", "25.1-r1")] {
            c.execute(
                "INSERT INTO meta_packages(source,version,arch,feed,name,version_str) VALUES('immortalwrt',?1,'mips_24kc','packages',?2,?3)",
                params![VER, name, ver],
            )
            .unwrap();
        }
    }
    (MetaService::new(Arc::new(Runtime::with_cfg(cfg)), db.clone()), db)
}

fn spec() -> BuildSpec {
    BuildSpec {
        version: VER.into(),
        target: "ath79".into(),
        subtarget: "generic".into(),
        profile_key: "8dev_carambola2".into(),
        packages: vec!["curl".into()],
        ..Default::default()
    }
}

#[tokio::test]
async fn crud_roundtrip_and_name_conflict() {
    let (_meta, db) = seeded().await;

    let created = recipes::create_recipe(&db, Source::Immortalwrt, "家用 AP", "客厅", &spec(), false).await.unwrap();
    assert_eq!(created.name, "家用 AP");
    assert_eq!(created.version, VER);
    assert_eq!(created.last_used_at, None);

    // 重名默认 409，并把已存在的 id 带回去让前端弹"是否覆盖"
    let dup = recipes::create_recipe(&db, Source::Immortalwrt, "家用 AP", "另一份", &spec(), false).await.unwrap_err();
    assert_eq!(dup.code(), "recipe_name_conflict");
    assert_eq!(dup.to_json()["error"]["detail"]["existing_id"], created.id);

    // overwrite=true 走更新，id 不变（历史构建引用的还是同一条配方）
    let overwritten = recipes::create_recipe(&db, Source::Immortalwrt, "家用 AP", "改过备注", &spec(), true).await.unwrap();
    assert_eq!(overwritten.id, created.id);
    assert_eq!(overwritten.note, "改过备注");

    let listed = recipes::list_recipes(&db, Source::Immortalwrt).await.unwrap();
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["recipes"][0]["id"], created.id);

    let renamed = recipes::update_recipe(&db, &created.id, Some("客厅 AP"), None, None).await.unwrap();
    assert_eq!(renamed.name, "客厅 AP");
    // 没动的字段不能被写空
    assert_eq!(renamed.note, "改过备注");
    assert_eq!(renamed.spec["profile_key"], "8dev_carambola2");

    recipes::delete_recipe(&db, &created.id).await.unwrap();
    let gone = recipes::get_recipe(&db, &created.id).await.unwrap_err();
    assert_eq!(gone.code(), "recipe_not_found");
    assert_eq!(recipes::delete_recipe(&db, "不存在的 id").await.unwrap_err().code(), "recipe_not_found");
}

#[tokio::test]
async fn spec_with_errors_is_refused_at_save_time() {
    let (_meta, db) = seeded().await;
    let mut bad = spec();
    bad.profile_key.clear();
    bad.lan_ip = "192.168.1.256".into();
    let err = recipes::create_recipe(&db, Source::Immortalwrt, "坏的", "", &bad, false).await.unwrap_err();
    assert_eq!(err.code(), "invalid_request");
    // 错误要一次列全，前端才能同时标红两个输入框
    let errors = err.to_json()["error"]["detail"]["errors"].as_array().unwrap().clone();
    let fields: Vec<String> = errors.iter().map(|e| e["field"].as_str().unwrap().to_string()).collect();
    assert!(fields.contains(&"profile_key".to_string()) && fields.contains(&"lan_ip".to_string()), "{fields:?}");
}

#[tokio::test]
async fn stored_recipe_never_contains_plaintext_secrets() {
    let (_meta, db) = seeded().await;
    let mut s = spec();
    s.pppoe = Pppoe { enabled: true, username: "user@isp".into(), password: "ppp0-password".into() };
    s.root_password = "root-secret".into();

    let saved = recipes::create_recipe(&db, Source::Immortalwrt, "带密码的", "", &s, false).await.unwrap();
    let got = recipes::get_recipe(&db, &saved.id).await.unwrap();
    let blob = got.spec.to_string();
    for secret in ["ppp0-password", "root-secret"] {
        assert!(!blob.contains(secret), "配方里出现了明文 {secret}");
    }
    // 非敏感项必须原样留着，否则"套用配方"等于重填一遍
    assert_eq!(got.spec["pppoe"]["username"], "user@isp");
    assert_eq!(got.spec["pppoe"]["enabled"], true);

    // "原本填过哪些"要记下来，apply 时才知道该提醒补什么
    assert_eq!(got.secret_flags, json!({"pppoe_password": true, "root_password": true}));

    // apply 返回给前端的 spec 同样不能有密码
    let applied = recipes::apply_recipe(&_meta, &db, &saved.id).await.unwrap();
    assert!(!applied.to_string().contains("ppp0-password"));
    assert!(!applied.to_string().contains("root-secret"));
    let codes: Vec<&str> = applied["warnings"].as_array().unwrap().iter().map(|w| w["code"].as_str().unwrap()).collect();
    assert!(codes.contains(&"secrets_not_stored"), "{codes:?}");
}

#[tokio::test]
async fn apply_upgrades_stale_patch_within_same_series() {
    let (meta, db) = seeded().await;
    let mut s = spec();
    s.version = "24.10.6".into(); // 已被 24.10.7 顶掉，不在下拉里
    let r = recipes::create_recipe(&db, Source::Immortalwrt, "旧补丁", "", &s, false).await.unwrap();

    let out = recipes::apply_recipe(&meta, &db, &r.id).await.unwrap();
    assert_eq!(out["resolved_version"], VER);
    let w = &out["warnings"][0];
    assert_eq!(w["code"], "version_upgraded");
    assert!(w["message"].as_str().unwrap().contains("24.10.6"));
    // 回填给表单的 spec 必须已经是升级后的版本，否则用户点构建又打回原形
    assert_eq!(out["spec"]["version"], VER);
    // apply 要留下使用时间痕迹
    let after = recipes::get_recipe(&db, &r.id).await.unwrap();
    assert!(after.last_used_at.is_some());
}

#[tokio::test]
async fn apply_rejects_retired_series() {
    let (meta, db) = seeded().await;
    let mut s = spec();
    s.version = "23.05.7".into(); // 整个系列都不再支持
    let r = recipes::create_recipe(&db, Source::Immortalwrt, "淘汰系列", "", &s, false).await.unwrap();

    let err = recipes::apply_recipe(&meta, &db, &r.id).await.unwrap_err();
    assert_eq!(err.code(), "unknown_coordinate");
    // 文案里要带上原版本与系列名，用户才知道不是自己填错了
    assert!(err.message().contains("23.05.7") && err.message().contains("23.05"), "{}", err.message());
}

/// 两源共库之后最容易出的错：把"配方"当成全局唯一的一份。
/// 两边版本号完全相同（都有 24.10.7），不分源就会出现
/// 「OpenWrt 页存『家用 AP』被 ImmortalWrt 页那条挡掉（409）」
/// 或者「在 OpenWrt 页套用 ImmortalWrt 的配方，坐标看着全在，构建时才挂在包上」。
#[tokio::test]
async fn recipes_are_isolated_per_source() {
    let (meta, db) = seeded().await;

    // 同名在两个源各自成立（唯一约束是 (source,name)）
    let iwrt = recipes::create_recipe(&db, Source::Immortalwrt, "家用 AP", "", &spec(), false).await.unwrap();
    let owrt = recipes::create_recipe(&db, Source::Openwrt, "家用 AP", "", &spec(), false).await.unwrap();
    assert_ne!(iwrt.id, owrt.id, "另一源的同名配方不该被当成同一条");
    assert_eq!(iwrt.source, "immortalwrt");
    assert_eq!(owrt.source, "openwrt");

    // 同一个源内重名仍然 409，并把是哪一源的告诉前端
    let dup = recipes::create_recipe(&db, Source::Immortalwrt, "家用 AP", "", &spec(), false)
        .await
        .unwrap_err();
    assert_eq!(dup.code(), "recipe_name_conflict");
    assert_eq!(dup.to_json()["error"]["detail"]["source"], "immortalwrt");

    // 列表按源过滤：另一页不该看到这里的配方
    assert_eq!(recipes::list_recipes(&db, Source::Immortalwrt).await.unwrap()["count"], 1);
    assert_eq!(recipes::list_recipes(&db, Source::Openwrt).await.unwrap()["count"], 1);

    // apply 按**配方自己的源**校验：预置的元数据只有 ImmortalWrt 那份，
    // 所以 OpenWrt 那条必须报"版本不在列表里"，不能因为另一源有 24.10.7 就判它有效。
    let err = recipes::apply_recipe(&meta, &db, &owrt.id).await.unwrap_err();
    assert_eq!(err.code(), "unknown_coordinate", "{}", err.message());
    assert!(err.message().contains("24.10.7"), "{}", err.message());
    // 同源的这条则照常通过（证明不是"所有 apply 都坏了"）
    let ok = recipes::apply_recipe(&meta, &db, &iwrt.id).await.unwrap();
    assert_eq!(ok["resolved_version"], VER);
    assert_eq!(ok["source"], "immortalwrt");
}

#[tokio::test]
async fn apply_reports_missing_scope_profile_and_packages() {
    let (meta, db) = seeded().await;

    // ① subtarget 没了
    let mut s = spec();
    s.subtarget = "nope".into();
    let r = recipes::create_recipe(&db, Source::Immortalwrt, "缺 subtarget", "", &s, false).await.unwrap();
    let out = recipes::apply_recipe(&meta, &db, &r.id).await.unwrap();
    assert_eq!(out["missing"]["scope"]["subtarget"], "nope");
    assert!(has_warning(&out, "scope_missing"), "{out}");

    // ② 机型改名/下架
    let mut s = spec();
    s.profile_key = "no_such_router_v9".into();
    let r = recipes::create_recipe(&db, Source::Immortalwrt, "缺机型", "", &s, false).await.unwrap();
    let out = recipes::apply_recipe(&meta, &db, &r.id).await.unwrap();
    assert_eq!(out["missing"]["profile"], "no_such_router_v9");
    assert!(has_warning(&out, "profile_missing"), "{out}");

    // ③ 可选包不存在（只列真正缺的那个，别把用户填对的包一起报）
    let mut s = spec();
    s.packages = vec!["curl".into(), "no-such-pkg-zz".into()];
    let r = recipes::create_recipe(&db, Source::Immortalwrt, "缺包", "", &s, false).await.unwrap();
    let out = recipes::apply_recipe(&meta, &db, &r.id).await.unwrap();
    assert_eq!(out["missing"]["packages"], json!(["no-such-pkg-zz"]));
    assert!(has_warning(&out, "packages_missing"), "{out}");

    // ④ 全都在 → 不该有任何 missing
    let r = recipes::create_recipe(&db, Source::Immortalwrt, "都齐全", "", &spec(), false).await.unwrap();
    let out = recipes::apply_recipe(&meta, &db, &r.id).await.unwrap();
    assert_eq!(out["missing"]["scope"], Value::Null);
    assert_eq!(out["missing"]["profile"], Value::Null);
    assert_eq!(out["missing"]["packages"], json!([]));
}

fn has_warning(out: &Value, code: &str) -> bool {
    out["warnings"]
        .as_array()
        .map(|ws| ws.iter().any(|w| w["code"] == code))
        .unwrap_or(false)
}
