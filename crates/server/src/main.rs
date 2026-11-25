use std::sync::Arc;

use salvo::prelude::*;

use iwrt_builder::api;
use iwrt_builder::app::{set_app, App};
use iwrt_builder::config::Config;
use iwrt_builder::db;
use iwrt_builder::meta::MetaService;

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
    tracing::info!(
        listen = %cfg.listen,
        data_dir = %cfg.data_dir.display(),
        download_base = %cfg.download_base,
        builder = %format!("{}@{}:{}", cfg.ssh.user, cfg.ssh.host, cfg.ssh.port),
        "启动 ImmortalWrt 固件构建工具（P1：元数据层）"
    );
    if cfg.ssh.password.is_empty() {
        tracing::warn!("IWRT_SSH_PASSWORD 未设置：P2 的构建功能连不上构建机（元数据功能不受影响）");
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
    });
    set_app(app.clone());

    if cfg.auto_refresh {
        spawn_refresh_job(app.clone());
    } else {
        tracing::info!("IWRT_AUTO_REFRESH=0：跳过启动抓取，版本列表要手动 POST /api/refresh?scope=versions");
    }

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
