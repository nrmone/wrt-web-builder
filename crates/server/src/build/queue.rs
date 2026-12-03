//! 串行构建队列 + 重启恢复。
//!
//! 为什么**串行**而不是并发：ImageBuilder 一次 `make image` 会吃满 CPU 与几百 MB 磁盘，
//! 两个构建同时跑的话产物会互相抢 `<IB>/packages/` 这个目录（我们靠它放第三方包），
//! 结果是 A 的固件里混进 B 的包 —— 这种错极难发现。单用户场景串行没有任何损失。
//!
//! 两条不变量：
//! 1. **同时最多一个 `running`**。由"只有一个 worker 任务" + "条件 UPDATE 认领" 两层保证，
//!    后者是为了防止以后有人多开 worker 时静默破约。
//! 2. **进程重启不会留下永远 `running` 的僵尸**。启动时先跑 [`recover_interrupted`]，
//!    把 `running` 一律改成 `interrupted` 并补一条事件说明原因 ——
//!    不这样做的话前端会永远显示"构建中"，而那个任务其实早就死了，只能手动改库。
//!    注意 `queued` **不动**：重启前排队、重启后继续跑是符合预期的。

use std::sync::Arc;

use async_trait::async_trait;
use rusqlite::params;
use serde::Serialize;
use tokio::sync::Notify;

use crate::db::Db;
use crate::error::ApiError;

/// 轮询兜底：新任务通常由 [`Wakeup::wake`] 立刻唤醒，这里只是防止 notify 因边界情况丢掉一次
const POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// 新构建入队需要的字段（其余列有默认值，由流水线跑起来再填）。
#[derive(Debug, Clone)]
pub struct NewBuild {
    pub id: String,
    /// 这条构建属于哪个源（`immortalwrt` | `openwrt`）。
    /// 由 handler 注入，**不在 spec 里**：spec 的字段是"构出来长什么样"，
    /// 源是"从哪拿工具链与包"，两者混在一起会让老配方（没有这个字段）无法解析。
    pub source: String,
    pub spec_json: String,
    pub version: String,
    pub target: String,
    pub subtarget: String,
    pub profile_key: String,
    /// 只存 crypt 哈希，**绝不含明文**
    pub root_pw_hash: Option<String>,
    /// `{pppoe_password,root_password}`：口令本身不存，只记"当时填过哪些"。
    /// 老行里可能还带 `wifi_key`（无线配置已下线），serde 忽略未知键，不用迁移
    pub secret_flags: String,
}

/// 一个构建跑完的结果。
#[derive(Debug, Clone)]
pub struct JobOutcome {
    /// `succeeded` | `failed` | `cancelled`
    pub status: &'static str,
    pub err_code: Option<String>,
    pub err_text: Option<String>,
}

impl JobOutcome {
    pub fn succeeded() -> Self {
        Self { status: "succeeded", err_code: None, err_text: None }
    }
    pub fn failed(code: impl Into<String>, text: impl Into<String>) -> Self {
        Self { status: "failed", err_code: Some(code.into()), err_text: Some(text.into()) }
    }
}

/// 真正干活的东西（流水线在 2.7 里实现这个 trait）。
#[async_trait]
pub trait Job: Send + Sync {
    async fn run(&self, build_id: &str) -> JobOutcome;
}

/// 让 worker 立刻去看新任务，不用等轮询。
#[derive(Clone, Default)]
pub struct Wakeup(Arc<Notify>);

impl Wakeup {
    pub fn wake(&self) {
        // notify_waiters 只叫醒"已经在等"的人；配合 worker 里的 select + 轮询，
        // 不存在"入队发生在两次等待之间结果没人看见"的窗口
        self.0.notify_waiters();
    }
}

/// 入队。`queue_pos` 取"当前最大值 + 1"（单调递增），排队名次由 [`queue_position`] 现算。
pub async fn insert_queued(db: &Db, b: &NewBuild) -> Result<(), ApiError> {
    let guard = db.lock().await;
    let next: i64 = guard
        .query_row("SELECT COALESCE(MAX(queue_pos), 0) + 1 FROM builds", [], |r| r.get(0))
        .map_err(|e| ApiError::internal(format!("计算排队号失败：{e}")))?;
    guard
        .execute(
            "INSERT INTO builds (id, created_at, status, source, version, target, subtarget, profile_key, spec_json, queue_pos, root_pw_hash, secret_flags)
             VALUES (?1,?2,'queued',?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![b.id, crate::db::now_ts(), b.source, b.version, b.target, b.subtarget, b.profile_key, b.spec_json, next, b.root_pw_hash, b.secret_flags],
        )
        .map_err(|e| ApiError::internal(format!("写入构建记录失败：{e}")))?;
    Ok(())
}

/// 这个构建在前面还有几个人（`running` 的那个算第 0 个）。不在队列里（已开始/已结束）返回 None。
pub async fn queue_position(db: &Db, id: &str) -> Result<Option<u64>, ApiError> {
    let guard = db.lock().await;
    position_with(&guard, id).map_err(|e| ApiError::internal(format!("查询排队位置失败：{e}")))
}

fn position_with(conn: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<u64>> {
    let me: Option<(i64, i64)> = conn
        .query_row("SELECT queue_pos, created_at FROM builds WHERE id = ?1 AND status = 'queued'", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
        .ok();
    let Some((pos, created)) = me else { return Ok(None) };
    let ahead: i64 = conn.query_row(
        "SELECT COUNT(*) FROM builds WHERE status='queued' AND (queue_pos < ?1 OR (queue_pos = ?1 AND created_at < ?2))",
        params![pos, created],
        |r| r.get(0),
    )?;
    Ok(Some(ahead as u64 + 1))
}

#[derive(Debug, Clone, Serialize)]
pub struct RunningInfo {
    pub id: String,
    pub stage: String,
    pub started_at: Option<i64>,
    /// 正在跑的那条构建属于哪个源。前端三个页面都靠它显示
    /// 「另一页正在构建（ImmortalWrt 24.10.7 ath79/generic）」——
    /// 串行队列是全局的，不说清楚用户会以为这一页卡住了。
    pub source: String,
    pub version: String,
    pub target: String,
    pub subtarget: String,
    pub profile_key: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueuedInfo {
    pub id: String,
    pub queue_pos: u64,
    /// 排队那条属于哪个源（另一页上要能说"前面还有一条 OpenWrt 的构建在排队"）
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueueStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<RunningInfo>,
    pub queued: Vec<QueuedInfo>,
}

/// 给前端看的队列快照（`/api/builds` 与 `GET /api/queue` 都用它）。
pub async fn status(db: &Db) -> Result<QueueStatus, ApiError> {
    let guard = db.lock().await;
    let running = guard
        .query_row(
            "SELECT id, stage, started_at, source, version, target, subtarget, profile_key FROM builds WHERE status='running' ORDER BY started_at LIMIT 1",
            [],
            |r| {
                Ok(RunningInfo {
                    id: r.get(0)?,
                    stage: r.get(1)?,
                    started_at: r.get(2)?,
                    source: r.get(3)?,
                    version: r.get(4)?,
                    target: r.get(5)?,
                    subtarget: r.get(6)?,
                    profile_key: r.get(7)?,
                })
            },
        )
        .ok();
    let mut stmt = guard
        .prepare("SELECT id, queue_pos, source FROM builds WHERE status='queued' ORDER BY queue_pos, created_at")
        .map_err(|e| ApiError::internal(format!("读取排队列表失败：{e}")))?;
    let queued = stmt
        .query_map([], |r| Ok(QueuedInfo { id: r.get(0)?, queue_pos: r.get::<_, i64>(1)? as u64, source: r.get(2)? }))
        .map_err(|e| ApiError::internal(format!("读取排队列表失败：{e}")))?
        .map(|x| x.map_err(|e| ApiError::internal(format!("读取排队列表失败：{e}"))))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(QueueStatus { running, queued })
}

/// 认领一个排队中的构建并标成 running。没有可跑的就返回 None。
async fn claim_next(db: &Db) -> Result<Option<String>, ApiError> {
    let guard = db.lock().await;
    let id: Option<String> = guard
        .query_row(
            "SELECT id FROM builds WHERE status='queued' ORDER BY queue_pos, created_at LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
    let Some(id) = id else { return Ok(None) };
    // 条件 UPDATE：只有还是 queued 才算认领成功。
    // 现在只有一个 worker，这个条件看起来多余，但以后多开一个 worker 时它就是"同时只跑一个"的唯一防线。
    let taken = guard
        .execute(
            "UPDATE builds SET status='running', started_at=?2, stage='排队' WHERE id=?1 AND status='queued'",
            params![id, crate::db::now_ts()],
        )
        .map_err(|e| ApiError::internal(format!("认领构建失败：{e}")))?;
    Ok((taken == 1).then_some(id))
}

/// 更新当前阶段（前端进度条靠它）
pub async fn set_stage(db: &Db, id: &str, stage: &str) -> Result<(), ApiError> {
    let guard = db.lock().await;
    guard
        .execute("UPDATE builds SET stage=?2 WHERE id=?1 AND status='running'", params![id, stage])
        .map_err(|e| ApiError::internal(format!("更新构建阶段失败：{e}")))?;
    Ok(())
}

/// 收尾。注意只从 running 改：`interrupted`（被重启恢复处理过）不能被迟到的结果覆盖。
pub async fn finish(db: &Db, id: &str, out: &JobOutcome) -> Result<(), ApiError> {
    let guard = db.lock().await;
    let n = guard
        .execute(
            "UPDATE builds SET status=?2, finished_at=?3, err_code=?4, err_text=?5, stage='' WHERE id=?1 AND status='running'",
            params![id, out.status, crate::db::now_ts(), out.err_code, out.err_text],
        )
        .map_err(|e| ApiError::internal(format!("写入构建结果失败：{e}")))?;
    if n == 0 {
        tracing::warn!(build = %id, status = out.status, "构建状态已不是 running（可能被重启恢复改过），结果未覆盖");
    }
    Ok(())
}

/// 进程启动时调用：把上次残留的 `running` 改成 `interrupted`，并补一条事件说明。
///
/// 返回被处理的 id，调用方通常打一条 info 日志。
pub async fn recover_interrupted(db: &Db) -> Result<Vec<String>, ApiError> {
    let mut guard = db.lock().await;
    let ids: Vec<String> = {
        let mut stmt = guard
            .prepare("SELECT id FROM builds WHERE status='running' ORDER BY started_at")
            .map_err(|e| ApiError::internal(format!("查询未完成构建失败：{e}")))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| ApiError::internal(format!("查询未完成构建失败：{e}")))?;
        rows.map(|x| x.map_err(|e| ApiError::internal(format!("查询未完成构建失败：{e}"))))
            .collect::<Result<Vec<_>, _>>()?
    };
    if ids.is_empty() {
        return Ok(ids);
    }
    let tx = guard.transaction().map_err(|e| ApiError::internal(format!("恢复中断构建失败：{e}")))?;
    let now = crate::db::now_ts();
    for id in &ids {
        let n = tx
            .execute(
                "UPDATE builds SET status='interrupted', finished_at=?2, stage='', err_code='server_restarted', err_text=?3
                 WHERE id=?1 AND status='running'",
                params![id, now, "构建在进行中时服务重启了，这条构建没有结果；需要重新发起一次"],
            )
            .map_err(|e| ApiError::internal(format!("恢复中断构建失败：{e}")))?;
        if n == 0 {
            continue;
        }
        // 事件里也要留下这条，否则用户回看日志只看到一半就断了，不知道发生了什么
        let seq: i64 = tx
            .query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM build_events WHERE build_id = ?1", params![id], |r| r.get(0))
            .unwrap_or(1);
        tx.execute(
            "INSERT OR IGNORE INTO build_events (build_id, seq, ts, level, stage, line) VALUES (?1,?2,?3,'error','',?4)",
            params![id, seq, now, "[server_restarted] 服务在本次构建结束前重启，任务已标记为 interrupted；产物可能不完整，请重新构建"],
        )
        .map_err(|e| ApiError::internal(format!("写入恢复事件失败：{e}")))?;
    }
    tx.commit().map_err(|e| ApiError::internal(format!("恢复中断构建失败：{e}")))?;
    Ok(ids)
}

/// 起一个 worker 任务。返回句柄（drop 不会停；要停用 `abort()`）。
pub fn start(db: Db, job: Arc<dyn Job>, wakeup: Wakeup) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match claim_next(&db).await {
                Ok(Some(id)) => {
                    let out = job.run(&id).await;
                    if let Err(e) = finish(&db, &id, &out).await {
                        tracing::error!(build = %id, "写入构建结果失败：{e}");
                    }
                    continue; // 立刻找下一个
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::error!("队列取任务失败：{e}");
                }
            }
            tokio::select! {
                _ = wakeup.0.notified() => {}
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn new_build(id: &str) -> NewBuild {
        NewBuild {
            id: id.to_string(),
            source: "immortalwrt".into(),
            spec_json: "{}".into(),
            version: "24.10.7".into(),
            target: "ath79".into(),
            subtarget: "generic".into(),
            profile_key: "8dev_carambola2".into(),
            root_pw_hash: None,
            secret_flags: "{}".into(),
        }
    }

    async fn rows(db: &Db) -> Vec<(String, String, i64, Option<String>)> {
        let g = db.lock().await;
        let mut st = g.prepare("SELECT id, status, queue_pos, err_code FROM builds ORDER BY queue_pos, created_at").unwrap();
        let out = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        out.map(|x| x.unwrap()).collect()
    }

    /// 假任务：记录"同时有几个在跑"
    struct CountingJob {
        now: Arc<AtomicUsize>,
        max: Arc<AtomicUsize>,
        order: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Job for CountingJob {
        async fn run(&self, id: &str) -> JobOutcome {
            let live = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.max.fetch_max(live, Ordering::SeqCst);
            self.order.lock().unwrap().push(id.to_string());
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = self.now.fetch_sub(1, Ordering::SeqCst);
            if id.ends_with("boom") {
                return JobOutcome::failed("make_image_failed", "make image 退出码 2");
            }
            JobOutcome::succeeded()
        }
    }

    /// (job, 当前并发数, 观测到的最大并发, 执行顺序)
    type Counters = (Arc<dyn Job>, Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<String>>>);

    fn counting() -> Counters {
        let (now, max, order) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(std::sync::Mutex::new(Vec::new())));
        (
            Arc::new(CountingJob { now: now.clone(), max: max.clone(), order: order.clone() }),
            now,
            max,
            order,
        )
    }

    async fn wait_done(db: &Db, n: usize) {
        for _ in 0..200 {
            let g = db.lock().await;
            let pending: i64 = g
                .query_row("SELECT COUNT(*) FROM builds WHERE status IN ('queued','running')", [], |r| r.get(0))
                .unwrap();
            drop(g);
            if pending == 0 && rows(db).await.len() == n {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("构建没收尾：{:?}", rows(db).await);
    }

    #[tokio::test]
    async fn runs_serially_in_arrival_order() {
        let db = db::open_memory().unwrap();
        for i in 1..=4 {
            insert_queued(&db, &new_build(&format!("b{i}"))).await.unwrap();
        }
        let (job, now, max, order) = counting();
        let wakeup = Wakeup::default();
        let handle = start(db.clone(), job, wakeup.clone());

        // 跑的过程中也查一次并发数，别只在最后断言
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let status = super::status(&db).await.unwrap();
        assert!(status.running.is_some() || status.queued.len() < 4, "总得看到 running 或已消费掉的痕迹");
        wakeup.wake();
        wait_done(&db, 4).await;
        handle.abort();

        assert_eq!(max.load(Ordering::SeqCst), 1, "同时只能有一个 running");
        assert_eq!(now.load(Ordering::SeqCst), 0, "跑完之后并发计数要归零");
        assert_eq!(*order.lock().unwrap(), vec!["b1", "b2", "b3", "b4"], "按 queue_pos 顺序跑");
        let r = rows(&db).await;
        assert!(r.iter().all(|(_, s, _, _)| s == "succeeded"), "{r:?}");
    }

    #[tokio::test]
    async fn failure_does_not_block_the_next_one() {
        let db = db::open_memory().unwrap();
        insert_queued(&db, &new_build("b-ok")).await.unwrap();
        insert_queued(&db, &new_build("b-boom")).await.unwrap();
        insert_queued(&db, &new_build("c-ok")).await.unwrap();
        let (job, _, _, _) = counting();
        let handle = start(db.clone(), job, Wakeup::default());
        wait_done(&db, 3).await;
        handle.abort();

        let r = rows(&db).await;
        let boom = r.iter().find(|(id, ..)| id == "b-boom").unwrap();
        assert_eq!(boom.1, "failed");
        assert_eq!(boom.3.as_deref(), Some("make_image_failed"));
        assert_eq!(r.iter().filter(|(_, s, ..)| s == "succeeded").count(), 2);
    }

    #[tokio::test]
    async fn queue_pos_is_monotonic_and_position_is_rank_among_queued() {
        let db = db::open_memory().unwrap();
        for i in 1..=3 {
            insert_queued(&db, &new_build(&format!("q{i}"))).await.unwrap();
        }
        let r = rows(&db).await;
        assert_eq!(r.iter().map(|x| x.2).collect::<Vec<_>>(), vec![1, 2, 3], "queue_pos 单调递增");
        assert_eq!(queue_position(&db, "q3").await.unwrap(), Some(3));

        // 模拟第一个开始跑：剩下的名次要重排（第 0 名是正在跑的）
        set_stage(&db, "q1", "工具链").await.unwrap();
        let g = db.lock().await;
        g.execute("UPDATE builds SET status='running', started_at=1 WHERE id='q1'", []).unwrap();
        drop(g);
        assert_eq!(queue_position(&db, "q1").await.unwrap(), None, "已经在跑的不算排队");
        assert_eq!(queue_position(&db, "q2").await.unwrap(), Some(1));
        assert_eq!(queue_position(&db, "q3").await.unwrap(), Some(2));

        let s = status(&db).await.unwrap();
        assert_eq!(s.running.unwrap().id, "q1");
        assert_eq!(s.queued.iter().map(|q| (q.id.as_str(), q.queue_pos)).collect::<Vec<_>>(), vec![("q2", 2), ("q3", 3)]);

        // 跑完以后再入队，号要接着往后的最大数走（不会跟历史撞号）
        finish(&db, "q1", &JobOutcome::succeeded()).await.unwrap();
        insert_queued(&db, &new_build("q4")).await.unwrap();
        assert_eq!(rows(&db).await.iter().find(|(id, ..)| id == "q4").unwrap().2, 4);
        assert_eq!(queue_position(&db, "q4").await.unwrap(), Some(3), "q2、q3 还在排队，它是第 3 个");

        // 前面清空之后，它就是第 1 个
        {
            let g = db.lock().await;
            g.execute("UPDATE builds SET status='succeeded' WHERE id IN ('q2','q3')", []).unwrap();
        }
        assert_eq!(queue_position(&db, "q4").await.unwrap(), Some(1), "前面没人排队时它就是第 1 个");
        assert_eq!(queue_position(&db, "q1").await.unwrap(), None, "已经跑完的不算排队");
    }

    #[tokio::test]
    async fn restart_marks_running_interrupted_with_an_event() {
        let db = db::open_memory().unwrap();
        for id in ["r1", "r2"] {
            insert_queued(&db, &new_build(id)).await.unwrap();
        }
        insert_queued(&db, &new_build("q-keep")).await.unwrap();
        let g = db.lock().await;
        g.execute("UPDATE builds SET status='running', started_at=100, stage='make image' WHERE id IN ('r1','r2')", [])
            .unwrap();
        g.execute(
            "INSERT INTO build_events (build_id, seq, ts, level, stage, line) VALUES ('r1',1,1,'info','make image','开始')",
            [],
        )
            .unwrap();
        drop(g);

        let recovered = recover_interrupted(&db).await.unwrap();
        assert_eq!(recovered.len(), 2);
        let r = rows(&db).await;
        for id in ["r1", "r2"] {
            let row = r.iter().find(|x| x.0 == id).unwrap();
            assert_eq!(row.1, "interrupted", "{id} 应变 interrupted");
            assert_eq!(row.3.as_deref(), Some("server_restarted"));
            let g = db.lock().await;
            let finished: i64 = g.query_row("SELECT finished_at FROM builds WHERE id=?1", params![id], |x| x.get(0)).unwrap();
            assert!(finished > 0, "finished_at 要填上，前端才知道它结束了");
            let line: String = g
                .query_row("SELECT line || '|' || level FROM build_events WHERE build_id=?1 ORDER BY seq DESC LIMIT 1", params![id], |x| x.get(0))
                .unwrap();
            drop(g);
            assert!(line.contains("server_restarted") && line.ends_with("|error"), "{id} 缺恢复说明：{line}");
        }
        // r1 原来的日志不能被动过
        assert_eq!(db.lock().await.query_row::<i64, _, _>("SELECT COUNT(*) FROM build_events WHERE build_id='r1'", [], |x| x.get(0)).unwrap(), 2);
        // queued 不动，重启后继续跑
        assert_eq!(r.iter().find(|x| x.0 == "q-keep").unwrap().1, "queued");
        // 幂等：第二次没有可处理的
        assert!(recover_interrupted(&db).await.unwrap().is_empty());

        // 恢复过的构建不能被迟到的结果改回去
        finish(&db, "r1", &JobOutcome::succeeded()).await.unwrap();
        assert_eq!(rows(&db).await.iter().find(|x| x.0 == "r1").unwrap().1, "interrupted");
    }

    #[tokio::test]
    async fn worker_starts_idle_and_picks_up_later_work() {
        let db = db::open_memory().unwrap();
        let (job, _, max, order) = counting();
        let wakeup = Wakeup::default();
        let handle = start(db.clone(), job, wakeup.clone());
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(max.load(Ordering::SeqCst), 0, "没任务时不该凭空跑");

        insert_queued(&db, &new_build("late")).await.unwrap();
        wakeup.wake();
        wait_done(&db, 1).await;
        handle.abort();
        assert_eq!(*order.lock().unwrap(), vec!["late"]);
    }

    #[tokio::test]
    async fn stage_updates_only_touch_running_ones() {
        let db = db::open_memory().unwrap();
        insert_queued(&db, &new_build("s1")).await.unwrap();
        set_stage(&db, "s1", "工具链").await.unwrap();
        assert_eq!(rows(&db).await[0].1, "queued", "queued 的阶段不该被改（还没开始）");
        let g = db.lock().await;
        g.execute("UPDATE builds SET status='running' WHERE id='s1'", []).unwrap();
        drop(g);
        set_stage(&db, "s1", "make image").await.unwrap();
        assert_eq!(status(&db).await.unwrap().running.unwrap().stage, "make image");
    }
}
