//! 流水线真机集成测试（task-2.7 的"阶段序列全通"）。
//!
//! 真连构建机、真下载/复用 ImageBuilder、真跑 `make image`、真回传产物。
//! 没配 `IWRT_SSH_PASSWORD` 时整个跳过。
//!
//! ```bash
//! IWRT_SSH_HOST=builder.example IWRT_SSH_PORT=2223 \
//! IWRT_SSH_USER=builder IWRT_SSH_PASSWORD='***' \
//!   cargo test --test pipeline_ssh -- --nocapture --test-threads=1
//! ```
//!
//! 端到端"由 HTTP 接口触发 + 第三方 ipk + 全量配置"属于 task-2.9；
//! 这里只验流水线本身（含清理与产物校验），所以不挂 worker、不起服务。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use wrt_web_builder::build::events::BusRegistry;
use wrt_web_builder::build::pipeline::{SecretVault, BuildJob};
use wrt_web_builder::build::queue::{self, NewBuild};
use wrt_web_builder::build::{artifact, events};
use wrt_web_builder::config::{Config, Source, SshConfig};
use wrt_web_builder::db;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::runner::ssh::SshRunner;
use wrt_web_builder::runner::Runner as _;
use wrt_web_builder::spec::BuildSpec;
use rusqlite::params;

const VERSION: &str = "24.10.7";
const TARGET: &str = "ath79";
const SUBTARGET: &str = "generic";
const PROFILE: &str = "8dev_carambola2";
const ROOT_PW: &str = "Adm$in'Pw`1";
/// 第三方包：拿官方仓库里的 htop 当“用户自己给的链接”（同 arch、体量小、内容稳定）。
/// 这里要验的不是下载，而是“文件进了 IB 的 packages/ 之后真被装进固件”。
const THIRD_IPK: &str = "https://downloads.immortalwrt.org/releases/24.10.7/packages/mips_24kc/packages/htop_3.5.3-r1_mips_24kc.ipk";

/// 防呆：真机构建必须串行（见文件头的 `--test-threads=1`）。
/// 两个测试并行跑时，先结束那个的收尾 `sweep_stale_remote_builds` 用的是**自己那份内存库**，
/// 会把还在跑的那个的 `builds/<id>/` 整个当残留删掉（现象：wgetrc 突然 No such file、
/// 注入的 overlay 目录消失），而且两把 make 同时在共享 IB 里改 `staging_dir/host/bin`
/// 的符号链接，prereq 检查会互踩出「Checking 'wget'... failed」这种查不着边的错。
/// 忘了加 `--test-threads=1` 时，这把锁让第二个测试排队而不是互相毁现场。
/// 用 tokio 的异步锁而不是 `std::sync::Mutex`：这把锁要横跨整段 `.await`（构建、抓日志），
/// std 锁跨 await 会占住 executor 线程（clippy `await_holding_lock` 也会拦）。
static BUILDER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 取锁（异步）。持锁到测试结束自动释放。
async fn builder_guard() -> tokio::sync::MutexGuard<'static, ()> {
    BUILDER_LOCK.lock().await
}

fn env_cfg() -> Option<(Config, SshRunner, PathBuf)> {
    let password = std::env::var("IWRT_SSH_PASSWORD").ok().filter(|p| !p.is_empty())?;
    let host = std::env::var("IWRT_SSH_HOST").ok().filter(|h| !h.is_empty())?;
    let data = std::env::var("IWRT_TEST_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("iwrt-pipeline-test"));
    let _ = std::fs::remove_dir_all(&data);
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        data_dir: data.clone(),
        download_base: std::env::var("IWRT_DOWNLOAD_BASE").unwrap_or_else(|_| "https://downloads.immortalwrt.org".into()),
        openwrt_download_base: std::env::var("OWRT_DOWNLOAD_BASE").unwrap_or_else(|_| "https://downloads.openwrt.org".into()),
        auto_refresh: false,
        refresh_interval_hours: 6,
        snapshots_ttl_hours: 24,
        // 故意只留 1 个：第二次构建结束时应该把第一次的产物文件清掉（task-2.8 的收尾接线就靠这里验）
        keep_build_artifacts: 1,
        ib_max_gb: 20,
        repo_cache_max_gb: 2,
        builder_mode: wrt_web_builder::config::BuilderMode::Ssh,
        workdir: "/opt/wrtbuilder".into(),
        ib_cache_dir: "/opt/wrtbuilder/ib".into(),
        build_jobs: None,
        iwrt_common_packages: String::new(),
        openwrt_common_packages: String::new(),
        ssh: SshConfig {
            host,
            port: std::env::var("IWRT_SSH_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(2223),
            user: std::env::var("IWRT_SSH_USER").unwrap_or_else(|_| "builder".into()),
            password,
            connect_timeout_secs: 20,
        },
    };
    let runner = SshRunner::new(cfg.ssh.clone());
    Some((cfg, runner, data))
}

fn spec() -> BuildSpec {
    BuildSpec {
        version: VERSION.into(),
        target: TARGET.into(),
        subtarget: SUBTARGET.into(),
        profile_key: PROFILE.into(),
        packages: vec!["curl".into()],
        thirdparty: vec![wrt_web_builder::spec::ThirdParty {
            name: "it-htop".into(),
            url: THIRD_IPK.into(),
            // 「包名」填上真包名：走一遍白名单这条路（直链 + 名字对得上 → 仍然要装）
            packages: "htop".into(),
            note: String::new(),
        }],
        // 本次新增的第三方包下载缓存开关：默认关（命中缓存就复用），这里保持默认
        thirdparty_refresh: false,
        hostname: "iwrt-it".into(),
        lan_ip: "192.168.1.50".into(),
        root_password: ROOT_PW.into(),
        // PPPoE 口令刻意带 $ 与 '：拆包后要能看到脚本里的引号是对的（见 2.2 节"引号分工"）
        pppoe: wrt_web_builder::spec::Pppoe { enabled: true, username: "ituser@example.com".into(), password: "It$ppp'o`e".into() },
        ipv6: false,
        // 第 7 步：显式带上，且比默认多勾 ext4 + targz —— 顺带覆盖「.config 改写后多出
        // ext4-sysupgrade / rootfs.tar.gz 这类官方清单里没有的产物」这条放开路径。
        image_formats: wrt_web_builder::spec::ImageFormats {
            target_rootfs_ext4fs: true,
            target_rootfs_targz: true,
            ..Default::default()
        },
    }
}

async fn seed_meta(meta: &MetaService) {
    // 这条真机构建走 ImmortalWrt 源（SSH 集成测试的固定坐标）
    meta.refresh_targets(Source::Immortalwrt, VERSION).await.expect("刷 target 列表失败");
    meta.ensure_profiles(Source::Immortalwrt, VERSION, TARGET, SUBTARGET).await.expect("抓 profiles 失败");
}

/// 一次真机构建跑到底，并检查"契约要能看见的那些证据"。
#[tokio::test]
async fn pipeline_builds_and_fetches_on_real_builder() {
    let Some((cfg, runner, data)) = env_cfg() else {
        eprintln!("跳过 pipeline_ssh（没设 IWRT_SSH_PASSWORD）");
        return;
    };
    let _serial = builder_guard().await;
    let dbp = db::open_memory().unwrap();
    let meta = Arc::new(MetaService::new(Arc::new(wrt_web_builder::settings::Runtime::with_cfg(cfg.clone())), dbp.clone()));
    seed_meta(&meta).await;

    let id = "it-pipeline-1".to_string();
    let full = spec();
    let (plain, flags) = full.sanitized_for_recipe();
    queue::insert_queued(
        &dbp,
        &NewBuild {
            source: "immortalwrt".into(),
            id: id.clone(),
            spec_json: serde_json::to_string(&plain).unwrap(),
            version: VERSION.into(),
            target: TARGET.into(),
            subtarget: SUBTARGET.into(),
            profile_key: PROFILE.into(),
            root_pw_hash: None,
            secret_flags: serde_json::to_string(&flags).unwrap(),
        },
    )
    .await
    .unwrap();
    let secrets = Arc::new(SecretVault::new());
    secrets.put(&id, full.clone());

    let buses = BusRegistry::new();
    let job = BuildJob {
        cfg: cfg.clone(),
        db: dbp.clone(),
        meta: meta.clone(),
        runner: Arc::new(runner),
        buses: buses.clone(),
        secrets: secrets.clone(),
    };

    let started = Instant::now();
    let out = job.run_inner(&id).await;
    let log = events::replay(&dbp, &id, 0, 100_000).await.unwrap();
    println!("—— 构建 {}：{}（{:.0} s，{} 行日志）", id, out.status, started.elapsed().as_secs_f64(), log.len());
    for e in log.iter().filter(|e| e.level != wrt_web_builder::build::Level::Info) {
        println!("  [{}] {}", e.level.as_str(), e.line);
    }
    if out.status != "succeeded" {
        println!("—— err_text：{:?}", out.err_text);
        println!("—— 最后 25 行日志：");
        for e in log.iter().rev().take(25).rev() {
            println!("  {}", e.line);
        }
    }
    assert_eq!(out.status, "succeeded", "构建应成功，err={:?}", out.err_text);
    assert!(out.err_code.is_none() && out.err_text.is_none());

    // 阶段全都走过一遍，且停在最后一个阶段之外（收尾清空 stage）
    let stages: Vec<&str> = log.iter().filter_map(|e| if e.stage.is_empty() { None } else { Some(e.stage.as_str()) }).collect();
    for s in ["体检", "工具链", "配置注入", "第三方包", "make image", "产物", "回传"] {
        assert!(stages.contains(&s), "阶段 {s} 没出现：{stages:?}");
    }

    // 库里：哈希是 crypt $6$，没有明文
    let (hash, stored): (Option<String>, String) = dbp
        .lock()
        .await
        .query_row("SELECT root_pw_hash, spec_json FROM builds WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    let hash = hash.expect("root 哈希应已写入");
    assert!(hash.starts_with("$6$"), "应是 sha512-crypt：{hash}");
    assert!(!stored.contains(ROOT_PW) && !log.iter().any(|e| e.line.contains(ROOT_PW)), "明文口令出现在库或日志里了");
    assert!(log.iter().any(|e| e.line.contains("crypt 哈希")), "日志要说明哈希是在构建机上算的");

    // 产物：与官方 images[] 对齐、sysupgrade 已回传且 sha256 与本地文件一致
    let arts = artifact::list(&dbp, &id).await.unwrap();
    let sys = arts.iter().find(|a| a["kind"] == "sysupgrade").unwrap_or_else(|| panic!("没有 sysupgrade 产物：{arts:?}"));
    assert_eq!(sys["present"], true, "{sys}");
    let sha = sys["sha256"].as_str().unwrap();
    assert_eq!(sha.len(), 64, "{sys}");
    let path = artifact::local_path(&cfg, &id, sys["name"].as_str().unwrap());
    let bytes = std::fs::read(&path).expect("产物应已回传到本地");
    assert!(bytes.len() > 1_000_000, "固件太小不像真的：{}", bytes.len());
    use sha2::{Digest, Sha256};
    let got: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(got, sha, "本地文件与库里的 sha256 不一致");
    println!("  产物 {}（{} 字节）sha256 一致", path.display(), bytes.len());

    // manifest：curl 在里面、出厂包还在
    let man = arts.iter().find(|a| a["kind"] == "manifest").unwrap_or_else(|| panic!("没有 manifest：{arts:?}"));
    let text = std::fs::read_to_string(artifact::local_path(&cfg, &id, man["name"].as_str().unwrap())).unwrap();
    let pkgs = wrt_web_builder::build::pipeline::parse_manifest(&text);
    assert!(pkgs.iter().any(|p| p == "curl"), "manifest 里没有 curl");
    // 第三方包必须在：把 ipk/apk 拷进 IB 的 packages/ 只是放进了本地仓库，
    // make image 仍然只装 PACKAGES= 里点名的包。漏了这一步的现象是“全绿”：
    // 退出码 0、manifest 一百多个包、一句错没有，而固件里根本没有那个包（25.12 真机踏过）。
    assert!(pkgs.iter().any(|p| p == "htop"), "第三方包 htop 没进固件（PACKAGES 里没带上第三方包名？）");
    for f in ["luci-light", "wpad-openssl"] {
        assert!(pkgs.iter().any(|p| p == f), "出厂包 {f} 不见了（说明 PACKAGES 语义理解错了）");
    }
    println!("  manifest {} 个包，curl / htop（第三方）/ luci-light / wpad-openssl 都在", pkgs.len());

    // 拆包验证：注入脚本必须**真的在固件里**。
    // 这不是锦上添花 —— FILES 参数漏传过一次，那次构建退出码 0、manifest 里 curl/htop 都在、
    // 固件也能刷能启动，但 squashfs 里根本没有 /etc/uci-defaults/zzz-webbuilder，
    // 也就是"包加对了、配置全丢"，只有拆包才看得出来。
    let probe_runner = SshRunner::new(cfg.ssh.clone());
    let sq_dir = format!("{}/test-sq", cfg.workdir);
    let remote_bin = format!("{sq_dir}/{}", sys["name"].as_str().unwrap());
    probe_runner.exec(&format!("rm -rf {sq_dir} && mkdir -p {sq_dir}")).await.unwrap();
    probe_runner.upload(&path, &remote_bin, None).await.unwrap();
    let ib_root_glob = format!("{}/{VERSION}-{TARGET}-{SUBTARGET}", cfg.ib_cache_dir);
    let probe = format!(
        r#"set -u
U=$(ls -d {ib}/*/staging_dir/host/bin/unsquashfs4 2>/dev/null | head -1)
[ -n "$U" ] || {{ echo NO_UNSQUASHFS; exit 0; }}
OFF=$(grep -abo hsqs {bin} | head -1 | cut -d: -f1)
dd if={bin} of={dir}/rootfs.bin bs=1024 skip=$((OFF/1024)) status=none
"$U" -cat {dir}/rootfs.bin /etc/uci-defaults/zzz-webbuilder 2>/dev/null || echo NO_SCRIPT_IN_IMAGE
"#,
        ib = ib_root_glob,
        bin = remote_bin,
        dir = sq_dir,
    );
    let out = probe_runner.exec(&probe).await.unwrap();
    probe_runner.exec(&format!("rm -rf {sq_dir}")).await.ok();
    let script = out.stdout;
    assert!(!script.contains("NO_UNSQUASHFS"), "构建机上找不到 IB 自带的 unsquashfs4，无法拆包验证");
    assert!(!script.contains("NO_SCRIPT_IN_IMAGE"), "固件里没有 zzz-webbuilder —— make image 是不是又漏了 FILES？");
    assert!(script.contains("set network.lan.ipaddr='192.168.1.50'"), "固件里的脚本没有 LAN IP 段：{script}");
    assert!(script.contains("set network.wan.proto='pppoe'"), "固件里的脚本没有 PPPoE：{script}");
    assert!(script.contains("set network.wan6.proto='none'"), "固件里的脚本没有关 IPv6：{script}");
    // 「彻底禁用」是两层（uci 语义层 + 设备层）：只有 wan6.proto=none 那一半不算数 ——
    // 出厂 ip6assign/ula_prefix 还在的话 netifd 照旧在 br-lan 配 ULA 发前缀（真机实测漏的就是它）。
    // 拆包看到的必须与 overlay.rs / golden 同形态：动态路径走单条 uci（引号只给 shell）。
    assert!(script.contains("delete network.globals.ula_prefix"), "固件里的脚本没删出厂 ula_prefix：{script}");
    assert!(script.contains(r#"uci -q delete "network.$i.ip6assign""#), "固件里的脚本没删 ip6assign：{script}");
    assert!(script.contains(r#"uci -q set "network.$d.ipv6"'=0'"#), "固件里的脚本没有设备层 disable_ipv6：{script}");
    assert!(script.contains(r#"uci -q set "dhcp.$s.ra"'=disabled'"#), "固件里的脚本没有 dhcp 段枚举：{script}");
    assert!(!script.contains("restart"), "uci-defaults 里不该 restart 服务（脚本被 boot source，network 还没起）：{script}");
    // 引号分工（内部设计记录 04 §2.2）：口令里有 $ 与 '，只能写成
    //     uci -q set "network.wan.password"'=It$ppp'\''o`e'
    // 即"双引号包 path + 单引号包 =值"，值里的单引号按 shell 规则换成 '\''。
    // 塞进 here-doc 会被 libuci 再解析一遍，$ 与 ' 就走样了。
    let pppoe_line = script.lines().find(|l| l.contains("network.wan.password")).unwrap_or_default().to_string();
    assert!(pppoe_line.starts_with("uci -q set \"network.wan.password\"'="), "PPPoE 口令不是单条 uci -q set（引号分工错了）：{pppoe_line}");
    assert!(pppoe_line.contains("It$ppp"), "$ 被 shell 吞掉了：{pppoe_line}");
    assert!(pppoe_line.contains("o`e"), "反引号丢了：{pppoe_line}");
    assert!(pppoe_line.matches('\\').count() >= 1, "口令里的单引号没按 shell 规则转成 '\\'' ：{pppoe_line}");
    assert!(pppoe_line.ends_with("e'"), "值的引号没闭合：{pppoe_line}");
    println!("  固件里 PPPoE 那行：{pppoe_line}");
    // 无线配置已下线：真机产物里也不许出现任何 wireless 调用（反向断言，防"顺手加回去"）
    assert!(!script.contains("wireless"), "固件脚本里出现了 wireless 注入：{script}");
    assert!(script.contains("root:$6$"), "固件里的 root 口令不是 crypt 哈希：{script}");
    assert!(!script.contains(ROOT_PW), "固件脚本里出现了明文 root 口令");
    assert!(script.trim_end().ends_with("exit 0"), "脚本结尾必须 exit 0（否则 uci-defaults 不会自删）");
    println!("  拆包确认：固件里有 zzz-webbuilder（LAN/PPPoE/禁 IPv6/哈希段齐全、无 wireless，无明文口令）");

    // 构建摘要（前端与排查都靠它）
    let summary: String = dbp.lock().await.query_row("SELECT summary FROM builds WHERE id=?1", params![id], |r| r.get(0)).unwrap();
    let s: serde_json::Value = serde_json::from_str(&summary).unwrap();
    assert_eq!(s["packages_requested"][0], "curl");
    assert_eq!(s["thirdparty_packages"][0], "htop", "摘要要记本次烘进了哪些第三方包：{}", s["thirdparty_packages"]);
    assert!(s["thirdparty_in_repo"].as_array().unwrap().is_empty(), "单包直链不应当有「只进仓库」的名字：{}", s["thirdparty_in_repo"]);
    assert_eq!(s["root_password_set"], true);
    assert_eq!(s["first_boot_install"], false, "本次走的是路线 A（烘进固件）");
    assert!(s["duration_secs"].as_i64().unwrap() > 0);
    assert!(s["artifacts"].as_array().unwrap().iter().any(|a| a["kind"] == "sysupgrade"));
    println!("  摘要：{}", serde_json::to_string(&s).unwrap());

    // 第 7 步（镜像格式）的证据：摘要里存的必须是**回读 .config 后**的生效值，
    // 不是前端提交值 —— 两者此刻恰好一致（ath79 上开关照写），但真相来源只能是回读。
    let fmts = &s["image_formats"];
    assert_eq!(fmts["target_rootfs_ext4fs"], true, "摘要要能回答那次构建实际开了 ext4：{fmts}");
    assert_eq!(fmts["target_rootfs_targz"], true, "摘要要能回答那次构建实际开了 targz：{fmts}");
    assert_eq!(fmts["vdi_images"], false, "没勾的必须记 false：{fmts}");
    // 根分区大小：本次默认是「开覆盖 + 300」，而 ath79 的 `.config` 原本没有这一行
    // —— 日志与摘要必须同时说破“写了多少”与“机型原本没有”（不写日志的人会去翻机型定义，翻不到）。
    let partsize_lines: Vec<&str> =
        log.iter().filter(|e| e.line.contains("PARTSIZE") || e.line.contains("根分区大小")).map(|e| e.line.as_str()).collect();
    assert!(
        partsize_lines.iter().any(|l| l.contains("CONFIG_TARGET_ROOTFS_PARTSIZE") && l.contains("300 MiB")),
        "日志必须说清本次写入的根分区大小（ath79 机型原本没有这一行）：{partsize_lines:?}"
    );
    assert_eq!(
        fmts["target_rootfs_partsizes"].as_u64(),
        Some(300),
        "摘要里要记**回读到的生效尺寸**，历史页靠它回答“那次出的盘多大”：{fmts}"
    );
    assert!(
        log.iter().any(|e| e.line.contains("镜像格式（本次生效）CONFIG_TARGET_ROOTFS_EXT4FS: 启用")),
        "日志里必须有 grep 回读那一行（日志是唯一真相的落点）"
    );
    println!("  镜像格式：ext4/targz 开、vdi 关，根分区大小 300 MiB（ath79 无原值），回读日志与摘要都在");

    // 远端本次构建目录已清理，工具链缓存保留
    let r = SshRunner::new(cfg.ssh.clone());
    assert!(!r.remote_exists(&format!("{}/builds/{}", cfg.workdir, id)).await.unwrap(), "远端 build 目录没清理");
    // 注意别把 ib_cache_dir 再拼一层 "ib/"：cfg 里已经是 /opt/wrtbuilder/ib 了
    let ib_dir = format!("{}/{}-{}-{}", cfg.ib_cache_dir, VERSION, TARGET, SUBTARGET);
    let kept = r.remote_exists(&ib_dir).await.unwrap();
    // 这里曾经误判过一次"缓存被清掉"（实际在），失败时把目录真实内容一起打出来，免得再猜
    let ls = r.exec(&format!("ls -la {} 2>&1 | head -8", cfg.ib_cache_dir)).await.map(|o| o.stdout).unwrap_or_default();
    assert!(kept, "ib/ 缓存不该被清掉；{ib_dir} 不存在，{}/ib 实际内容：\n{ls}", cfg.workdir);

    // 同组合第二次构建：命中缓存不重下（契约 5）
    let id2 = "it-pipeline-2".to_string();
    queue::insert_queued(
        &dbp,
        &NewBuild {
            id: id2.clone(),
            source: "immortalwrt".into(),
            spec_json: serde_json::to_string(&plain).unwrap(),
            version: VERSION.into(),
            target: TARGET.into(),
            subtarget: SUBTARGET.into(),
            profile_key: PROFILE.into(),
            root_pw_hash: None,
            secret_flags: serde_json::to_string(&flags).unwrap(),
        },
    )
    .await
    .unwrap();
    secrets.put(&id2, full.clone());
    let started2 = Instant::now();
    let out2 = job.run_inner(&id2).await;
    let log2 = events::replay(&dbp, &id2, 0, 100_000).await.unwrap();
    assert_eq!(out2.status, "succeeded", "第二次构建失败：{:?}", out2.err_text);
    assert!(log2.iter().any(|e| e.line.contains("复用缓存")), "第二次应命中 ib/ 缓存：{log2:?}");
    let no_progress = !log2.iter().any(|e| e.line.contains("ImageBuilder") && e.line.contains('%'));
    assert!(no_progress, "命中缓存就不该再有下载百分比");
    println!("  第二次构建 {:#.0?} s，复用缓存、无下载", started2.elapsed().as_secs_f64());
    assert!(started2.elapsed() < started.elapsed(), "复用缓存应比首次快");

    // 收尾的保留策略（task-2.8）：keep=1，所以第二次构建结束时第一次的产物文件要被清掉，
    // 但第一次的构建记录、产物记录（含 sha256）与日志必须原样留着。
    let kept1: i64 = dbp.lock().await.query_row("SELECT artifacts_kept FROM builds WHERE id=?1", params![id], |r| r.get(0)).unwrap();
    assert_eq!(kept1, 0, "第一次的产物该按保留策略清掉（artifacts_kept=0）");
    assert!(!artifact::local_path(&cfg, &id, sys["name"].as_str().unwrap()).exists(), "产物文件应已删除");
    let (rows, evs): (i64, i64) = dbp
        .lock()
        .await
        .query_row(
            "SELECT (SELECT COUNT(*) FROM artifacts WHERE build_id=?1), (SELECT COUNT(*) FROM build_events WHERE build_id=?1)",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(rows >= 2 && evs > 10, "记录与日志必须留着：artifacts={rows} events={evs}");
    let s2: serde_json::Value = serde_json::from_str(
        &dbp.lock().await.query_row("SELECT summary FROM builds WHERE id=?1", params![id2], |r| r.get::<_, String>(0)).unwrap(),
    )
    .unwrap();
    assert!(
        s2["artifacts_pruned"].as_array().map(|a| a.iter().any(|v| v == &serde_json::json!(id.clone()))).unwrap_or(false),
        "第二次构建的摘要要说明它清掉了谁的产物：{s2}"
    );
    let log_after = events::replay(&dbp, &id2, 0, 100_000).await.unwrap();
    assert!(
        log_after.iter().any(|e| e.line.contains("本地产物按保留策略清理") && e.stage == "清理"),
        "保留策略做了什么必须能在日志里看到（阶段=清理）"
    );
    println!("  保留策略：第二次构建收尾时清掉了 {id} 的产物文件（记录与 {} 行日志保留）", evs);

    drop(r);
    let _ = data;
}

/// 造错：机型对但 profile 拼错 → make image 失败，错误要含"哪一步/命令/第一条报错"。
#[tokio::test]
async fn pipeline_reports_make_image_failure_with_actionable_text() {
    let Some((cfg, runner, _)) = env_cfg() else {
        eprintln!("跳过");
        return;
    };
    let _serial = builder_guard().await;
    let dbp = db::open_memory().unwrap();
    let meta = Arc::new(MetaService::new(Arc::new(wrt_web_builder::settings::Runtime::with_cfg(cfg.clone())), dbp.clone()));
    seed_meta(&meta).await;

    let id = "it-bad-profile".to_string();
    let mut full = spec();
    full.profile_key = "not_a_real_profile".into();
    let (plain, flags) = full.sanitized_for_recipe();
    queue::insert_queued(
        &dbp,
        &NewBuild {
            source: "immortalwrt".into(),
            id: id.clone(),
            spec_json: serde_json::to_string(&plain).unwrap(),
            version: VERSION.into(),
            target: TARGET.into(),
            subtarget: SUBTARGET.into(),
            profile_key: full.profile_key.clone(),
            root_pw_hash: None,
            secret_flags: serde_json::to_string(&flags).unwrap(),
        },
    )
    .await
    .unwrap();
    let secrets = Arc::new(SecretVault::new());
    secrets.put(&id, full);
    let job = BuildJob {
        cfg: cfg.clone(),
        db: dbp.clone(),
        meta,
        runner: Arc::new(runner),
        buses: BusRegistry::new(),
        secrets,
    };
    let out = job.run_inner(&id).await;
    assert_eq!(out.status, "failed", "profile 不存在不该成功：{out:?}");
    let text = out.err_text.clone().unwrap_or_default();
    println!("错误文案：\n{text}");
    assert!(text.contains("执行的命令：") && text.contains("第一条报错："), "错误要三段齐全：{text}");
    assert!(out.err_code.as_deref() == Some("make_image_failed") || out.err_code.as_deref() == Some("artifact_missing"), "code 应对得上：{:?}", out.err_code);
    // 失败也要收拾干净
    let r = SshRunner::new(cfg.ssh.clone());
    assert!(!r.remote_exists(&format!("{}/builds/{}", cfg.workdir, id)).await.unwrap(), "失败后远端目录也要清掉");
}
