//! 构建执行抽象：把"在远端机器上跑命令、传文件"这件事收在一个 trait 后面。
//!
//! 本期只有 [`ssh::SshRunner`]（SSH 密码认证 + exec 流式 + SFTP）。之所以抽 trait，
//! 是因为 `内部决策记录 05` Q1 保留了"将来加本机构建实现"的可能：那样只需再加一个文件，
//! 流水线（`build/pipeline.rs`）不用改。
//!
//! 设计上刻意保持"薄"：这里只懂"跑命令 / 传文件 / 问大小"，不懂 ImageBuilder、
//! 不懂构建阶段。阶段编排全在 `build/` 里，这样单元测试能脱离真机构建跑。

pub mod ssh;

use std::path::Path;

use async_trait::async_trait;
use tokio::sync::mpsc;

/// 单行日志的最大长度。超过就截断 —— 构建工具偶尔会吐超长行（进度条回车拼接、
/// 依赖图），原样落库会把日志页撑爆、SSE 一帧几十 MB。
pub const MAX_LINE_CHARS: usize = 4_000;

/// 错误类别。上层（`/api/env-check`、告警分级）靠它决定"是让用户改配置，
/// 还是构建参数有问题"，所以必须能机械区分，不能只靠读文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunErrorKind {
    /// 网络层连不上（端口没开、地址错、防火墙）
    Connect,
    /// 连上了但认证被拒（口令错、账号被限制）
    Auth,
    /// 超时
    Timeout,
    /// 命令跑完了但退出码非 0
    Exit,
    /// SFTP 子系统中途出错（路径不存在、权限、服务端拒绝）
    Sftp,
    /// 本工具所在机器的文件读写问题
    LocalIo,
    /// 其它 SSH 协议层问题
    Protocol,
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("连不上构建机 {addr}：{reason}")]
    Connect { addr: String, reason: String },

    #[error("构建机认证失败（用户 {user}）：{reason}")]
    Auth { user: String, reason: String },

    #[error("构建机操作超时（{secs}s）：{what}")]
    Timeout { secs: u64, what: String },

    /// 命令失败。`stderr_first` 只放第一行有效错误 —— 完整日志在事件流里，
    /// 错误文案要短到能直接放进一行提示。
    #[error("远端命令失败（退出码 {code}）：{cmd}\n  stderr: {stderr_first}")]
    Exit {
        code: i32,
        cmd: String,
        stderr_first: String,
    },

    #[error("SFTP 错误：{reason}")]
    Sftp { reason: String },

    #[error("本地文件读写失败 {path}：{source}")]
    LocalIo {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("SSH 协议错误：{0}")]
    Protocol(#[from] russh::Error),
}

impl RunError {
    pub fn kind(&self) -> RunErrorKind {
        match self {
            RunError::Connect { .. } => RunErrorKind::Connect,
            RunError::Auth { .. } => RunErrorKind::Auth,
            RunError::Timeout { .. } => RunErrorKind::Timeout,
            RunError::Exit { .. } => RunErrorKind::Exit,
            RunError::Sftp { .. } => RunErrorKind::Sftp,
            RunError::LocalIo { .. } => RunErrorKind::LocalIo,
            RunError::Protocol(err) => {
                // russh 把 TCP 层的失败也塞进 Error::IO，这里要还原成"连不上"，
                // 否则用户看到的是一句没头没尾的协议错误，不知道去查端口还是查口令。
                if matches!(err, russh::Error::IO(_)) {
                    RunErrorKind::Connect
                } else {
                    RunErrorKind::Protocol
                }
            }
        }
    }

    /// 这类错误能不能靠"重连一次"救回来。认证失败、命令非 0 都**不该**重试：
    /// 前者重试只会再失败一次并拖慢报错，后者会把同一条命令跑两遍。
    pub fn is_retriable(&self) -> bool {
        matches!(
            self.kind(),
            RunErrorKind::Connect | RunErrorKind::Protocol | RunErrorKind::Sftp
        )
    }
}

/// 一条命令跑完后的完整输出。
#[derive(Debug, Clone, Default)]
pub struct ExecOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ExecOutput {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    /// stderr 里第一行非空文本（没有就退回 stdout）。用于把错误讲成人话。
    pub fn first_problem_line(&self) -> String {
        for src in [&self.stderr, &self.stdout] {
            if let Some(line) = src
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !is_known_noise(l))
            {
                return line.chars().take(300).collect();
            }
        }
        "（无输出）".to_string()
    }
}

/// 构建工具输出里常见、但对我们无害的噪音。判定为噪音的行不进错误文案。
/// 来源见 `内部设计记录 04` §4.3 ⑦（在真机构建日志里实测到）。
pub fn is_known_noise(line: &str) -> bool {
    const NOISE: &[&str] = &[
        "perl: warning: Setting locale failed",
        "perl: warning: Please check that your locale settings",
        "perl: warning: Falling back to the standard locale",
        "WARNING: can't open config file:",
    ];
    NOISE.iter().any(|n| line.contains(n))
}

/// 命令执行期间的实时输出（已按行切好）。
#[derive(Debug, Clone)]
pub enum ExecChunk {
    /// stdout 的一行
    Out(String),
    /// stderr 的一行
    Err(String),
}

pub type ExecTx = mpsc::UnboundedSender<ExecChunk>;

/// 文件传输进度（上传/下载共用）。`total` 为 `None` 表示对端没给长度。
#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub done: u64,
    pub total: Option<u64>,
    pub bytes_per_sec: u64,
    /// 人话标签，例如 "下载 ImageBuilder"
    pub what: String,
}

impl TransferProgress {
    /// 0.0~1.0；不知道总长时为 None（前端就不画百分比条，只画字节数）。
    pub fn fraction(&self) -> Option<f64> {
        self.total
            .filter(|t| *t > 0)
            .map(|t| self.done as f64 / t as f64)
    }
}

pub type ProgressTx = mpsc::UnboundedSender<TransferProgress>;

/// 建一对命令输出通道（给 [`crate::build::Bridge`] 用；不把 mpsc 类型细节漏出去）
pub fn exec_channel() -> (ExecTx, mpsc::UnboundedReceiver<ExecChunk>) {
    mpsc::unbounded_channel()
}

/// 建一对传输进度通道。
pub fn progress_channel() -> (ProgressTx, mpsc::UnboundedReceiver<TransferProgress>) {
    mpsc::unbounded_channel()
}

/// 远端执行器。实现者要保证：**同一个 Runner 可以被并发调用**
/// （工具链阶段就是"后台下载 + 前台轮询大小"同时跑）。
#[async_trait]
pub trait Runner: Send + Sync {
    /// 跑一条命令，输出逐行推给 `tx`，返回退出码。
    ///
    /// 不因为退出码非 0 而返回 Err —— 长命令的失败要由流水线结合上下文判断
    /// （见 `exec_checked`）。
    async fn exec_stream(
        &self,
        cmd: &str,
        tx: Option<&ExecTx>,
        timeout: Option<std::time::Duration>,
    ) -> Result<i32, RunError>;

    /// 跑一条命令并把输出全部收集回来。
    async fn exec(&self, cmd: &str) -> Result<ExecOutput, RunError> {
        let (tx, mut rx) = mpsc::unbounded_channel::<ExecChunk>();
        let code = self.exec_stream(cmd, Some(&tx), None).await?;
        let mut out = ExecOutput {
            code,
            ..Default::default()
        };
        while let Ok(chunk) = rx.try_recv() {
            match chunk {
                ExecChunk::Out(s) => {
                    out.stdout.push_str(&s);
                    out.stdout.push('\n');
                }
                ExecChunk::Err(s) => {
                    out.stderr.push_str(&s);
                    out.stderr.push('\n');
                }
            }
        }
        Ok(out)
    }

    /// 跑一条命令，退出码非 0 直接转成 `RunError::Exit`。
    async fn exec_checked(&self, cmd: &str) -> Result<ExecOutput, RunError> {
        let out = self.exec(cmd).await?;
        if out.ok() {
            return Ok(out);
        }
        Err(RunError::Exit {
            code: out.code,
            cmd: cmd.to_string(),
            stderr_first: out.first_problem_line(),
        })
    }

    /// 上传本地文件到远端路径（覆盖写）。
    async fn upload(
        &self,
        local: &Path,
        remote: &str,
        tx: Option<&ProgressTx>,
    ) -> Result<(), RunError>;

    /// 下载远端文件到本地路径。
    async fn download(
        &self,
        remote: &str,
        local: &Path,
        tx: Option<&ProgressTx>,
    ) -> Result<(), RunError>;

    /// 远端文件大小；不存在时返回 `Ok(None)`（调用方据此判断"还没开始下载"）。
    async fn remote_size(&self, remote: &str) -> Result<Option<u64>, RunError>;

    /// 远端路径是否存在（文件、目录都算）。
    async fn remote_exists(&self, remote: &str) -> Result<bool, RunError>;

    /// 断开缓存连接，下次调用时重连。构建结束或检测到坏连接时调。
    fn reset(&self);

    // ---- 以下都是基于上面几个原语的组合，实现者不用重复写 ----

    async fn mkdir_p(&self, remote: &str) -> Result<(), RunError> {
        self.exec_checked(&format!("mkdir -p {}", crate::spec::sh_quote(remote)))
            .await?;
        Ok(())
    }

    /// 删除远端文件或目录。**路径必须落在允许的前缀里**，见
    /// [`assert_under_prefix`]：这里防的是我们自己把变量拼错成 `/`。
    async fn rm_rf(&self, remote: &str, allowed_prefix: &str) -> Result<(), RunError> {
        let path = assert_under_prefix(remote, allowed_prefix)?;
        self.exec_checked(&format!("rm -rf {}", crate::spec::sh_quote(&path)))
            .await?;
        Ok(())
    }

    /// 把一段文本写成远端文件（父目录自动建）。用于 overlay 脚本、spec 快照。
    async fn write_text(&self, remote: &str, content: &str) -> Result<(), RunError> {
        let tmp = std::env::temp_dir().join(format!(
            "iwrt-write-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::write(&tmp, content.as_bytes())
            .await
            .map_err(|source| RunError::LocalIo {
                path: tmp.display().to_string(),
                source,
            })?;
        let result = self.upload(&tmp, remote, None).await;
        let _ = tokio::fs::remove_file(&tmp).await;
        result
    }
}

/// 校验 `path` 确实位于 `prefix` 之下，返回规范化后的路径。
///
/// 为什么要有这个：流水线里到处是 `rm -rf <远端目录>`，一旦前缀变量因为
/// 配置缺失变成空串或 `/`，就会把构建机的工作根目录整个删掉。宁可在这里
/// 报一句难看的错，也不去赌。
pub fn assert_under_prefix(path: &str, prefix: &str) -> Result<String, RunError> {
    let prefix = prefix.trim_end_matches('/');
    let path = path.trim_end_matches('/');
    if prefix.is_empty() || prefix == "/" || path.is_empty() {
        return Err(RunError::Sftp {
            reason: format!("拒绝删除：前缀不合法（prefix={prefix:?} path={path:?}）"),
        });
    }
    if path == prefix || path.starts_with(&format!("{prefix}/")) {
        Ok(path.to_string())
    } else {
        Err(RunError::Sftp {
            reason: format!("拒绝删除 {path:?}：不在允许的前缀 {prefix:?} 之内"),
        })
    }
}

/// 把字节数写成给日志/前端看的文案（整数优先，够小才保留一位小数）。
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    // 一位小数，整值不带 ".0"：进度行里 "100.8 MB" 比 "101 MB" 好核对，
    // 而 "2 GB" 比 "2.0 GB" 更像人写的。
    let num = format!("{v:.1}").trim_end_matches(".0").to_string();
    format!("{num} {}", UNITS[unit])
}

/// 单行截断（按字符，保证 UTF-8 安全）。`exec_stream` 的实现与测试共用。
pub fn clamp_line(line: &str) -> String {
    if line.chars().count() <= MAX_LINE_CHARS {
        return line.to_string();
    }
    let mut kept: String = line.chars().take(MAX_LINE_CHARS).collect();
    kept.push_str("…(行已截断)");
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_long_lines_without_splitting_multibyte() {
        // 中文按字符数截断，不能按字节切坏 UTF-8（切坏了 SSE 会整帧丢）
        let line = "长".repeat(MAX_LINE_CHARS + 100);
        let cut = clamp_line(&line);
        assert!(cut.chars().count() <= MAX_LINE_CHARS + 20);
        assert!(cut.ends_with("…(行已截断)"));
        assert!(std::str::from_utf8(cut.as_bytes()).is_ok());
    }

    #[test]
    fn rm_rf_refuses_paths_outside_prefix() {
        assert_eq!(
            assert_under_prefix("/opt/wrtbuilder/builds/abc", "/opt/wrtbuilder").unwrap(),
            "/opt/wrtbuilder/builds/abc"
        );
        // 前缀本身不许删
        assert!(assert_under_prefix("/opt/wrtbuilder", "/opt/wrtbuilder").is_ok());
        // 这三种都是真实的误删场景
        assert!(assert_under_prefix("/", "/opt/wrtbuilder").is_err());
        assert!(assert_under_prefix("/opt/wrtbuilderX/secret", "/opt/wrtbuilder").is_err());
        assert!(assert_under_prefix("/home/builder", "").is_err());
    }

    #[test]
    fn humanizes_sizes() {
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(1024), "1 KB");
        assert_eq!(human_bytes(105_680_439), "100.8 MB");
        assert_eq!(human_bytes(2 * 1024 * 1024 * 1024), "2 GB");
    }

    #[test]
    fn noise_lines_are_recognised() {
        assert!(is_known_noise("perl: warning: Setting locale failed."));
        assert!(is_known_noise(
            "WARNING: can't open config file: /mnt/disk/openwrt/staging_dir/host/etc/ssl/openssl.cnf"
        ));
        assert!(!is_known_noise(
            "Package 'mihomo' not found in root package list"
        ));
    }
}
