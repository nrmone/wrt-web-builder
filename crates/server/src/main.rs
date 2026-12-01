use std::sync::Arc;

use salvo::prelude::*;

use iwrt_builder::api;
use iwrt_builder::app::{set_app, App};
use iwrt_builder::config::Config;
use iwrt_builder::db;
use iwrt_builder::meta::MetaService;
use iwrt_builder::config::BuilderMode;
use iwrt_builder::runner::local::LocalRunner;
use iwrt_builder::runner::ssh::SshRunner;
use iwrt_builder::runner::Runner;

/// 定时刷新间隔的下限，避免把 IWRT_REFRESH_HOURS 写成 0 变成死循环打官方站
const MIN_REFRESH_HOURS: u64 = 1;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,reqwest=warn,hyper=warn")),
        )
        .with_target(true)
        .init();

    let cfg = Config::from_env();
    // 执行器按模式选：local 就在本容器里跑 make image，ssh 走另一台构建机（内部决策记录 05 Q1）
    let runner: Arc<dyn Runner> = match cfg.builder_mode {
        BuilderMode::Local => Arc::new(LocalRunner::new()),
        BuilderMode::Ssh => Arc::new(SshRunner::new(cfg.ssh.clone())),
    };
    tracing::info!(
        listen = %cfg.listen,
        data_dir = %cfg.data_dir.display(),
        download_base = %cfg.download_base,
        builder_mode = cfg.builder_mode.as_str(),
        builder = %runner.display(),
        workdir = %cfg.workdir,
        ib_cache_dir = %cfg.ib_cache_dir,
        build_jobs = cfg.build_jobs.map(|n| n.to_string()).unwrap_or_else(|| "nproc".into()),
        "启动 ImmortalWrt 固件构建工具（元数据 + 构建引擎 + 内嵌前端）"
    );
    if cfg.builder_mode == BuilderMode::Ssh && cfg.ssh.password.is_empty() {
        // 本机模式不需要口令；只有 ssh 模式缺口令才是"构建一定失败"，所以用 error 级别，
        // 而不是等用户点"开始构建"才在日志里看到 ssh_auth_failed。
        tracing::error!(
            "IWRT_BUILDER_MODE=ssh 但 IWRT_SSH_PASSWORD 为空：构建会全部失败（体检会报 ssh_auth_failed）。要么填口令，要么改用 IWRT_BUILDER_MODE=local 让构建就在本容器里跑",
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

    let db = match db::open_shared(&cfg.db_path()).await {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(error = %e, path = %cfg.db_path().display(), "数据库初始化失败，退出");
            std::process::exit(1);
        }
    };
    let meta = Arc::new(MetaService::new(&cfg, db.clone()));
    let app = Arc::new(App {
        cfg: cfg.clone(),
        db,
        meta,
        refreshing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        prefetching: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        runner,
        envchecking: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        buses: iwrt_builder::build::events::BusRegistry::new(),
        secrets: Arc::new(iwrt_builder::build::pipeline::SecretVault::new()),
        wake: iwrt_builder::build::queue::Wakeup::default(),
    });
    set_app(app.clone());

    if cfg.auto_refresh {
        spawn_refresh_job(app.clone());
    } else {
        tracing::info!("IWRT_AUTO_REFRESH=0：跳过启动抓取，版本列表要手动 POST /api/refresh?scope=versions");
    }

    // 上次进程退出时还在跑的构建：先标 interrupted，否则页面会永远显示"构建中"
    match iwrt_builder::build::queue::recover_interrupted(&app.db).await {
        Ok(ids) if ids.is_empty() => {}
        Ok(ids) => tracing::warn!(count = ids.len(), ?ids, "上次有构建在跑，已标记为 interrupted（需要用户重新发起）"),
        Err(e) => tracing::error!("标记中断构建失败：{e}"),
    }

    // 启动时也跑一遍保留策略：进程可能停了好几天，期间 data/builds 里可能堆了几十个固件，
    // 等人点"开始构建"才清就晚了（磁盘写满的现象是 make 随机失败，很难联想到产物没清）。
    {
        let cfg2 = cfg.clone();
        let db2 = app.db.clone();
        let runner2 = app.runner.clone();
        tokio::spawn(async move {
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
            match iwrt_builder::build::retention::evict_ib(&*runner2, &cfg2.ib_cache_dir, limit).await {
                Ok((deleted, freed)) if !deleted.is_empty() => {
                    tracing::info!(deleted = ?deleted, freed = iwrt_builder::runner::human_bytes(freed), "{}",
                        iwrt_builder::build::retention::describe_ib(&deleted, freed, freed));
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("启动检查 ib/ 缓存上限失败（不影响服务，构建时还会再试）：{e}"),
            }
        });
    }

    // 串行构建 worker（同一时刻最多一个构建在跑，见 build/queue.rs）
    let job = Arc::new(iwrt_builder::build::pipeline::BuildJob {
        cfg: cfg.clone(),
        db: app.db.clone(),
        meta: app.meta.clone(),
        runner: app.runner.clone(),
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

/// 启动抓一次版本 + targets，然后按小时循环
fn spawn_refresh_job(app: Arc<App>) {
    tokio::spawn(async move {
        refresh_once(&app).await;
        let every = std::time::Duration::from_secs(app.cfg.refresh_interval_hours.max(MIN_REFRESH_HOURS) * 3600);
        loop {
            tokio::time::sleep(every).await;
            refresh_once(&app).await;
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
