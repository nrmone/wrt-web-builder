//! P2 构建引擎。
//!
//! 分工（对应 `docs/02` §3 的数据流）：
//! - [`envcheck`]   构建前体检：连接、出网、依赖工具、磁盘、缺 zstd 时自动补
//! - [`toolchain`]  在构建机上下载并解压 ImageBuilder，按 (版本,target,subtarget) 复用
//! - [`overlay`]    生成 `/etc/uci-defaults/zzz-webbuilder`（首次开机生效一次）
//! - [`repo`]       第三方包：下载/解包/扫描/校验，放进 ImageBuilder 的 `packages/`
//! - [`index_fresh`] 官方包索引新鲜度预检（snapshots 的 target/arch 索引不同期会警告）
//! - [`warn`]       告警分级（带 code 的结构化消息）
//! - [`events`]     事件总线：SSE 实时 + 落库 + 脱敏
//! - [`queue`]      串行构建队列与重启恢复
//! - （后续）`repo` 第三方包仓库、
//!   `events` 事件总线、`queue` 串行队列、`pipeline` 阶段编排

pub mod envcheck;
pub mod imagefmt;
pub mod overlay;
pub mod pipeline;
pub mod artifact;
pub mod events;
pub mod queue;
pub mod repo;
pub mod index_fresh;
pub mod retention;
pub mod warn;
pub mod toolchain;

use std::sync::{Arc, Mutex};

/// 事件级别。`build_events.level` 与 SSE 都用这一套（库里存小写字面量，读回也用 [`Level::parse`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }

    /// 从库里读回来。认不出当 info（宁可少报一个红点，也不要因为一条脏数据整个日志打不开）。
    pub fn parse(s: &str) -> Level {
        match s {
            "warn" => Level::Warn,
            "error" => Level::Error,
            _ => Level::Info,
        }
    }
}

/// 阶段进度出口。
///
/// 为什么先立这个 trait 而不是直接用 `build/events.rs`：工具链阶段（2.3）要在事件总线
/// （2.6）之前就能测；而且单测需要一份"把消息收进内存"的实现。
/// 之后 `events::EventBus` 实现它，流水线只认这个 trait。
pub trait Progress: Send + Sync {
    /// 一行日志（已成人话）。不要在这里塞密码。
    fn line(&self, level: Level, text: &str);
    /// 百分比进度。`total=None` 表示对端没给长度，前端只画字节数不画百分比。
    fn progress(&self, done: u64, total: Option<u64>, bytes_per_sec: u64, what: &str);
}

/// 什么都不做的实现（给"只关心结果"的调用方与单测）。
pub struct NullProgress;

impl Progress for NullProgress {
    fn line(&self, _level: Level, _text: &str) {}
    fn progress(&self, _done: u64, _total: Option<u64>, _bytes_per_sec: u64, _what: &str) {}
}

/// 一次进度采样的四个字段：已完成字节、总字节（对端没给就 None）、瞬时速率、在做什么。
pub type ProgressSample = (u64, Option<u64>, u64, String);

/// 把消息收进内存的实现：单测与"构建失败时把摘要塞进 HTTP 错误"都用它。
#[derive(Default)]
pub struct CollectProgress {
    lines: Mutex<Vec<(Level, String)>>,
    progress: Mutex<Vec<ProgressSample>>,
}

impl CollectProgress {
    pub fn lines(&self) -> Vec<(Level, String)> {
        self.lines.lock().expect("锁中毒").clone()
    }

    pub fn texts(&self) -> Vec<String> {
        self.lines.lock().expect("锁中毒").iter().map(|(_, t)| t.clone()).collect()
    }

    pub fn progress_events(&self) -> Vec<ProgressSample> {
        self.progress.lock().expect("锁中毒").clone()
    }

    pub fn has_level(&self, level: Level) -> bool {
        self.lines.lock().expect("锁中毒").iter().any(|(l, _)| *l == level)
    }

    pub fn joined(&self) -> String {
        self.lines
            .lock()
            .expect("锁中毒")
            .iter()
            .map(|(_, t)| t.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Progress for CollectProgress {
    fn line(&self, level: Level, text: &str) {
        self.lines.lock().expect("锁中毒").push((level, text.to_string()));
    }

    fn progress(&self, done: u64, total: Option<u64>, bytes_per_sec: u64, what: &str) {
        self.progress
            .lock()
            .expect("锁中毒")
            .push((done, total, bytes_per_sec, what.to_string()));
    }
}

/// 往下游透传的同时，把每一行**另存一份**在内存里。
///
/// 用途只有一个：`make image` 挂了要给出"第一条真正的报错"，而那句话只能从
/// 这次 make 自己的输出里找。直接翻 `build_events` 会捞到上一阶段我们自己写的
/// info/warn（实测就捞成了"ImageBuilder 缓存 2 个…"那种驴唇不对马嘴的话），
/// 所以这里给 make 单独接一个收集器。
pub struct Tee {
    inner: Arc<dyn Progress>,
    lines: Mutex<Vec<String>>,
}

impl Tee {
    pub fn new(inner: Arc<dyn Progress>) -> Self {
        Self { inner, lines: Mutex::new(Vec::new()) }
    }
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("锁中毒").clone()
    }
}

impl Progress for Tee {
    fn line(&self, level: Level, text: &str) {
        self.lines.lock().expect("锁中毒").push(text.to_string());
        self.inner.line(level, text);
    }

    fn progress(&self, done: u64, total: Option<u64>, bytes_per_sec: u64, what: &str) {
        self.inner.progress(done, total, bytes_per_sec, what);
    }
}

/// 把 runner 的"命令输出流 / 传输进度"接到事件总线。
///
/// 为什么要单独 spawn：`exec_stream` / `download` 是 await 到底的，输出通过 channel 出来；
/// 不并发读的话日志就不能边跑边看。
///
/// 用完必须 `finish().await`：pump 要等 channel 关闭才退出。不等它就标构建结束的话，
/// 最后几行日志会晚于状态落库 —— 用户看到"已失败"却看不到那句真正的报错。
pub struct Bridge {
    exec: Option<crate::runner::ExecTx>,
    progress: Option<crate::runner::ProgressTx>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Bridge {
    pub fn new(sink: Arc<dyn Progress>) -> Self {
        let (exec_tx, mut exec_rx) = crate::runner::exec_channel();
        let (prog_tx, mut prog_rx) = crate::runner::progress_channel();
        let (s1, s2) = (sink.clone(), sink.clone());
        let mut tasks = Vec::new();
        tasks.push(tokio::spawn(async move {
            while let Some(chunk) = exec_rx.recv().await {
                let line = match chunk {
                    // 远端 stderr 不等于失败（很多工具往 stderr 写正常进度），
                    // 所以统一按 info 发，失败由流水线用退出码判定。
                    crate::runner::ExecChunk::Out(l) | crate::runner::ExecChunk::Err(l) => l,
                };
                if !crate::runner::is_known_noise(&line) {
                    s1.line(Level::Info, &line);
                }
            }
        }));
        tasks.push(tokio::spawn(async move {
            while let Some(p) = prog_rx.recv().await {
                s2.progress(p.done, p.total, p.bytes_per_sec, &p.what);
            }
        }));
        Self { exec: Some(exec_tx), progress: Some(prog_tx), tasks }
    }

    pub fn exec_tx(&self) -> &crate::runner::ExecTx {
        self.exec.as_ref().expect("Bridge 已经 finish 过了")
    }

    pub fn progress_tx(&self) -> &crate::runner::ProgressTx {
        self.progress.as_ref().expect("Bridge 已经 finish 过了")
    }

    /// 关掉发送端并等 pump 把剩余消息搬完。
    pub async fn finish(mut self) {
        self.exec.take();
        self.progress.take();
        for t in self.tasks.drain(..) {
            let _ = t.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_progress_records_levels() {
        let p = CollectProgress::default();
        p.line(Level::Info, "开始");
        p.line(Level::Warn, "磁盘紧张");
        p.progress(1024, Some(2048), 512, "下载 ImageBuilder");
        assert!(p.has_level(Level::Warn));
        assert!(!p.has_level(Level::Error));
        assert_eq!(p.texts(), vec!["开始", "磁盘紧张"]);
        let ev = p.progress_events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].1, Some(2048));
        assert_eq!(ev[0].3, "下载 ImageBuilder");
    }
}
