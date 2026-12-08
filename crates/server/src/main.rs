use std::sync::Arc;

use salvo::prelude::*;

use wrt_web_builder::api;
use wrt_web_builder::app::{set_app, App};
use wrt_web_builder::config::{BuilderMode, Config};
use wrt_web_builder::db;
use wrt_web_builder::meta::MetaService;
use wrt_web_builder::settings::{make_runner, Runtime};

/// 定时刷新间隔的下限，避免把间隔写成 0 变成死循环打官方站
const MIN_REFRESH_HOURS: u64 = 1;

/// 自动刷新关掉后，常驻循环回查设置的间隔（秒）。
/// 为什么不是「关掉就退出线程」：页面上再打开要 ≤60 s 内生效，
/// 线程退出就得让设置保存去重新 spawn —— 多一份状态，多一份「忘了 spawn」的 bug。
const REFRESH_POLL_IDLE_SECS: u64 = 60;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,reqwest=warn,hyper=warn")),
        )
        .with_target(true)
        .init();

    // 环境只负责「装在哪」：listen / data_dir / download_base。其余可调项在 app.db 的 settings 表。
    let env_cfg = Config::from_env();
    wrt_web_builder::config::warn_retired_env();

    // 先开 DB 再读设置：app.db 就住在 data_dir 里，先有鸡先有蛋 —— 这也是
    // IWRT_DATA_DIR 不能上设置页的原因（见 config.rs 的注释）。
    let db = match db::open_shared(&env_cfg.db_path()).await {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(error = %e, path = %env_cfg.db_path().display(), "数据库初始化失败，退出");
            std::process::exit(1);
        }
    };
    let runtime = Arc::new(match Runtime::load(&db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "读取设置失败，退出");
            std::process::exit(1);
        }
    });
    let cfg = runtime.cfg();
    let runner = make_runner(&cfg);
    cfg.note_legacy_ib_cache();

    tracing::info!(
        listen = %cfg.listen,
        data_dir = %cfg.data_dir.display(),
        iwrt_download_base = %cfg.download_base,
        owrt_download_base = %cfg.openwrt_download_base,
        builder_mode = cfg.builder_mode.as_str(),
        builder = %runner.display(),
        workdir = %cfg.workdir,
        ib_cache_dir = %cfg.ib_cache_dir,
        build_jobs = cfg.build_jobs.map(|n| n.to_string()).unwrap_or_else(|| "nproc".into()),
        "启动 WRT 固件构建工具（双源：ImmortalWrt + OpenWrt；元数据 + 构建引擎 + 内嵌前端；可调项来自「设置」页）"
    );
    // 两个源的生效地址单独再打一行：上面那条字段多，容易被扫过去；
    // 而「我改的镜像源到底生效没有」是换源时唯一要看的东西（填错已被 config 打 error 并回落）。
    for src in wrt_web_builder::config::Source::ALL {
        tracing::info!(source = src.slug(), label = src.label(), env_key = src.env_key(), base = %src.base_in(&cfg), "该源的下载基址");
    }
    note_legacy_ib_cache(&cfg);
    if cfg.builder_mode == BuilderMode::Ssh && cfg.ssh.password.is_empty() {
        // 本机模式不需要口令；只有 ssh 模式缺口令才是"构建一定失败"，所以用 error 级别，
        // 而不是等用户点"开始构建"才在日志里看到 ssh_auth_failed。
        tracing::error!(
            "当前是 ssh 模式但没存 SSH 口令：构建会全部失败（体检会报 ssh_auth_failed）。到页面「设置 → SSH 连接」填口令，或把构建位置切回 local",
        );
    }

    // 前端在哪：release 构建是"二进制里有多少个文件"，debug 构建是"磁盘上 dist 里有多少个"
    // （rust-embed 的 debug 模式运行时读盘，见 src/web.rs）。打这条是为了部署完能一眼确认
    // "这个二进制里真的带了前端"，而不是等浏览器白屏再回头查。
    let assets = wrt_web_builder::web::asset_count();
    if assets == 0 {
        tracing::error!("内嵌前端里一个文件都没有：浏览器会拿到空白页。先跑 cd frontend && npm run build 再重编后端");
    } else {
        tracing::info!(assets, "前端静态资源已就绪（release=已内嵌进二进制，debug=运行时读磁盘上的 dist）");
    }

    let meta = Arc::new(MetaService::new(runtime.clone(), db.clone()));
    // 包名中文显示数据源（plans/feat-pkg-i18n-cn-display.md）。基址读 IWRT_PKG_I18N_BASE。
    let i18n = Arc::new(wrt_web_builder::i18n::PkgI18nService::new(db.clone()));
    let app = Arc::new(App {
        runtime: runtime.clone(),
        db,
        meta,
        i18n,
        i18n_updating: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        refreshing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        prefetching: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        envchecking: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        buses: wrt_web_builder::build::events::BusRegistry::new(),
        secrets: Arc::new(wrt_web_builder::build::pipeline::SecretVault::new()),
        wake: wrt_web_builder::build::queue::Wakeup::default(),
    });
    set_app(app.clone());

    // 包名中文显示：启动后台抓一次（不阻塞启动）。失败只记 last_error，界面回英文原名 ——
    // 启动阶段不该因为一个**只用于显示**的数据源拿不到就把服务卡住或退出。
    {
        let i18n = app.i18n.clone();
        let flag = app.i18n_updating.clone();
        tokio::spawn(async move {
            if flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            match i18n.update_if_new().await {
                Ok(wrt_web_builder::i18n::UpdateOutcome::Updated { version, rows }) => {
                    tracing::info!(version, rows, base = %i18n.base(), "包名中文数据源：启动抓取已更新入库");
                }
                Ok(wrt_web_builder::i18n::UpdateOutcome::UpToDate { version }) => {
                    tracing::info!(version, "包名中文数据源：本地已是最新，跳过下载");
                }
                Err(e) => {
                    tracing::warn!(error = %e.message(), "包名中文数据源：启动抓取失败（界面回英文，原因见设置页状态卡 / last_error）");
                }
            }
            flag.store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }

    // 刷新循环**常驻**：以前按启动时的 auto_refresh 决定要不要 spawn、间隔在启动时算死，
    // 页面上「关掉自动刷新」就变成「后台照样每 6 h 打官方站」。现在每轮现读设置。
    spawn_refresh_job(app.clone());

    // 上次进程退出时还在跑的构建：先标 interrupted，否则页面会永远显示"构建中"
    match wrt_web_builder::build::queue::recover_interrupted(&app.db).await {
        Ok(ids) if ids.is_empty() => {}
        Ok(ids) => tracing::warn!(count = ids.len(), ?ids, "上次有构建在跑，已标记为 interrupted（需要用户重新发起）"),
        Err(e) => tracing::error!("标记中断构建失败：{e}"),
    }

    // 启动时也跑一遍保留策略：进程可能停了好几天，期间 data/builds 里可能堆了几十个固件，
    // 等人点"开始构建"才清就晚了（磁盘写满的现象是 make 随机失败，很难联想到产物没清）。
    {
        let runtime2 = runtime.clone();
        let db2 = app.db.clone();
        tokio::spawn(async move {
            let cfg2 = runtime2.cfg();
            match wrt_web_builder::build::retention::prune_local(&cfg2, &db2, cfg2.keep_build_artifacts).await {
                Ok(p) if p.deleted.is_empty() && p.failed.is_empty() => {}
                Ok(p) => tracing::info!(
                    deleted = ?p.deleted,
                    freed = wrt_web_builder::runner::human_bytes(p.freed),
                    failed = ?p.failed,
                    "启动清理：删掉较早构建的产物文件（记录与日志保留）"
                ),
                Err(e) => tracing::warn!("启动清理本地产物失败：{}", e.message()),
            }
            let limit = cfg2.ib_max_gb.saturating_mul(1024 * 1024 * 1024);
            let runner2 = make_runner(&cfg2);
            match wrt_web_builder::build::retention::evict_ib(&*runner2, &cfg2.ib_cache_dir, limit).await {
                Ok((deleted, freed)) if !deleted.is_empty() => {
                    tracing::info!(deleted = ?deleted, freed = wrt_web_builder::runner::human_bytes(freed), "{}",
                        wrt_web_builder::build::retention::describe_ib(&deleted, freed, freed));
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("启动检查 ib 缓存上限失败（不影响服务，构建时还会再试）：{e}"),
            }
        });
    }

    // 串行构建 worker（同一时刻最多一个构建在跑，见 build/queue.rs）。
    // 薄壳 BuildRunner 在**每条构建开跑那一刻**取配置快照并现造执行器：
    // 正在跑的构建行为固定，改设置从下一条起效。
    let job = Arc::new(wrt_web_builder::build::pipeline::BuildRunner {
        db: app.db.clone(),
        meta: app.meta.clone(),
        runtime: runtime.clone(),
        buses: app.buses.clone(),
        secrets: app.secrets.clone(),
    });
    let _worker = wrt_web_builder::build::queue::start(app.db.clone(), job, app.wake.clone());

    let router = api::router();
    // salvo 要求地址是 'static 的 ToSocketAddrs，所以这里交一份 owned String
    let acceptor = TcpListener::new(cfg.listen.clone()).bind().await;
    tracing::info!(url = %format!("http://{}", cfg.listen), "HTTP 已就绪");
    // salvo 的 serve 自己处理监听失败（端口被占会在日志里报错并返回），
    // 这里等它返回就是正常退出/收到停止信号。
    Server::new(acceptor).serve(router).await;
    tracing::info!("HTTP 服务已退出");
}

/// 常驻刷新循环。每轮现读 `auto_refresh` / `refresh_interval_hours`：
/// 关掉自动刷新后 ≤60 s 内不再打官方站；改间隔下一轮就按新值。
fn spawn_refresh_job(app: Arc<App>) {
    tokio::spawn(async move {
        // 上一次实际抓取的时刻（0 = 从没抓过 → 启动就抓一次，与旧行为一致）
        let mut last_refresh = 0i64;
        loop {
            let cfg = app.runtime.cfg();
            if !cfg.auto_refresh {
                tokio::time::sleep(std::time::Duration::from_secs(REFRESH_POLL_IDLE_SECS)).await;
                continue;
            }
            let every_secs = cfg.refresh_interval_hours.max(MIN_REFRESH_HOURS) * 3600;
            let now = wrt_web_builder::db::now_ts();
            if now - last_refresh >= every_secs as i64 {
                last_refresh = now;
                refresh_once(&app).await;
            }
            // 睡一小段再回查：间隔改小 / 开关翻转都能在 ≤60 s 内生效，
            // 而不是死睡几小时后才发现（代价是每 60 s 一次内存读，可忽略）。
            tokio::time::sleep(std::time::Duration::from_secs(REFRESH_POLL_IDLE_SECS)).await;
        }
    });
}

/// 抓一轮：**逐源**刷新，并且逐源容错。
///
/// 为什么不能"抓版本列表失败就直接返回"：两个站的可达性不一样
/// （自建镜像/被墙/官方 CDN 抖动都会只打中一边）。
/// 一边挂了就整轮退出，你会看到「OpenWrt 站超时 → ImmortalWrt 页的版本也停在三天前」，
/// 而且日志里只有一条 error，分不清是哪个源的问题。
/// 现在每个源独立成段：失败的源只影响它自己那几行，另一个源照抓。
async fn refresh_once(app: &App) {
    use std::sync::atomic::Ordering;
    if app.refreshing.swap(true, Ordering::SeqCst) {
        return; // 手动刷新正在跑，不抢
    }
    let mut failed: Vec<&'static str> = Vec::new();
    for source in wrt_web_builder::config::Source::ALL {
        match app.meta.refresh_versions(source).await {
            Ok(list) => {
                let versions: Vec<String> = list.iter().map(|e| e.version_number.clone()).collect();
                tracing::info!(source = source.slug(), ?versions, "该源版本列表就绪");
                for v in versions.iter().filter(|v| **v != "snapshots") {
                    match app.meta.refresh_targets(source, v).await {
                        Ok(n) => tracing::info!(source = source.slug(), version = %v, subtargets = n, "该源 target 列表已抓"),
                        Err(e) => tracing::warn!(source = source.slug(), version = %v, error = %e, "该源抓 target 列表失败（前端点刷新可重试）"),
                    }
                }
            }
            Err(e) => {
                failed.push(source.slug());
                tracing::warn!(source = source.slug(), base = %app.meta.base(source), error = %e,
                    "该源抓版本列表失败；这一页将使用库里上次的数据（会标 stale），另一页不受影响");
            }
        }
    }
    if failed.len() == wrt_web_builder::config::Source::ALL.len() {
        tracing::warn!("两个下载源的版本列表都没抓到：多半是出网问题，而不是某个站的问题");
    }
    // 包名中文显示数据源：并入这个刷新循环（复用 auto_refresh / refresh_interval_hours，不另加开关）。
    // 用 i18n 自己的锁：跟 meta 刷新互不抢，手动更新接口撞上它时回 409。
    if !app.i18n_updating.swap(true, Ordering::SeqCst) {
        match app.i18n.update_if_new().await {
            Ok(wrt_web_builder::i18n::UpdateOutcome::Updated { version, rows }) => {
                tracing::info!(version, rows, "包名中文数据源：定时刷新已更新入库");
            }
            Ok(wrt_web_builder::i18n::UpdateOutcome::UpToDate { .. }) => {
                tracing::debug!("包名中文数据源：定时刷新比对无变化，跳过下载");
            }
            Err(e) => {
                tracing::warn!(error = %e.message(), "包名中文数据源：定时刷新失败（界面回英文，原因见 last_error）");
            }
        }
        app.i18n_updating.store(false, Ordering::SeqCst);
    }
    app.refreshing.store(false, Ordering::SeqCst);
}

/// 换源改造之后，ImageBuilder 缓存目录的键多了源前缀：
/// 旧 `24.10.7-ath79-generic` → 新 `immortalwrt-24.10.7-ath79-generic`。
/// 旧目录因此**不会**被复用，首次构建该组合要重下一次工具链（实测一组 ~48 MB）。
///
/// 为什么只在启动时说一声、不动这些目录：
/// - 不重命名：LRU 靠 `<组合>/.iwrt-ib` 的 mtime 判断"最近用过"，改名不改 mtime，
///   但搬运过程会打断正在跑的构建，还会让 `du`/清理在同一时刻看到两份同名组合；
/// - 不删：这些目录是用户仅有的缓存，删掉就是把 100+ MB 变成必下的下载。
///   保留策略按 LRU 会自然清掉它们（扫描的是 `<ib>/*/`，不看名字）。
///
/// 只有本机模式能在启动时扫到（ssh 模式下缓存在那台构建机上，扫不到；
/// 那种情况由「体检 → ImageBuilder 缓存」那一项报同样的数）。
fn note_legacy_ib_cache(cfg: &Config) {
    let prefixes: Vec<String> = wrt_web_builder::config::Source::ALL
        .iter()
        .map(|s| format!("{}-", s.slug()))
        .collect();
    let mut legacy = 0usize;
    let Ok(entries) = std::fs::read_dir(&cfg.ib_cache_dir) else {
        // 目录还不存在（首次部署）是常态，不该报任何东西
        return;
    };
    for e in entries.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        if e.path().is_dir() && !prefixes.iter().any(|p| name.starts_with(p)) {
            legacy += 1;
        }
    }
    if legacy == 0 {
        return;
    }
    if cfg.builder_mode == BuilderMode::Local {
        tracing::info!(
            ib_cache_dir = %cfg.ib_cache_dir,
            legacy_dirs = legacy,
            "检测到 {legacy} 个旧命名的 ImageBuilder 缓存目录（目录名不带源前缀）：换源后不会复用，首次构建该组合会重下工具链；保留策略按 LRU 仍会清理它们",
        );
    } else {
        tracing::info!(
            ib_cache_dir = %cfg.ib_cache_dir,
            "缓存键已加源前缀（immortalwrt-… / openwrt-…）：构建机上的旧命名目录不会复用，具体数量看页面「体检 → ImageBuilder 缓存」"
        );
    }
}
