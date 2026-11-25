//! 事件总线：一条构建的日志既要**实时**推给浏览器（SSE），又要**逐行落库**（回看、审计），
//! 而且两条路上都不能出现明文口令。
//!
//! 三个设计决定：
//!
//! 1. **落库走后台 writer，不在日志调用点同步写 SQLite**。
//!    一条 `make image` 能吐出几万行；如果每行都 `await` 一次 SQLite，日志节奏就把构建节奏卡住了
//!    （远端命令的读取循环里插着磁盘 I/O）。改成"广播先发、writer 攒一批写一次"，
//!    构建结束时统一 `flush().await`，保证状态落库前所有日志已经进去了 —— 不会出现"日志比状态少一截"。
//! 2. **seq 由总线统一分配，DB 里的 seq 与 SSE 的 `id:` 是同一个数**。
//!    断线重连时浏览器带回 `Last-Event-ID`，我们直接从 `build_events` 里捞 `seq > 它` 的行，
//!    不依赖内存 ringbuffer 够不够大（进程重启后也能补，日志本来就在库里）。
//! 3. **脱敏发生在入总线之前**（不是在渲染时才做）。
//!    这样 SSE、SQLite、`tracing` 日志三条出口拿到的是同一份已经打码的文本，
//!    不存在"某条路忘了打码"的可能。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rusqlite::params;
use serde::Serialize;
use futures::stream::{self, Stream};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::build::warn::Warning;
use crate::build::Level;
use crate::db::Db;
use crate::error::ApiError;
use crate::spec::BuildSpec;

/// 单行最长存这么多。runner 那边已经按行截过，这里是最后一道闸（防止别处塞进来一行几 MB 把库撑爆）
pub const MAX_LINE_CHARS: usize = 4000;
/// 进度事件落库的最小间隔（百分比）。实时 SSE 每条都发，库里只留拐点，
/// 否则一次下载能塞进几百条几乎一样的行，日志回看全是噪音。
const PROGRESS_PERSIST_STEP: u64 = 5;
/// 广播缓冲区大小。SSE 卡住时宁可丢实时事件（重连后从库里补），也不要占着内存不放
const BROADCAST_CAPACITY: usize = 1024;

/// 结构化进度（MB / 百分比 / 速率）。库里只存那句人话，`progress` 是实时给前端画进度条用的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProgressInfo {
    pub done: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    pub bytes_per_sec: u64,
    pub what: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    /// 本次构建内单调递增，也是 SSE 的 `id:`
    pub seq: u64,
    pub ts: i64,
    pub level: Level,
    pub stage: String,
    pub line: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<ProgressInfo>,
}

/// 口令打码器。
///
/// 为什么按长度降序替换：PPPoE 口令与 SSID、或者"口令正好是 WiFi 密钥的前缀"这种撞车是真会发生的
/// （同一个人在路由器上设一样的）。短的先替换会把长的打碎成 `***4`，既泄露了一半又难看。
#[derive(Debug, Default, Clone)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 spec 收集三类口令（root、PPPoE、WiFi 密钥）。
    pub fn from_spec(spec: &BuildSpec) -> Self {
        let mut r = Self::new();
        for s in crate::build::overlay::secrets(spec) {
            r.add(&s);
        }
        r
    }

    pub fn add(&mut self, secret: &str) {
        if secret.len() < 3 {
            // 太短的串（比如 "1"）当密钥会把整篇日志打成 ***，反而看不清；这类值也不值得保护
            return;
        }
        if !self.secrets.iter().any(|s| s == secret) {
            self.secrets.push(secret.to_string());
            self.secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }

    /// 把所有已知口令替换成 `***`，再把 URL 里的 `user:pass@` 也打码。
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for s in &self.secrets {
            if out.contains(s.as_str()) {
                out = out.replace(s.as_str(), "***");
            }
        }
        mask_url_credentials(&out)
    }
}

/// 打码 URL 里的账号口令：`https://dl:S3cr3t@host/a.ipk` → `https://dl:***@host/a.ipk`。
/// 主机与路径保留 —— 排查"下载站是不是被换成了镜像"全靠它。
fn mask_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for token in text.split_inclusive(char::is_whitespace) {
        let (body, tail_len) = match token.find(char::is_whitespace) {
            Some(i) => (&token[..i], &token[i..]),
            None => (token, ""),
        };
        let Some(scheme_end) = body.find("://") else {
            out.push_str(token);
            continue;
        };
        let rest = &body[scheme_end + 3..];
        // userinfo 只可能出现在"第一个 / 之前"；那里没有 @ 就不是带凭据的 URL
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let Some(at) = rest[..authority_end].rfind('@') else {
            out.push_str(token);
            continue;
        };
        let userinfo = &rest[..at];
        let masked = match userinfo.find(':') {
            Some(c) => format!("{}:***", &userinfo[..c]),
            None => userinfo.to_string(),
        };
        out.push_str(&body[..scheme_end + 3]);
        out.push_str(&masked);
        out.push_str(&rest[at..]);
        out.push_str(tail_len);
    }
    out
}

enum Msg {
    Ev(Event),
    Ack(oneshot::Sender<()>),
}

/// 一条构建的事件总线。克隆便宜（内部 `Arc`），可以放心传给流水线的各个阶段。
#[derive(Clone)]
pub struct EventBus {
    build_id: Arc<String>,
    seq: Arc<AtomicU64>,
    tx: broadcast::Sender<Event>,
    persist: mpsc::UnboundedSender<Msg>,
    redactor: Arc<RwLock<Redactor>>,
    /// 每种进度（按 what 分组）上次落库的百分比档位
    progress_gate: Arc<RwLock<HashMap<String, u64>>>,
    /// 当前阶段名，由流水线在进阶段时 `set_stage`。
    /// 裸 `line()` / `progress()`（runner 的输出泵、toolchain/artifact 直接调 sink 的那些行）
    /// 本身没有阶段概念，不补一个的话 SSE 与 build_events 里几百行 stage 全空 ——
    /// 实测 24.10.7 carambola2 一次构建 693 行没有阶段，前端没法分组、也统计不出每阶段耗时。
    current_stage: Arc<RwLock<String>>,
    /// 本次构建发过的告警 (code, level)，进构建摘要。
    /// 摘要里没有告警列表的话，用户过完三天回来看这条构建，只能重放几万行日志才知道当时 warn 过什么。
    warnings: Arc<RwLock<Vec<(String, String)>>>,
}

impl EventBus {
    /// 建总线并起 writer 任务。writer 随进程结束自然退出（构建状态由 [`super::queue::recover_interrupted`] 收尾）。
    pub fn new(build_id: &str, db: Db, redactor: Redactor) -> EventBus {
        let (tx, _rx0) = broadcast::channel(BROADCAST_CAPACITY);
        let (persist_tx, persist_rx) = mpsc::unbounded_channel();
        let bus = EventBus {
            build_id: Arc::new(build_id.to_string()),
            seq: Arc::new(AtomicU64::new(0)),
            tx,
            persist: persist_tx,
            redactor: Arc::new(RwLock::new(redactor)),
            progress_gate: Arc::new(RwLock::new(HashMap::new())),
            current_stage: Arc::new(RwLock::new(String::new())),
            warnings: Arc::new(RwLock::new(Vec::new())),
        };
        tokio::spawn(writer(db, bus.build_id.clone(), persist_rx));
        bus
    }

    pub fn build_id(&self) -> &str {
        &self.build_id
    }

    /// 新口令（比如流水线算出哈希之前拿到的 root 明文）随时补进来。
    pub fn add_secret(&self, secret: &str) {
        if secret.is_empty() {
            return;
        }
        self.redactor.write().expect("脱敏锁中毒").add(secret);
    }

    pub fn redact(&self, text: &str) -> String {
        self.redactor.read().expect("脱敏锁中毒").redact(text)
    }

    /// 订阅实时事件流。历史用 [`replay`] 从库里补，两者靠 seq 去重。
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    pub fn info(&self, stage: &str, line: impl AsRef<str>) {
        self.emit(Level::Info, stage, line.as_ref(), None);
    }

    /// 发一条结构化告警。`stage` 只在告警自己没带阶段时兜底（`Warning::stage` 允许为空串）。
    pub fn warn(&self, stage: &str, w: &Warning) {
        let line = match &w.hint {
            Some(h) => format!("{}（建议：{h}）", w.message),
            None => w.message.clone(),
        };
        let stage = if w.stage.is_empty() { stage } else { w.stage };
        self.record_warning(w.code, w.level);
        // code 也进文本：日志纯文本回看（curl SSE、tail 导出）时，用户报障只有一行字，
        // 有 code 我们才能对上是他撞了哪条规则。
        self.emit(w.level, stage, &format!("[{}] {line}", w.code), None);
    }

    pub fn error(&self, stage: &str, line: impl AsRef<str>) {
        self.emit(Level::Error, stage, line.as_ref(), None);
    }

    /// 没有对应 `warn::` 构造函数时的告警入口（例如流水线里就地判断出来的
    /// `symlink_skipped` / `manifest_missing`）。**code 照样要给**：
    /// 这样它会进构建摘要的 warnings 列表，前端与事后排查都能按 code 对上规则。
    pub fn warn_line(&self, stage: &str, code: &str, msg: impl Into<String>) {
        self.record_warning(code, Level::Warn);
        self.emit(Level::Warn, stage, &format!("[{code}] {}", msg.into()), None);
    }

    /// 同 [`Self::warn_line`]，级别 error（结果可疑但不是构建失败时用）。
    pub fn error_line(&self, stage: &str, code: &str, msg: impl Into<String>) {
        self.record_warning(code, Level::Error);
        self.emit(Level::Error, stage, &format!("[{code}] {}", msg.into()), None);
    }

    fn record_warning(&self, code: &str, level: Level) {
        let mut list = self.warnings.write().expect("告警表中毒");
        if !list.iter().any(|(c, _)| c == code) {
            list.push((code.to_string(), level.as_str().to_string()));
        }
    }

    /// 进入某个阶段后调用：之后所有没带阶段的事件都归到它名下。
    pub fn set_stage(&self, stage: &str) {
        *self.current_stage.write().expect("阶段锁中毒") = stage.to_string();
    }

    /// 当前阶段（排查用）。
    pub fn stage(&self) -> String {
        self.current_stage.read().expect("阶段锁中毒").clone()
    }

    /// 发一条事件：脱敏 → 分配 seq → 实时广播 → 排队落库。
    pub fn emit(&self, level: Level, stage: &str, line: &str, progress: Option<ProgressInfo>) {
        self.emit_inner(level, stage, line, progress, true);
    }

    /// `persist=false` 时只广播：进度条要每秒好几帧，库里留那么多行毫无意义。
    /// 注意 **seq 照样分配**，否则实时流的 id 会出现空洞，重连补发的语义就乱了。
    fn emit_inner(
        &self,
        level: Level,
        stage: &str,
        line: &str,
        progress: Option<ProgressInfo>,
        persist: bool,
    ) {
        let red = self.redact(line);
        if red.trim().is_empty() {
            return; // 空行/纯空白不进库也不广播（构建日志里它们是纯噪音）
        }
        let clipped: String = if red.chars().count() > MAX_LINE_CHARS {
            let cut = red.chars().take(MAX_LINE_CHARS).collect::<String>();
            format!("{cut}…（本行已截断，原长 {} 字符）", red.chars().count())
        } else {
            red.trim_end_matches(['\n', '\r']).to_string()
        };
        let ev = Event {
            seq: self.seq.fetch_add(1, Ordering::SeqCst) + 1,
            ts: crate::db::now_ts(),
            level,
            stage: stage.to_string(),
            line: clipped,
            progress,
        };
        let _ = self.tx.send(ev.clone());
        if persist {
            let _ = self.persist.send(Msg::Ev(ev));
        }
    }

    /// 本次构建发过的告警 (code, level)。
    pub fn warning_codes(&self) -> Vec<(String, String)> {
        self.warnings.read().expect("告警表中毒").clone()
    }

    /// 某个 code 是否发过（测试与摘要用）。
    pub fn has_warning(&self, code: &str) -> bool {
        self.warnings.read().expect("告警表中毒").iter().any(|(c, _)| c == code)
    }

    /// 等所有已提交的事件落库。标记构建结束前必须调一次。
    pub async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        if self.persist.send(Msg::Ack(tx)).is_err() {
            return; // writer 已经退了（进程在关），没什么可等的
        }
        let _ = rx.await;
    }
}

impl crate::build::Progress for EventBus {
    fn line(&self, level: Level, text: &str) {
        let stage = self.current_stage.read().expect("阶段锁中毒").clone();
        self.emit(level, &stage, text, None);
    }

    fn progress(&self, done: u64, total: Option<u64>, bytes_per_sec: u64, what: &str) {
        // 实时：每条都发，前端进度条要顺
        let info = ProgressInfo { done, total, bytes_per_sec, what: what.to_string() };
        let line = format_progress(&info);
        // 落库：只在百分比跨过 5% 档位、或者完成时写一条
        let bucket = match total {
            Some(t) if t > 0 => done * 100 / t / PROGRESS_PERSIST_STEP,
            _ => done / (25 * 1024 * 1024),
        };
        let finished = total.map(|t| done >= t).unwrap_or(false);
        let prev = self.progress_gate.read().expect("进度锁中毒").get(what).copied();
        let worth_persisting = finished || prev != Some(bucket);
        if worth_persisting {
            self.progress_gate.write().expect("进度锁中毒").insert(what.to_string(), bucket);
        }
        let stage = self.current_stage.read().expect("阶段锁中毒").clone();
        self.emit_inner(Level::Info, &stage, &line, Some(info), worth_persisting);
    }
}

fn format_progress(p: &ProgressInfo) -> String {
    use crate::runner::human_bytes;
    match p.total {
        Some(t) if t > 0 => format!(
            "{}：{} / {}（{}%，{}/s）",
            p.what,
            human_bytes(p.done),
            human_bytes(t),
            p.done * 100 / t,
            human_bytes(p.bytes_per_sec)
        ),
        _ => format!("{}：{}（{}/s）", p.what, human_bytes(p.done), human_bytes(p.bytes_per_sec)),
    }
}

async fn writer(db: Db, build_id: Arc<String>, mut rx: mpsc::UnboundedReceiver<Msg>) {
    while let Some(first) = rx.recv().await {
        // 攒一批：一次事务写完，避免每行一次 fsync
        let mut batch = Vec::with_capacity(64);
        let mut acks = Vec::new();
        match first {
            Msg::Ev(e) => batch.push(e),
            Msg::Ack(a) => acks.push(a),
        }
        while let Ok(m) = rx.try_recv() {
            match m {
                Msg::Ev(e) => batch.push(e),
                Msg::Ack(a) => acks.push(a),
            }
        }
        if !batch.is_empty() {
            let mut guard = db.lock().await;
            // 落库失败也不要 panic：日志丢了不影响构建结果本身，但要在 tracing 里留痕
            let wrote = guard
                .transaction()
                .and_then(|tx| insert_events(&tx, &build_id, &batch).and_then(|_| tx.commit()));
            if let Err(e) = wrote {
                tracing::warn!(build = %build_id, "写 build_events 失败：{e}");
            }
        }
        for a in acks {
            let _ = a.send(());
        }
    }
}

fn insert_events(tx: &rusqlite::Transaction<'_>, build_id: &str, events: &[Event]) -> rusqlite::Result<()> {
    let mut stmt = tx.prepare(
        "INSERT OR IGNORE INTO build_events (build_id, seq, ts, level, stage, line) VALUES (?1,?2,?3,?4,?5,?6)",
    )?;
    for e in events {
        stmt.execute(params![build_id, e.seq as i64, e.ts, e.level.as_str(), e.stage, e.line])?;
    }
    Ok(())
}

/// 断线补发：把 `seq > after_seq` 的事件按顺序取出来。
pub async fn replay(db: &Db, build_id: &str, after_seq: u64, limit: usize) -> Result<Vec<Event>, ApiError> {
    let guard = db.lock().await;
    let mut stmt = guard
        .prepare("SELECT seq, ts, level, stage, line FROM build_events WHERE build_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3")
        .map_err(|e| ApiError::internal(format!("读取构建事件失败：{e}")))?;
    let rows = stmt
        .query_map(params![build_id, after_seq as i64, limit as i64], |r| {
            Ok(Event {
                seq: r.get::<_, i64>(0)? as u64,
                ts: r.get(1)?,
                level: Level::parse(&r.get::<_, String>(2)?),
                stage: r.get(3)?,
                line: r.get(4)?,
                progress: None, // 库里存的是那句人话；重连的进度条由前端按文本显示
            })
        })
        .map_err(|e| ApiError::internal(format!("读取构建事件失败：{e}")))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| ApiError::internal(format!("读取构建事件失败：{e}")))?);
    }
    Ok(out)
}

/// 这条构建现在的状态（`queued`/`running`/`succeeded`/…）。None 表示 id 不存在 ——
/// SSE 用它区分"没有日志"和"根本没这条构建"。
pub async fn build_status(db: &Db, build_id: &str) -> Result<Option<String>, ApiError> {
    let guard = db.lock().await;
    let s = guard
        .query_row("SELECT status FROM builds WHERE id = ?1", params![build_id], |r| r.get::<_, String>(0))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(ApiError::internal(format!("查询构建状态失败：{other}"))),
        })?;
    Ok(s)
}

/// 某个构建已落库的事件条数（SSE 首帧与"日志完整性"检查用）。
pub async fn count(db: &Db, build_id: &str) -> Result<u64, ApiError> {
    let guard = db.lock().await;
    let n: i64 = guard
        .query_row("SELECT COUNT(*) FROM build_events WHERE build_id = ?1", params![build_id], |r| r.get(0))
        .map_err(|e| ApiError::internal(format!("统计构建事件失败：{e}")))?;
    Ok(n as u64)
}

/// 正在跑的构建 → 它的事件总线。SSE 靠它拿"实时那一段"，历史仍然从库里读。
#[derive(Clone, Default)]
pub struct BusRegistry {
    inner: Arc<RwLock<HashMap<String, EventBus>>>,
}

impl BusRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    /// 流水线开跑时登记；同一个 id 重复登记以最后一次为准（不该发生，但别把旧总线卡在那里）
    pub fn attach(&self, build_id: &str, bus: &EventBus) {
        self.inner.write().expect("总线注册表中毒").insert(build_id.to_string(), bus.clone());
    }
    /// 流水线收尾时摘掉。摘掉后实时流的 `recv()` 会收到 Closed，前端就知道"这轮结束了"。
    pub fn detach(&self, build_id: &str) {
        self.inner.write().expect("总线注册表中毒").remove(build_id);
    }
    pub fn get(&self, build_id: &str) -> Option<EventBus> {
        self.inner.read().expect("总线注册表中毒").get(build_id).cloned()
    }
    pub fn len(&self) -> usize {
        self.inner.read().expect("总线注册表中毒").len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 一次重放读多少行。日志可能有几万行，一次全捞进内存没必要；分页也能让首帧更快到浏览器。
const REPLAY_PAGE: usize = 500;

/// 把某次构建的日志拼成一条流：先补历史（`seq > from`），再接实时，直到这条构建结束。
///
/// 三条要点：
/// - **先订阅再查库**，然后按 seq 去重。反过来写的话，查库和订阅之间产生的行会永久消失。
/// - **广播缓冲溢出（Lagged）不是错误**：回头从库里 `seq > last` 继续捞。
///   所以缓冲开多大只影响"断线瞬间能补多快"，不影响正确性 —— 日志的真相在 SQLite 里。
/// - 读库失败时发一条 error 事件再收尾，而不是把流弄成 TryStream 报错：
///   日志流里最要命的是"浏览器转圈然后啥也没有"，宁可明说读不到。
pub fn tail(db: Db, buses: &BusRegistry, build_id: &str, from: u64) -> impl Stream<Item = Event> + Send + 'static {
    let rx = buses.get(build_id).map(|b| b.subscribe()); // 只留接收端：留着总线克隆就永远等不到 Closed
    let id = build_id.to_string();
    struct Tail {
        db: Db,
        id: String,
        rx: Option<broadcast::Receiver<Event>>,
        pending: VecDeque<Event>,
        last: u64,
        done: bool,
    }
    stream::unfold(
        Tail { db, id, rx, pending: VecDeque::new(), last: from, done: false },
        |mut t| async move {
            loop {
                if t.done {
                    return None;
                }
                if let Some(ev) = t.pending.pop_front() {
                    if ev.seq > t.last {
                        t.last = ev.seq;
                        return Some((ev, t));
                    }
                    continue; // 历史与实时重叠的那几条
                }
                match replay(&t.db, &t.id, t.last, REPLAY_PAGE).await {
                    Ok(batch) if !batch.is_empty() => {
                        t.pending.extend(batch);
                        continue;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(build = %t.id, "重放构建日志失败：{}", e.message());
                        t.done = true;
                        return Some((
                            Event {
                                seq: t.last + 1,
                                ts: crate::db::now_ts(),
                                level: Level::Error,
                                stage: String::new(),
                                line: format!("读取构建日志失败：{}", e.message()),
                                progress: None,
                            },
                            t,
                        ));
                    }
                }
                // 库里没有更多的了 → 有实时源就等下一条
                let recv = match t.rx.as_mut() {
                    Some(rx) => Some(rx.recv().await),
                    None => None,
                };
                match recv {
                    None => return None, // 没有实时源且库已读空 → 这条构建结束了
                    Some(Ok(ev)) => {
                        t.pending.push_back(ev);
                        continue;
                    }
                    Some(Err(broadcast::error::RecvError::Lagged(n))) => {
                        tracing::debug!(build = %t.id, "实时流积压 {n} 条，改从库里补发");
                        continue;
                    }
                    Some(Err(broadcast::error::RecvError::Closed)) => {
                        // 构建收尾了。总线是"先发广播、再落库"的，所以最后几条只能从库里补。
                        t.rx = None;
                        if let Ok(batch) = replay(&t.db, &t.id, t.last, REPLAY_PAGE).await {
                            if !batch.is_empty() {
                                t.pending.extend(batch);
                                continue;
                            }
                        }
                        return None;
                    }
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::Progress;
    use futures::StreamExt;
    use crate::db;
    use crate::spec::{Pppoe, Wifi};

    fn bus() -> (EventBus, Db) {
        let db = db::open_memory().unwrap();
        let bus = EventBus::new("b-1", db.clone(), Redactor::new());
        (bus, db)
    }

    async fn all_lines(db: &Db, id: &str) -> Vec<(i64, String, String, String)> {
        let g = db.lock().await;
        let mut st = g
            .prepare("SELECT seq, level, stage, line FROM build_events WHERE build_id=?1 ORDER BY seq")
            .unwrap();
        let rows = st
            .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap();
        rows.map(|x| x.unwrap()).collect()
    }

    /// 契约点名的 5 类口令变体
    fn tricky_spec() -> BuildSpec {
        BuildSpec {
            root_password: "Adm$in'Pw".into(),
            pppoe: Pppoe { enabled: true, username: "u".into(), password: "p`ss`word".into() },
            wifi: Wifi { ssid: "MyAP".into(), key: "wifiK3y!".into() },
            ..Default::default()
        }
    }

    #[test]
    fn redactor_kills_all_five_variants() {
        let mut r = Redactor::new();
        r.add("p$ssw0rd"); // $
        r.add("Adm'in'Pw"); // 单引号
        r.add("a`b`c"); // 反引号
        r.add("sup3rsecret"); // 藏在 URL 里的口令
        r.add("abc123"); // 与下一条同前缀 → 必须长的先替换
        r.add("abc12345");

        let text = "curl https://dl:sup3rsecret@host/a.ipk -o x; passwd=p$ssw0rd; k=Adm'in'Pw; t=a`b`c; long=abc12345 short=abc123";
        let out = r.redact(text);
        for s in ["p$ssw0rd", "Adm'in'Pw", "a`b`c", "sup3rsecret", "abc12345", "abc123"] {
            assert!(!out.contains(s), "明文还在：{s}\n{out}");
        }
        assert!(out.contains("***"));
        // 主机名与路径要留着，否则没法排查镜像/地址问题
        assert!(out.contains("host/a.ipk"), "{out}");
    }

    #[test]
    fn url_without_credentials_is_left_alone() {
        let mut r = Redactor::new();
        r.add("secret123");
        for url in [
            "https://downloads.immortalwrt.org/releases/24.10.7/sha256sums",
            "git://github.com/x/y",
            "没有 URL 的一行",
        ] {
            assert_eq!(r.redact(url), url, "{url} 被改坏了");
        }
    }

    #[test]
    fn short_and_empty_values_are_not_treated_as_secrets() {
        let mut r = Redactor::new();
        r.add("");
        r.add("ab"); // 两个字符的"密钥"会把正常文本打成筛子
        assert!(r.is_empty());
        assert_eq!(r.redact("ab cd"), "ab cd");
    }

    #[tokio::test]
    async fn every_line_lands_in_db_with_contiguous_seq() {
        let (bus, db) = bus();
        for i in 0..50 {
            bus.info("工具链", format!("第 {i} 行"));
        }
        bus.warn("产物", &crate::build::warn::ib_does_not_produce("initramfs-kernel.bin"));
        bus.error("产物", "make image 失败");
        bus.flush().await;

        let rows = all_lines(&db, "b-1").await;
        assert_eq!(rows.len(), 52);
        assert_eq!(rows[0].0, 1, "seq 从 1 开始，SSE 的 id 才好解释");
        assert!(rows.windows(2).all(|w| w[1].0 == w[0].0 + 1), "seq 必须连续，否则断线补发会漏行");
        assert_eq!(rows[50].1, "warn");
        assert_eq!(rows[51].1, "error");
        // warn 带 code，纯文本回看也能定位规则
        assert!(rows[50].3.contains("ib_does_not_produce"), "{}", rows[50].3);
        assert_eq!(rows[50].2, "产物");
    }

    #[tokio::test]
    async fn db_holds_no_plaintext_password_only_stars() {
        let spec = tricky_spec();
        let dbp = db::open_memory().unwrap();
        let bus = EventBus::new("b-secret", dbp.clone(), Redactor::from_spec(&spec));
        // 覆盖成功标准 7：日志、SSE、build_events 里 grep 明文密码只见 ***
        bus.info("配置注入", format!("写入 PPPoE 账号口令 pppoe:u:{} ", spec.pppoe.password));
        bus.info("配置注入", format!("WiFi 密钥 {}", spec.wifi.key));
        bus.info("root", format!("openssl passwd -6 <<< {}", spec.root_password));
        bus.info("第三方包", format!("https://u:{}@mirror/pkg.ipk", spec.root_password));
        let plain_lines = vec![
            spec.root_password.to_string(),
            format!("前缀{}后缀", spec.root_password),
            spec.pppoe.password.clone(),
            spec.wifi.key.clone(),
        ];
        for l in &plain_lines {
            bus.line(Level::Info, l);
        }
        bus.flush().await;

        let joined = all_lines(&dbp, "b-secret").await.iter().map(|(_, _, _, l)| l.as_str()).collect::<Vec<_>>().join("\n");
        for secret in [&spec.root_password, &spec.pppoe.password, &spec.wifi.key] {
            assert!(!joined.contains(secret.as_str()), "DB 里还有明文口令：{secret}\n{joined}");
        }
        assert!(joined.contains("***"), "全被吞了？应该留下 *** 痕迹");
        // 顺带确认 builds 表的写法：root_pw_hash 只放哈希（这条由 2.7 写，这里只锁住"事件表干净"）
        assert!(joined.contains("openssl passwd -6"), "哈希过程本身要可见：{joined}");
    }

    #[tokio::test]
    async fn secrets_added_later_are_still_masked() {
        let (bus, db) = bus();
        bus.info("root", "临时口令是 L8ter$ecret");
        bus.add_secret("L8ter$ecret");
        bus.info("root", "临时口令是 L8ter$ecret");
        bus.flush().await;
        let rows = all_lines(&db, "b-1").await;
        assert!(rows[0].3.contains("L8ter$ecret"), "登记之前发的内容不追溯（这是设计，不是 bug）");
        assert!(!rows[1].3.contains("L8ter$ecret"));
    }

    #[tokio::test]
    async fn replay_returns_exactly_the_missed_tail() {
        let (bus, db) = bus();
        for i in 0..10 {
            bus.info("阶段", format!("行 {i}"));
        }
        bus.flush().await;

        assert_eq!(count(&db, "b-1").await.unwrap(), 10);
        let tail = replay(&db, "b-1", 7, 1000).await.unwrap();
        assert_eq!(tail.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![8, 9, 10], "Last-Event-ID=7 应补 8 之后全部");
        assert_eq!(tail[0].line, "行 7");
        assert_eq!(tail[0].level, Level::Info);
        // 全部补完
        assert!(replay(&db, "b-1", 10, 1000).await.unwrap().is_empty());
        // 别的构建的事件不会串台
        bus.info("阶段", "另一条");
        bus.flush().await;
        assert_eq!(count(&db, "other").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn live_subscriber_sees_events_in_order() {
        let (bus, _db) = bus();
        let mut rx = bus.subscribe();
        bus.info("a", "一");
        bus.info("a", "二");
        let e1 = rx.recv().await.unwrap();
        let e2 = rx.recv().await.unwrap();
        assert_eq!((e1.seq, e2.seq), (1, 2));
        assert_eq!(e1.line, "一");
        assert!(e1.progress.is_none());
    }

    #[tokio::test]
    async fn bare_progress_lines_inherit_the_stage() {
        // 契约：runner 的输出泵只调 line()/progress()，本身不带阶段。
        // set_stage 之后这些行必须归到当前阶段，否则日志里几百行 stage 为空（真机实测 693 行），
        // 前端分不了组、也统计不出每阶段耗时。
        let (bus, db) = bus();
        bus.set_stage("make image");
        bus.line(Level::Info, "mkdir -p /tmp/x");
        bus.progress(50, Some(100), 1024, "回传固件");
        bus.flush().await;
        let got = replay(&db, "b-1", 0, 100).await.unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().all(|e| e.stage == "make image"), "裸 sink 的行要跟着当前阶段：{:?}", got.iter().map(|e| e.stage.clone()).collect::<Vec<_>>());

        // 换阶段只影响之后的行；显式带阶段的方法不受影响
        bus.set_stage("回传");
        bus.warn_line("产物", "code_x", "我自己带了阶段");
        bus.line(Level::Info, "这一行跟总线走");
        bus.flush().await;
        let got2 = replay(&db, "b-1", 2, 100).await.unwrap();
        assert_eq!(got2.iter().map(|e| e.stage.as_str()).collect::<Vec<_>>(), vec!["产物", "回传"], "{got2:?}");
        assert_eq!(bus.stage(), "回传");
    }

    #[tokio::test]
    async fn progress_is_live_in_full_but_coalesced_in_db() {
        let (bus, db) = bus();
        let mut rx = bus.subscribe();
        let total = 1000u64;
        for i in 1..=100 {
            bus.progress(i * 10, Some(total), 500, "下载 ImageBuilder");
        }
        bus.flush().await;

        let mut live = 0;
        while let Ok(e) = rx.try_recv() {
            if e.progress.is_some() {
                live += 1;
            }
        }
        assert_eq!(live, 100, "实时进度一条都不能少，否则进度条不顺");

        let rows = all_lines(&db, "b-1").await;
        assert!(rows.len() <= 25, "库里只留拐点，实际 {:#?}", rows.len());
        assert!(rows.len() >= 3, "至少要有几个拐点：{rows:?}");
        assert!(rows.last().unwrap().3.contains("100%"), "{}", rows.last().unwrap().3);
        // 落库的每条都要是"能读懂的一句话"，不是裸数字
        assert!(rows[0].3.contains("10 B / 1000 B") && rows[0].3.contains("500 B/s"), "{}", rows[0].3);
    }

    #[tokio::test]
    async fn unknown_total_still_reports_mb() {
        let (bus, db) = bus();
        bus.progress(30 * 1024 * 1024, None, 1024, "回传产物");
        bus.flush().await;
        let rows = all_lines(&db, "b-1").await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].3.contains("30 MB") && rows[0].3.contains("回传产物"), "{}", rows[0].3);
    }

    #[tokio::test]
    async fn blank_and_overlong_lines_are_handled() {
        let (bus, db) = bus();
        bus.info("x", "");
        bus.info("x", "   \n  ");
        let long = "A".repeat(MAX_LINE_CHARS + 500);
        bus.info("x", &long);
        bus.flush().await;
        let rows = all_lines(&db, "b-1").await;
        assert_eq!(rows.len(), 1, "空行不进库（几万行构建日志里空行是纯噪音）");
        assert!(rows[0].3.ends_with("）"), "{}", &rows[0].3[rows[0].3.len() - 40..]);
        assert!(rows[0].3.chars().count() < MAX_LINE_CHARS + 60);
    }

    #[tokio::test]
    async fn registry_only_tracks_live_buses() {
        let db = db::open_memory().unwrap();
        let buses = BusRegistry::new();
        assert!(buses.is_empty());
        let bus = EventBus::new("b-run", db.clone(), Redactor::new());
        buses.attach("b-run", &bus);
        assert_eq!(buses.len(), 1);
        assert!(buses.get("b-run").is_some());
        buses.detach("b-run");
        assert!(buses.get("b-run").is_none(), "摘掉之后实时流就该收到 Closed");
        assert!(buses.is_empty());
    }

    #[tokio::test]
    async fn build_status_tells_missing_id_apart_from_finished() {
        let (bus, dbp) = bus();
        bus.info("x", "一行");
        bus.flush().await;
        let _ = bus;
        // 表里还没插 builds 行 → 视为不存在（SSE 要回 404，而不是给一个空流）
        assert_eq!(build_status(&dbp, "b-1").await.unwrap(), None);
        crate::build::queue::insert_queued(
            &dbp,
            &crate::build::queue::NewBuild {
                id: "b-1".into(),
                spec_json: "{}".into(),
                version: "24.10.7".into(),
                target: "ath79".into(),
                subtarget: "generic".into(),
                profile_key: "8dev_carambola2".into(),
                root_pw_hash: None,
                secret_flags: "{}".into(),
            },
        )
        .await
        .unwrap();
        dbp.lock().await.execute("UPDATE builds SET status='running' WHERE id='b-1'", []).unwrap();
        assert_eq!(build_status(&dbp, "b-1").await.unwrap().as_deref(), Some("running"));
    }

    #[tokio::test]
    async fn tail_replays_history_of_a_finished_build_then_ends() {
        let (bus, dbp) = bus();
        for i in 0..5 {
            bus.info("工具链", format!("行 {i}"));
        }
        bus.flush().await;
        drop(bus); // 构建早就结束了，没有实时总线

        let buses = BusRegistry::new();
        let all: Vec<u64> = tail(dbp.clone(), &buses, "b-1", 0).map(|e| e.seq).collect().await;
        assert_eq!(all, vec![1, 2, 3, 4, 5]);
        // 带 Last-Event-ID 重连：只要没见过的部分
        let tail_seqs: Vec<u64> = tail(dbp.clone(), &buses, "b-1", 3).map(|e| e.seq).collect().await;
        assert_eq!(tail_seqs, vec![4, 5]);
        // 已经看完的 id 再来 → 空流（不是卡住）
        assert_eq!(tail(dbp.clone(), &buses, "b-1", 5).collect::<Vec<_>>().await.len(), 0);
        // 不存在的 id → 空流；404 由 handler 判断（见 api/build_events.rs）
        assert!(tail(dbp.clone(), &buses, "不存在的", 0).collect::<Vec<_>>().await.is_empty());
    }

    #[tokio::test]
    async fn tail_follows_a_running_build_to_its_end() {
        let dbp = db::open_memory().unwrap();
        let buses = BusRegistry::new();
        let bus = EventBus::new("b-live", dbp.clone(), Redactor::new());
        buses.attach("b-live", &bus);

        let mut s = Box::pin(tail(dbp.clone(), &buses, "b-live", 0));
        bus.info("工具链", "开始下载");
        let first = s.next().await.expect("实时事件应立刻到达");
        assert_eq!((first.seq, first.line.as_str()), (1, "开始下载"));
        assert_eq!(first.level, Level::Info);

        bus.info("工具链", "下载中");
        assert_eq!(s.next().await.unwrap().line, "下载中");

        // 收尾：flush 之后才 detach，否则最后一条只能靠实时缓冲，掉了就没了
        bus.info("产物", "构建完成");
        bus.flush().await;
        buses.detach("b-live");
        drop(bus);

        let rest: Vec<(u64, String)> = s.map(|e| (e.seq, e.line)).collect().await;
        assert_eq!(rest, vec![(3, "构建完成".to_string())], "流要自然结束，且收尾那条不能丢");
    }

    /// 实时缓冲（1024）比一次构建的日志行数小得多，所以 Lagged 是常态而不是异常。
    /// 这里逼它溢出，验证补发既没有洞也没有重复 —— 这两点错了前端日志就会"少几行"或"看着跳"。
    #[tokio::test]
    async fn tail_has_no_gap_when_the_broadcast_lags() {
        let dbp = db::open_memory().unwrap();
        let buses = BusRegistry::new();
        let bus = EventBus::new("b-lag", dbp.clone(), Redactor::new());
        buses.attach("b-lag", &bus);

        let mut s = Box::pin(tail(dbp.clone(), &buses, "b-lag", 0));
        bus.info("x", "1");
        assert_eq!(s.next().await.unwrap().seq, 1);

        for i in 2..=3000u64 {
            bus.info("make image", format!("行 {i}"));
        }
        bus.flush().await;
        buses.detach("b-lag");
        drop(bus);

        let mut seqs = vec![1u64];
        while let Some(e) = s.next().await {
            seqs.push(e.seq);
        }
        assert_eq!(seqs.len(), 3000, "一条都不能丢");
        assert_eq!(*seqs.last().unwrap(), 3000);
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "有洞或重复：{:?}", &seqs[..20]);
    }
}
