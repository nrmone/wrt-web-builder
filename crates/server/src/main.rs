use std::sync::Arc;

use salvo::prelude::*;

use iwrt_builder::api;
use iwrt_builder::app::{set_app, App};
use iwrt_builder::config::{BuilderMode, Config};
use iwrt_builder::db;
use iwrt_builder::meta::MetaService;
use iwrt_builder::settings::{make_runner, Runtime};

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
    iwrt_builder::config::warn_retired_env();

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
        download_base = %cfg.download_base,
        builder_mode = cfg.builder_mode.as_str(),
        builder = %runner.display(),
        workdir = %cfg.workdir,
        ib_cache_dir = %cfg.ib_cache_dir,
        build_jobs = cfg.build_jobs.map(|n| n.to_string()).unwrap_or_else(|| "nproc".into()),
        "启动 ImmortalWrt 固件构建工具（元数据 + 构建引擎 + 内嵌前端；可调项来自「设置」页）"
    );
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
    let assets = iwrt_builder::web::asset_count();
    if assets == 0 {
        tracing::error!("内嵌前端里一个文件都没有：浏览器会拿到空白页。先跑 cd frontend && npm run build 再重编后端");
    } else {
        tracing::info!(assets, "前端静态资源已就绪（release=已内嵌进二进制，debug=运行时读磁盘上的 dist）");
    }

    let meta = Arc::new(MetaService::new(runtime.clone(), db.clone()));
    let app = Arc::new(App {
        runtime: runtime.clone(),
        db,
        meta,
        refreshing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        prefetching: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        envchecking: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        buses: iwrt_builder::build::events::BusRegistry::new(),
        secrets: Arc::new(iwrt_builder::build::pipeline::SecretVault::new()),
        wake: iwrt_builder::build::queue::Wakeup::default(),
    });
    set_app(app.clone());

    // 刷新循环**常驻**：以前按启动时的 auto_refresh 决定要不要 spawn、间隔在启动时算死，
    // 页面上「关掉自动刷新」就变成「后台照样每 6 h 打官方站」。现在每轮现读设置。
    spawn_refresh_job(app.clone());

    // 上次进程退出时还在跑的构建：先标 interrupted，否则页面会永远显示"构建中"
    match iwrt_builder::build::queue::recover_interrupted(&app.db).await {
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
            match iwrt_builder::build::retention::prune_local(&cfg2, &db2, cfg2.keep_build_artifacts).await {
                Ok(p) if p.deleted.is_empty() && p.failed.is_empty() => {}
                Ok(p) => tracing::info!(
                    deleted = ?p.deleted,
                    freed = iwrt_builder::runner::human_bytes(p.freed),
                    failed = ?p.failed,
                    "启动清理：删掉较早构建的产物文件（记录与日志保留）"
                ),
                Err(e) => tracing::warn!("启动清理本地产物失败：{}", e.message()),
            }
            let limit = cfg2.ib_max_gb.saturating_mul(1024 * 1024 * 1024);
            let runner2 = make_runner(&cfg2);
            match iwrt_builder::build::retention::evict_ib(&*runner2, &cfg2.ib_cache_dir, limit).await {
                Ok((deleted, freed)) if !deleted.is_empty() => {
                    tracing::info!(deleted = ?deleted, freed = iwrt_builder::runner::human_bytes(freed), "{}",
                        iwrt_builder::build::retention::describe_ib(&deleted, freed, freed));
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("启动检查 ib 缓存上限失败（不影响服务，构建时还会再试）：{e}"),
            }
        });
    }

    // 串行构建 worker（同一时刻最多一个构建在跑，见 build/queue.rs）。
    // 薄壳 BuildRunner 在**每条构建开跑那一刻**取配置快照并现造执行器：
    // 正在跑的构建行为固定，改设置从下一条起效。
    let job = Arc::new(iwrt_builder::build::pipeline::BuildRunner {
        db: app.db.clone(),
        meta: app.meta.clone(),
        runtime: runtime.clone(),
        buses: app.buses.clone(),
        secrets: app.secrets.clone(),
    });
    let _worker = iwrt_builder::build::queue::start(app.db.clone(), job, app.wake.clone());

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
            let now = iwrt_builder::db::now_ts();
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

async fn refresh_once(app: &App) {
    use std::sync::atomic::Ordering;
    if app.refreshing.swap(true, Ordering::SeqCst) {
        return; // 手动刷新正在跑，不抢
    }
    match app.meta.refresh_versions().await {
        Ok(list) => {
            let versions: Vec<String> = list.iter().map(|e| e.version_number.clone()).collect();
            tracing::info!(?versions, "版本列表就绪");
            for v in versions.iter().filter(|v| **v != "snapshots") {
                match app.meta.refresh_targets(v).await {
                    Ok(n) => tracing::info!(version = %v, subtargets = n, "target 列表已抓"),
                    Err(e) => tracing::warn!(version = %v, error = %e, "抓 target 列表失败（前端点刷新可重试）"),
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "抓版本列表失败；页面将使用库里上次的数据（会标 stale）"),
    }
    app.refreshing.store(false, Ordering::SeqCst);
}
