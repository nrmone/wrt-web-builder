//! 两个源共用同一套 meta 表时的**隔离**测试（桩官方站，不碰网络）。
//!
//! 为什么值得起一个真 HTTP 桩：`MetaService` 的所有查询都是"库里没有就去抓"，
//! 只测 SQL 的话看不到"抓回来的两份同名数据会不会互相覆盖"。
//! 这里让两个 base 指向同一个桩站的两个不同前缀，内容故意做成"版本号相同、其余全不同"
//! （这正是 24.10.7 在 ImmortalWrt 与 OpenWrt 上的真实关系）：
//! 一旦哪天 `source` 参数在某条路径上丢了，这里会以"某个源的机型数/包名/出厂包不对"失败，
//! 而不是等前端在 OpenWrt 页上看到 ImmortalWrt 的数据。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

use rusqlite::params;

use wrt_web_builder::config::{Config, Source};
use wrt_web_builder::db;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::Runtime;

const VER: &str = "24.10.7";

/// 桩官方站：`/{iwrt|owrt}/<官方路径>`。返回 `(base_iwrt, base_owrt)`。
fn stub_upstream() -> (String, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("桩站起不来");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { continue };
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (status, body, ctype) = route(&path);
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes());
            let _ = sock.shutdown(std::net::Shutdown::Both);
        }
    });
    (format!("http://{addr}/iwrt"), format!("http://{addr}/owrt"))
}

fn listing(items: &[&str]) -> String {
    let mut s = String::from("<html><pre>");
    for it in items {
        s.push_str(&format!("<a href=\"{it}/\">{it}</a>/\n"));
    }
    s.push_str("</pre></html>");
    s
}

/// ImmortalWrt 那份：1 个 target、出厂包含 luci、特有包 wpad-openssl 是 2.10-r1
fn iwrt(path: &str) -> Option<(u16, String, &'static str)> {
    let body = match path {
        "/releases/" => listing(&["24.10.7", "snapshots"]),
        "/releases/24.10.7/targets/" => listing(&["ath79"]),
        "/releases/24.10.7/targets/ath79/" => listing(&["generic"]),
        "/releases/24.10.7/targets/ath79/generic/profiles.json" => r#"{
            "version_number":"24.10.7","version_code":"24.10.7-r1",
            "arch_packages":"mips_24kc","target":"ath79",
            "default_packages":["luci","default-settings-chn"],
            "profiles":{
              "default":{"image_prefix":""},
              "router_a":{"image_prefix":"immortalwrt-router_a","device_packages":["wpad-openssl"],
                "titles":[{"vendor":"VendorA","model":"Router A"}],"images":[]}
            }
        }"#
        .to_string(),
        "/releases/24.10.7/packages/mips_24kc/" => listing(&["base"]),
        "/releases/24.10.7/packages/mips_24kc/base/Packages.manifest" => {
            "Package: wpad-openssl\nVersion: 2.10-r1\n\nPackage: luci\nVersion: 25.1-r1\n".to_string()
        }
        // 机型专属仓库（`autocore` 这类只在这里，feed 里没有）
        "/releases/24.10.7/targets/ath79/generic/packages/Packages.manifest" => {
            "Package: autocore\nVersion: 1-r1\n".to_string()
        }
        // 内核模块仓库：故意把**旧内核**排在字典序最大位（'6' > '1'，所以 `6.6.159-1` > `6.12.103-…`）。
        // 挑错目录的后果很具体：界面会说 `kmod-nft-fullcone` 不存在（它只在 6.12 那个目录里），
        // 而把 `kmod-only-on-old-kernel` 说成存在 —— 与真实构建结果正好相反。
        "/releases/24.10.7/targets/ath79/generic/kmods/" => listing(&["6.6.159-1", "6.12.103-1-0413601b"]),
        "/releases/24.10.7/targets/ath79/generic/kmods/6.12.103-1-0413601b/Packages.manifest" => {
            "Package: kmod-nft-fullcone\nVersion: 6.12.103-r1\n".to_string()
        }
        "/releases/24.10.7/targets/ath79/generic/kmods/6.6.159-1/Packages.manifest" => {
            "Package: kmod-only-on-old-kernel\nVersion: 6.6.159-r1\n".to_string()
        }
        _ => return Some((404, "not here".into(), "text/plain")),
    };
    let _ = body.len();
    Some(match path.ends_with(".json") {
        true => (200, body, "application/json"),
        false => (200, body, "text/html"),
    })
}

/// OpenWrt 那份：版本号相同，但 target 更多、出厂包不含 luci、wpad-openssl 版本不同
fn owrt(path: &str) -> Option<(u16, String, &'static str)> {
    let body = match path {
        "/releases/" => listing(&["24.10.7", "snapshots"]),
        "/releases/24.10.7/targets/" => listing(&["ath79", "x86"]),
        "/releases/24.10.7/targets/ath79/" => listing(&["generic", "tiny"]),
        "/releases/24.10.7/targets/x86/" => listing(&["64"]),
        "/releases/24.10.7/targets/ath79/generic/profiles.json" => r#"{
            "version_number":"24.10.7","version_code":"24.10.7-r1",
            "arch_packages":"mips_24kc","target":"ath79",
            "default_packages":["ca-bundle"],
            "profiles":{
              "default":{"image_prefix":""},
              "router_a":{"image_prefix":"openwrt-router_a","device_packages":[],
                "titles":[{"vendor":"VendorA","model":"Router A"}],"images":[]},
              "router_b":{"image_prefix":"openwrt-router_b","device_packages":[],
                "titles":[{"vendor":"VendorB","model":"Router B"}],"images":[]}
            }
        }"#
        .to_string(),
        "/releases/24.10.7/packages/mips_24kc/" => listing(&["base"]),
        "/releases/24.10.7/packages/mips_24kc/base/Packages.manifest" => {
            "Package: wpad-openssl\nVersion: 2.11-r1\n\nPackage: owrt-only-pkg\nVersion: 1.0-r1\n".to_string()
        }
        _ => return Some((404, "not here".into(), "text/plain")),
    };
    Some(match path.ends_with(".json") {
        true => (200, body, "application/json"),
        false => (200, body, "text/html"),
    })
}

fn route(path: &str) -> (String, String, &'static str) {
    // 请求行里的路径以 / 开头（`GET /iwrt/releases/ HTTP/1.1`），先剥掉再分前缀
    let (src, rest) = match path.trim_start_matches('/').split_once('/') {
        Some(("iwrt", rest)) => (Source::Immortalwrt, format!("/{rest}")),
        Some(("owrt", rest)) => (Source::Openwrt, format!("/{rest}")),
        _ => return ("404 Not Found".into(), "no such prefix".into(), "text/plain"),
    };
    let (code, body, ctype) = match src {
        Source::Immortalwrt => iwrt(&rest),
        Source::Openwrt => owrt(&rest),
    }
    .unwrap_or((404, "missing".into(), "text/plain"));
    let reason = if code == 200 { "OK" } else { "Not Found" };
    (format!("{code} {reason}"), body, ctype)
}

async fn seeded() -> (MetaService, db::Db) {
    let (iwrt_base, owrt_base) = stub_upstream();
    let mut cfg = Config::from_env();
    cfg.iwrt_download_base = iwrt_base;
    cfg.owrt_download_base = owrt_base;
    let db = db::open_memory().expect("内存库");
    (MetaService::new(Arc::new(Runtime::with_cfg(cfg)), db.clone()), db)
}

/// 五张表都以 source 打头，同版本号可以在两个源各存一份。
/// 这条测试盯的是最贵的一种回归：抓取路径丢了 source，
/// 页面照样能开，但两页看到的是同一个站的机型与包。
#[tokio::test]
async fn both_sources_keep_their_own_rows_for_the_same_version() {
    let (meta, db) = seeded().await;

    for s in Source::ALL {
        meta.refresh_versions(s).await.expect("刷版本失败");
        meta.refresh_targets(s, VER).await.expect("刷 target 失败");
        meta.ensure_profiles(s, VER, "ath79", "generic").await.expect("抓 profiles 失败");
        let arch = meta.arch_for(s, VER, "ath79", "generic").await.expect("arch 该拿得到");
        assert_eq!(arch, "mips_24kc", "{:?} 的 arch", s);
        meta.ensure_pkg_index(s, VER, &arch, false).await.expect("建包索引失败");
    }

    // meta_versions：同一个 24.10.7 在两个源各一行，base_url 不同
    let rows: Vec<(String, String)> = {
        let c = db.lock().await;
        let mut stmt = c
            .prepare("SELECT source, base_url FROM meta_versions WHERE version_number=?1 ORDER BY source")
            .unwrap();
        stmt.query_map(params![VER], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    };
    assert_eq!(rows.len(), 2, "同版本号必须能在两个源各存一行：{rows:?}");
    assert_ne!(rows[0].1, rows[1].1, "两行的 base_url 该分别指向各自的站：{rows:?}");

    // meta_targets：各源只数自己的行（桩站故意给不同的 target 数）
    let per = async |s: Source| -> i64 {
        let c = db.lock().await;
        c.query_row(
            "SELECT COUNT(*) FROM meta_targets WHERE source=?1 AND version=?2",
            params![s.slug(), VER],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(per(Source::Immortalwrt).await, 1, "ImmortalWrt 桩站只有 ath79/generic");
    assert_eq!(per(Source::Openwrt).await, 3, "OpenWrt 桩站有 ath79 的 generic 与 tiny，还有 x86/64");

    // meta_devices：两个源同名机型的 image_prefix 不同（这是"数据来自哪个站"最直接的证据）
    let prefixes: Vec<String> = {
        let c = db.lock().await;
        let mut stmt = c
            .prepare("SELECT source, image_prefix FROM meta_devices WHERE version=?1 AND profile_key='router_a' ORDER BY source")
            .unwrap();
        stmt.query_map(params![VER], |r| Ok(format!("{}={}", r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    };
    assert_eq!(
        prefixes,
        vec!["immortalwrt=immortalwrt-router_a".to_string(), "openwrt=openwrt-router_a".to_string()],
        "同一 profile_key 在两个源的 image_prefix 不同，这是「数据来自哪个站」最直接的证据：{prefixes:?}"
    );

    // 出厂包按源取：ImmortalWrt 含 luci，OpenWrt 不含（实测就是这样的差别）
    let iwrt_factory = meta.factory_packages(Source::Immortalwrt, VER, "ath79", "generic").await;
    let owrt_factory = meta.factory_packages(Source::Openwrt, VER, "ath79", "generic").await;
    assert!(iwrt_factory.iter().any(|p| p == "luci"), "ImmortalWrt 出厂包该有 luci：{iwrt_factory:?}");
    assert!(!owrt_factory.iter().any(|p| p == "luci"), "OpenWrt 出厂包不该有 luci：{owrt_factory:?}");

    // 包存在性按源判：ImmortalWrt 有 wpad-openssl、没有 owrt-only-pkg；OpenWrt 反过来
    let iwrt_missing = meta
        .packages_exist(Source::Immortalwrt, VER, "mips_24kc", "ath79", "generic", &["wpad-openssl".into(), "owrt-only-pkg".into()])
        .await
        .unwrap();
    assert_eq!(iwrt_missing.as_deref(), Some(&["owrt-only-pkg".to_string()][..]), "ImmortalWrt 索引里没有 owrt-only-pkg：{iwrt_missing:?}");
    let owrt_missing = meta
        .packages_exist(Source::Openwrt, VER, "mips_24kc", "ath79", "generic", &["wpad-openssl".into(), "owrt-only-pkg".into()])
        .await
        .unwrap();
    assert_eq!(owrt_missing.as_deref(), Some(&Vec::<String>::new()[..]), "OpenWrt 两个都在：{owrt_missing:?}");

    // 搜索结果按源：同名包的版本号两边不同（实测 wpad-openssl 就是 2.10-r1 vs 2.11-r1）
    let found = async |s: Source| -> String {
        let v = meta.search_packages(s, VER, "mips_24kc", "ath79", "generic", "wpad-openssl", 5, &[]).await.unwrap();
        v["packages"][0]["version"].as_str().unwrap_or_else(|| panic!("搜索结果里没有 version 字段：{v}")).to_string()
    };
    assert_eq!(found(Source::Immortalwrt).await, "2.10-r1", "ImmortalWrt 的 wpad-openssl 版本");
    assert_eq!(found(Source::Openwrt).await, "2.11-r1", "OpenWrt 的同名包版本不同，索引必须分开存");

    // 刷一个源不能删掉另一个源的行
    meta.refresh_versions(Source::Immortalwrt).await.expect("重刷 ImmortalWrt");
    let owrt_versions: i64 = {
        let c = db.lock().await;
        c.query_row("SELECT COUNT(*) FROM meta_versions WHERE source='openwrt'", [], |r| r.get(0)).unwrap()
    };
    assert_eq!(owrt_versions, 2, "刷 ImmortalWrt 把 OpenWrt 的版本行删了：{owrt_versions}");
}

/// 一个源的抓取失败不能污染另一个源（桩站只给了两个前缀，第三个前缀必然 404）。
/// 现场表现为"OpenWrt 站挂了，ImmortalWrt 页也跟着停在旧数据上"。
#[tokio::test]
async fn one_sources_failure_leaves_the_other_intact() {
    let (meta, db) = seeded().await;
    meta.refresh_versions(Source::Immortalwrt).await.expect("ImmortalWrt 该抓成功");
    meta.refresh_targets(Source::Immortalwrt, VER).await.expect("target 该抓成功");

    // 只刷 OpenWrt 的一个不存在的版本：必定失败，但不能动 ImmortalWrt 已有的数据
    let err = meta.refresh_targets(Source::Openwrt, "99.99.9").await.unwrap_err();
    assert!(matches!(err.code(), "upstream_not_found" | "upstream_unreachable" | "upstream_parse"), "错误码该是抓取类：{}", err.code());

    let iwrt_targets: i64 = {
        let c = db.lock().await;
        c.query_row("SELECT COUNT(*) FROM meta_targets WHERE source='immortalwrt'", [], |r| r.get(0)).unwrap()
    };
    assert_eq!(iwrt_targets, 1, "另一个源的抓取失败不该清掉本源的行：{iwrt_targets}");
}

/// 机型专属仓库与内核模块仓库要**按 subtarget 抓**，且 kmods 取**版本号最大**的目录（决策 15）。
/// 桩站故意把旧内核 `6.6.159-1` 排在字典序最大位，所以挑错目录会以
/// 「`kmod-nft-fullcone` 说成不存在、`kmod-only-on-old-kernel` 说成存在」失败 ——
/// 与真实构建结果正好相反，这类假红假绿最难从界面反推。
#[tokio::test]
async fn target_and_kmod_indexes_are_fetched_per_subtarget() {
    let (meta, db) = seeded().await;
    let s = Source::Immortalwrt;
    meta.refresh_targets(s, VER).await.expect("刷 target 失败");
    meta.ensure_profiles(s, VER, "ath79", "generic").await.expect("抓 profiles 失败");
    let arch = meta.arch_for(s, VER, "ath79", "generic").await.expect("arch 该拿得到");

    let t = meta.ensure_target_packages(s, VER, "ath79", "generic", false).await.expect("机型专属索引该抓得到");
    assert_eq!(t["count"].as_i64(), Some(1), "桩站的机型专属仓库里只有 autocore：{t}");
    let k = meta.ensure_kmods_index(s, VER, "ath79", "generic", false).await.expect("kmods 索引该抓得到");
    assert_eq!(k["kmods_dir"].as_str(), Some("6.12.103-1-0413601b"), "必须按数值挑内核目录，不是字典序：{k}");

    // feed 索引（`packages_exist` 的闸门看这一类）。顺序故意反过来：先抓两类按机型的索引，
    // 再抓 feed —— 这样下一步的"重抓 feed 不能清掉 kmod 行"才测得到。
    meta.ensure_pkg_index(s, VER, &arch, false).await.expect("建 feed 包索引失败");
    // 重抓 feed（force）不能删掉同 arch 的机型专属 / kmods 行。
    // 漏了 scope 条件的后果：抓一次 feed 之后，那 14 个 kmod 又变「不存在」，
    // 而且要点一次"建索引"才会复现，很容易被当成上游抽风。
    meta.ensure_pkg_index(s, VER, &arch, true).await.expect("重抓 feed 索引失败");
    let by_scope: Vec<(String, i64)> = {
        let c = db.lock().await;
        let mut stmt = c
            .prepare("SELECT scope, COUNT(*) FROM meta_packages WHERE source='immortalwrt' AND version=?1 GROUP BY scope ORDER BY scope")
            .unwrap();
        stmt.query_map(params![VER], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().filter_map(Result::ok).collect()
    };
    assert_eq!(by_scope, vec![("feed".to_string(), 2), ("kmods".to_string(), 1), ("target".to_string(), 1)], "重抓 feed 后三类行都该还在：{by_scope:?}");

    // 存在性判断现在覆盖三类索引：autocore 与 kmod 都不在任何 feed 里
    let miss = meta
        .packages_exist(
            s,
            VER,
            &arch,
            "ath79",
            "generic",
            &["autocore".into(), "kmod-nft-fullcone".into(), "kmod-only-on-old-kernel".into()],
        )
        .await
        .unwrap()
        .expect("feed 索引已建，不该返回未校验");
    assert_eq!(miss, vec!["kmod-only-on-old-kernel".to_string()], "旧内核目录里的包不该被算进来：{miss:?}");

    // 选包下拉要能搜到 kmod，并说明它来自哪一类仓库
    let v = meta.search_packages(s, VER, &arch, "ath79", "generic", "kmod-nft", 5, &[]).await.unwrap();
    assert_eq!(v["packages"][0]["scope"].as_str(), Some("kmods"), "搜索结果要带 scope：{v}");
    assert_eq!(v["packages"][0]["name"].as_str(), Some("kmod-nft-fullcone"), "{v}");

    // 台账 kind `kmods:<t>/<sub>`，data 里记 dir（snapshots 靠它判断要不要重抓）
    let st: String = {
        let c = db.lock().await;
        c.query_row(
            "SELECT data FROM meta_status WHERE source='immortalwrt' AND version=?1 AND kind='kmods:ath79/generic'",
            params![VER],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert!(st.contains("6.12.103-1-0413601b"), "台账要记用的是哪个内核目录：{st}");

    // 另一源没有这两类仓库（桩站 404）：既不能串用 ImmortalWrt 的行，也要如实报失败
    meta.ensure_pkg_index(Source::Openwrt, VER, &arch, false).await.expect("OpenWrt 的 feed 索引");
    let owrt_miss = meta
        .packages_exist(Source::Openwrt, VER, &arch, "ath79", "generic", &["kmod-nft-fullcone".into()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(owrt_miss, vec!["kmod-nft-fullcone".to_string()], "跨源不能串：{owrt_miss:?}");
    assert!(
        meta.ensure_kmods_index(Source::Openwrt, VER, "ath79", "generic", false).await.is_err(),
        "OpenWrt 桩站没有 kmods/，必须报失败（界面上据此标「未校验」而不是「不存在」）"
    );
}

/// 同一个 arch 的两个 subtarget（ramips 的 mt7620 与 mt7621 **都是** mipsel_24kc）
/// 不能共用 kmods 索引。库里主键不带 subtarget 的话，后抓的会覆盖先抓的，
/// 现象是"先选 mt7620、再选 mt7621，然后 mt7620 的 kmod 全报不存在，重抓一次又好了" ——
/// 这种"看操作顺序"的假红几乎没法从界面倒推，所以钉在测试里。
#[tokio::test]
async fn kmod_rows_stay_per_subtarget() {
    let (meta, db) = seeded().await;
    let s = Source::Immortalwrt;
    let arch = "mipsel_24kc";
    {
        let c = db.lock().await;
        for sub in ["mt7620", "mt7621"] {
            c.execute(
                "INSERT INTO meta_targets(source,version,target,subtarget,arch_packages,profile_count,fetched_at)
                 VALUES('immortalwrt',?1,'ramips',?2,?3,1,?4)",
                params![VER, sub, arch, 1],
            )
            .unwrap();
        }
        // feed 索引：`packages_exist` 的"有没有索引"闸门看这一类（没有就整体返回未校验）
        c.execute(
            "INSERT INTO meta_packages(source,version,arch,target,subtarget,scope,feed,name,version_str)
             VALUES('immortalwrt',?1,?2,'','','feed','base','curl','8.0-r1')",
            params![VER, arch],
        )
        .unwrap();
        // 两个子目标同为 mipsel_24kc，各自有一个别的子目标没有的 kmod
        for (sub, kmod) in [("mt7620", "kmod-mt7603e"), ("mt7621", "kmod-mt7603")] {
            c.execute(
                "INSERT INTO meta_packages(source,version,arch,target,subtarget,scope,feed,name,version_str)
                 VALUES('immortalwrt',?1,?2,'ramips',?3,'kmods','',?4,'6.6-r1')",
                params![VER, arch, sub, kmod],
            )
            .unwrap();
        }
    }
    let m20 = meta
        .packages_exist(s, VER, arch, "ramips", "mt7620", &["kmod-mt7603e".into(), "kmod-mt7603".into()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m20, vec!["kmod-mt7603".to_string()], "mt7620 只有 mt7603e：{m20:?}");
    let m21 = meta
        .packages_exist(s, VER, arch, "ramips", "mt7621", &["kmod-mt7603e".into(), "kmod-mt7603".into()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m21, vec!["kmod-mt7603e".to_string()], "mt7621 只有 mt7603：{m21:?}");
    // 机型坐标传空 = 只按 feed 判：机型未知时不能拿别的子目标的 kmod 说"存在"
    let mnone = meta
        .packages_exist(s, VER, arch, "", "", &["curl".into(), "kmod-mt7603e".into()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mnone, vec!["kmod-mt7603e".to_string()], "机型未知时 kmod 不该被算成存在：{mnone:?}");
}
