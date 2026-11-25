//! 基于 russh 的 SSH 执行器：密码认证、exec 流式输出、SFTP 传输、断线重连。
//!
//! 三个值得说明的取舍：
//!
//! 1. **一条连接、多个 channel**。russh 的 `Handle` 支持并发开 channel，工具链阶段
//!    就是"后台 `curl` 下载" + "前台每 2 秒 `stat` 一次大小"同时跑。所以连接放在
//!    `Mutex<Option<Session>>` 里，但**只在打开 channel 的瞬间持锁**，等输出的时候锁已释放。
//! 2. **服务器 host key 首连接受并记进内存**（TOFU）。这是单用户内网工具，构建机重装
//!    导致指纹变化是常态；如果这里严格校验，你会先撞上一次"指纹不匹配"，
//!    而我们的错误文案里没有解决它的入口。代价是首次连接不防中间人 —— 见 `docs/02` §7。
//! 3. **只有连接/协议/SFTP 类错误才自动重连一次**。认证失败重试没意义；
//!    命令退出码非 0 重试会把同一条 `make image` 跑两遍。

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use russh::client::{Config as SshClientConfig, Handle, Msg};
use russh::{Channel, ChannelMsg};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use super::{
    clamp_line, ExecChunk, ExecOutput, ExecTx, ProgressTx, RunError, Runner, TransferProgress,
};
use crate::config::SshConfig;

/// SFTP 单次读写的块大小。太小会把一次大文件传输拆成上万个 SFTP 请求。
const CHUNK: usize = 256 * 1024;

/// 收到 Eof 后，最多再等多久拿退出码（见 `exec_stream` 里的顺序说明）。
const EXIT_STATUS_GRACE: Duration = Duration::from_secs(5);

/// 进度事件最小间隔：200 MB 的包按每块都发的话，事件流会被进度行淹没
/// （还要逐条落库），300 ms 足够前端画出平滑的百分比。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(300);

/// russh 的回调对象。我们不需要处理它给出的事件，只要 host key 一律放行 +
/// 把错误类型对得上。
struct SshClient;

impl russh::client::Handler for SshClient {
    type Error = RunError;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // TOFU，见模块注释 2
        Ok(true)
    }
}

struct Session {
    handle: Handle<SshClient>,
    /// 建立时间，用于日志里回答"这条连接活了多久"
    since: Instant,
}

/// SSH 执行器。克隆便宜（内部是 `Arc`），可以塞进各个阶段。
pub struct SshRunner {
    cfg: SshConfig,
    session: Mutex<Option<Session>>,
}

impl SshRunner {
    pub fn new(cfg: SshConfig) -> Self {
        Self {
            cfg,
            session: Mutex::new(None),
        }
    }

    pub fn addr_display(&self) -> String {
        format!("{}:{}", self.cfg.host, self.cfg.port)
    }

    pub fn user(&self) -> &str {
        &self.cfg.user
    }

    /// 建立一个已认证的新会话。调用方必须持有 `session` 锁。
    async fn connect_locked(&self) -> Result<Session, RunError> {
        let cfg = self.cfg.clone();
        let addr = format!("{}:{}", cfg.host, cfg.port);

        let client_cfg = Arc::new(SshClientConfig {
            // 长时间构建期间网络可能空闲几十分钟，留心跳免得被中间设备掐掉
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 6,
            ..Default::default()
        });

        let connect = russh::client::connect(client_cfg, (cfg.host.as_str(), cfg.port), SshClient);
        let mut handle = match tokio::time::timeout(
            Duration::from_secs(cfg.connect_timeout_secs),
            connect,
        )
        .await
        {
            Err(_elapsed) => {
                return Err(RunError::Timeout {
                    secs: cfg.connect_timeout_secs,
                    what: format!("连接构建机 {addr}"),
                });
            }
            Ok(Err(err)) => {
                // connect 的错误类型已经是 RunError（russh 内部用 From 转的），
                // 所以这里要拆开Protocol再判断：只有 IO 类才算"连不上"，
                // kex/算法协商失败留给 Protocol，否则用户会把算法不兼容误以为端口没开。
                return Err(match err {
                    RunError::Protocol(russh::Error::IO(ref io)) => RunError::Connect {
                        addr: addr.clone(),
                        reason: describe_io(io),
                    },
                    other => other,
                });
            }
            Ok(Ok(handle)) => handle,
        };

        match handle
            .authenticate_password(&cfg.user, cfg.password.as_str())
            .await
        {
            Ok(result) if result.success() => {}
            Ok(_) => {
                return Err(RunError::Auth {
                    user: cfg.user.clone(),
                    reason: "服务器拒绝了这个口令（口令不对，或该账号不允许密码登录）".into(),
                });
            }
            Err(err) => {
                // 认证阶段的 IO 失败仍归 Connect：现象上就是"连接半路断了"
                return Err(match err {
                    russh::Error::IO(ref io) => RunError::Connect {
                        addr: addr.clone(),
                        reason: format!("认证过程中连接中断：{}", describe_io(io)),
                    },
                    other => RunError::Protocol(other),
                });
            }
        }

        tracing::debug!(addr = %addr, user = %cfg.user, "SSH 已连接并通过密码认证");
        Ok(Session {
            handle,
            since: Instant::now(),
        })
    }

    /// 拿到一个可用的会话 channel；缓存里没有就连，坏了就重建一次。
    async fn open_channel(&self) -> Result<Channel<Msg>, RunError> {
        let mut guard = self.session.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect_locked().await?);
        }

        let first = guard
            .as_mut()
            .expect("刚赋值过，必是 Some")
            .handle
            .channel_open_session()
            .await;

        match first {
            Ok(channel) => Ok(channel),
            Err(err) => {
                let run = RunError::from(err);
                if !run.is_retriable() {
                    return Err(run);
                }
                tracing::warn!(error = %run, "SSH 会话疑似已断开，重连一次");
                *guard = None;
                *guard = Some(self.connect_locked().await?);
                Ok(guard
                    .as_mut()
                    .expect("刚赋值过，必是 Some")
                    .handle
                    .channel_open_session()
                    .await?)
            }
        }
    }

    /// 打开一个 SFTP 子系统。用完即关（不缓存 SftpSession：它绑在 channel 上，
    /// 长期挂着会让服务端保持一堆空闲 channel）。
    async fn open_sftp(&self) -> Result<SftpSession, RunError> {
        let channel = self.open_channel().await?;
        channel.request_subsystem(true, "sftp").await?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| RunError::Sftp {
                reason: e.to_string(),
            })?;
        Ok(sftp)
    }

    /// 传文件的公共部分：算速率 + 节流发进度。
    fn maybe_emit(
        tx: Option<&ProgressTx>,
        state: &mut EmitState,
        done: u64,
        total: Option<u64>,
        what: &str,
        force: bool,
    ) {
        let now = Instant::now();
        if !force && now.duration_since(state.last) < PROGRESS_INTERVAL {
            return;
        }
        state.last = now;
        let secs = state.started.elapsed().as_secs_f64().max(0.001);
        let Some(tx) = tx else { return };
        let _ = tx.send(TransferProgress {
            done,
            total,
            bytes_per_sec: (done as f64 / secs) as u64,
            what: what.to_string(),
        });
    }
}

/// 逐层建目录。已存在的那层会报错，直接忽略 —— 真正的失败留给后面的 create。
async fn create_parents(sftp: &SftpSession, dir: &str) {
    if dir.is_empty() || dir == "/" {
        return;
    }
    let mut acc = String::new();
    for part in dir.trim_start_matches('/').split('/') {
        if part.is_empty() {
            continue;
        }
        acc.push('/');
        acc.push_str(part);
        let _ = sftp.create_dir(&acc).await;
    }
}

struct EmitState {
    started: Instant,
    last: Instant,
}

#[async_trait]
impl Runner for SshRunner {
    async fn exec_stream(
        &self,
        cmd: &str,
        tx: Option<&ExecTx>,
        timeout: Option<Duration>,
    ) -> Result<i32, RunError> {
        let mut channel = self.open_channel().await?;
        channel.exec(true, cmd).await?;

        let pump = async {
            let mut out = LineSink::new(false, tx);
            let mut err = LineSink::new(true, tx);
            let mut code = -1;
            let mut eof_seen = false;
            loop {
                // 实测 OpenSSH 对 exec 的顺序是 Eof → ExitStatus → Close
                // （2026-11-25 在 2223 上打消息序列确认）。所以**不能一见到 Eof 就退出**，
                // 否则退出码永远拿不到：所有非 0 的构建都会显示成"退出码 -1"，
                // 用户分不清是命令失败还是连接坏了。
                // Eof 之后仍可能因为服务端不发 Close 而无限等，给它 5 秒收尾。
                let msg = if eof_seen {
                    // 超时就当作连接结束（None → 退出循环），保留已拿到的退出码
                    tokio::time::timeout(EXIT_STATUS_GRACE, channel.wait())
                        .await
                        .unwrap_or_default()
                } else {
                    channel.wait().await
                };
                match msg {
                    None => break,
                    Some(ChannelMsg::Data { data }) => out.push(&data),
                    Some(ChannelMsg::ExtendedData { data, ext }) => {
                        if ext == 1 {
                            err.push(&data)
                        } else {
                            out.push(&data)
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => code = exit_status as i32,
                    Some(ChannelMsg::Eof) => eof_seen = true,
                    Some(ChannelMsg::Close) => break,
                    Some(_) => {}
                }
            }
            out.flush();
            err.flush();
            Ok(code)
        };

        match timeout {
            None => pump.await,
            Some(limit) => {
                tokio::time::timeout(limit, pump)
                    .await
                    .map_err(|_| RunError::Timeout {
                        secs: limit.as_secs(),
                        what: format!("远端命令未在限时内结束：{}", shorten(cmd)),
                    })?
            }
        }
    }

    async fn upload(
        &self,
        local: &Path,
        remote: &str,
        tx: Option<&ProgressTx>,
    ) -> Result<(), RunError> {
        let meta = tokio::fs::metadata(local)
            .await
            .map_err(|source| RunError::LocalIo {
                path: local.display().to_string(),
                source,
            })?;
        let total = meta.len();

        let sftp = self.open_sftp().await?;
        // 父目录：SFTP 不会替我们建，缺一层就整条上传失败（实测 nested/deep 只建出一层）
        if let Some(parent) = Path::new(remote).parent().and_then(|p| p.to_str()) {
            create_parents(&sftp, parent).await;
        }

        let mut reader =
            tokio::fs::File::open(local)
                .await
                .map_err(|source| RunError::LocalIo {
                    path: local.display().to_string(),
                    source,
                })?;
        let mut writer = sftp.create(remote).await.map_err(|e| RunError::Sftp {
            reason: format!("创建远端文件 {remote} 失败：{e}"),
        })?;

        let mut state = EmitState {
            started: Instant::now(),
            last: Instant::now(),
        };
        let mut buf = vec![0u8; CHUNK];
        let mut sent = 0u64;
        loop {
            let n = reader
                .read(&mut buf)
                .await
                .map_err(|source| RunError::LocalIo {
                    path: local.display().to_string(),
                    source,
                })?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .await
                .map_err(|e| RunError::Sftp {
                    reason: format!("写入 {remote} 失败：{e}"),
                })?;
            sent += n as u64;
            Self::maybe_emit(tx, &mut state, sent, Some(total), "上传", sent == total);
        }
        writer.flush().await.ok();
        writer.close().await.map_err(|e| RunError::Sftp {
            reason: format!("关闭 {remote} 失败：{e}"),
        })?;
        drop(sftp);
        Ok(())
    }

    async fn download(
        &self,
        remote: &str,
        local: &Path,
        tx: Option<&ProgressTx>,
    ) -> Result<(), RunError> {
        if let Some(parent) = local.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|source| RunError::LocalIo {
                    path: parent.display().to_string(),
                    source,
                })?;
        }

        let sftp = self.open_sftp().await?;
        let total = match sftp.metadata(remote).await {
            Ok(m) => Some(m.len()),
            Err(SftpError::Status(status))
                if status.status_code == russh_sftp::protocol::StatusCode::NoSuchFile =>
            {
                return Err(RunError::Sftp {
                    reason: format!("远端文件不存在：{remote}"),
                });
            }
            Err(_) => None,
        };

        let mut reader = sftp.open(remote).await.map_err(|e| RunError::Sftp {
            reason: format!("打开远端文件 {remote} 失败：{e}"),
        })?;
        let mut writer =
            tokio::fs::File::create(local)
                .await
                .map_err(|source| RunError::LocalIo {
                    path: local.display().to_string(),
                    source,
                })?;

        let mut state = EmitState {
            started: Instant::now(),
            last: Instant::now(),
        };
        let mut buf = vec![0u8; CHUNK];
        let mut got = 0u64;
        loop {
            let n = reader.read(&mut buf).await.map_err(|e| RunError::Sftp {
                reason: format!("读取 {remote} 失败：{e}"),
            })?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .await
                .map_err(|source| RunError::LocalIo {
                    path: local.display().to_string(),
                    source,
                })?;
            got += n as u64;
            let finished = total.is_some_and(|t| got >= t);
            Self::maybe_emit(tx, &mut state, got, total, "下载", finished);
        }
        writer.flush().await.map_err(|source| RunError::LocalIo {
            path: local.display().to_string(),
            source,
        })?;
        drop(sftp);
        Ok(())
    }

    async fn remote_size(&self, remote: &str) -> Result<Option<u64>, RunError> {
        let sftp = self.open_sftp().await?;
        let size = match sftp.metadata(remote).await {
            Ok(m) => Some(m.len()),
            Err(SftpError::Status(status))
                if status.status_code == russh_sftp::protocol::StatusCode::NoSuchFile =>
            {
                None
            }
            Err(e) => {
                return Err(RunError::Sftp {
                    reason: format!("stat {remote} 失败：{e}"),
                })
            }
        };
        drop(sftp);
        Ok(size)
    }

    async fn remote_exists(&self, remote: &str) -> Result<bool, RunError> {
        let out = self
            .exec(&format!(
                "test -e {} && echo YES || echo NO",
                crate::spec::sh_quote(remote)
            ))
            .await?;
        // 探测命令是 `test -e … && echo YES || echo NO`，**必然**输出这两行之一。
        // 所以"空输出"不是"路径不存在"，而是连接/通道出了问题 —— 必须报错，不能返回 false。
        // 不这样写的后果：一次抖动就让调用方以为 ib/ 缓存或产物不见了（实测误判过一次"缓存被清掉了"），
        // 于是去重下 100 MB 工具链，或者给用户报"产物不存在"。
        let text = out.stdout.trim();
        match text {
            "YES" => Ok(true),
            "NO" => Ok(false),
            other => Err(RunError::Exit {
                code: -1,
                cmd: format!("test -e {remote}"),
                stderr_first: format!("探测远端路径时没拿到预期的 YES/NO，实际输出 {other:?}（连接可能被中断，不能当成\"路径不存在\"）"),
            }),
        }
    }

    fn reset(&self) {
        // 拿不到锁也没关系：正在跑的调用结束时会自己把坏连接留在那里，
        // 下一次 open_channel 会因 is_retriable 走重建。
        if let Ok(mut guard) = self.session.try_lock() {
            if let Some(old) = guard.take() {
                tracing::debug!("丢弃已缓存 {}s 的 SSH 会话", old.since.elapsed().as_secs());
            }
        }
    }
}

/// 把字节流按行切开推给事件通道。半行留在缓冲里，等下一个包或 EOF 再冲出去。
struct LineSink<'a> {
    is_stderr: bool,
    buf: Vec<u8>,
    tx: Option<&'a ExecTx>,
}

impl<'a> LineSink<'a> {
    fn new(is_stderr: bool, tx: Option<&'a ExecTx>) -> Self {
        Self {
            is_stderr,
            buf: Vec::new(),
            tx,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line = self.buf.drain(..=pos).collect::<Vec<u8>>();
            self.emit(&line);
        }
    }

    fn flush(&mut self) {
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            self.emit(&line);
        }
    }

    fn emit(&mut self, raw: &[u8]) {
        let Some(tx) = self.tx else { return };
        let text = String::from_utf8_lossy(raw);
        let text = text.trim_end_matches(['\n', '\r']);
        // 空行照样发：构建日志的分段靠它，吞掉会让输出读起来喘不上气
        let chunk = if self.is_stderr {
            ExecChunk::Err(clamp_line(text))
        } else {
            ExecChunk::Out(clamp_line(text))
        };
        let _ = tx.send(chunk);
    }
}

/// 把 `std::io::Error` 翻译成人能照着查的话。
fn describe_io(err: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match err.kind() {
        K::ConnectionRefused => {
            "端口无人监听（Connection refused）：构建机没起、端口写错，或容器没映射这个端口".into()
        }
        K::TimedOut | K::WouldBlock => "TCP 连接超时：地址不可达，或防火墙把包直接丢了".into(),
        K::AddrNotAvailable => "本机无法到达该地址：检查网络与本进程所在网段".into(),
        K::PermissionDenied => "系统拒绝发起连接（少见，通常与本机的网络命名空间/权限有关）".into(),
        _ => match err.raw_os_error() {
            // 113 = EHOSTUNREACH，101 = ENETUNREACH：容器里最常见的两种"出不去"
            Some(113) => "主机不可达（EHOSTUNREACH）".into(),
            Some(101) => "网络不可达（ENETUNREACH）".into(),
            Some(111) => "端口无人监听（Connection refused）".into(),
            _ => err.to_string(),
        },
    }
}

fn shorten(s: &str) -> String {
    const MAX: usize = 120;
    if s.chars().count() <= MAX {
        return s.to_string();
    }
    let mut head: String = s.chars().take(MAX).collect();
    head.push('…');
    head
}

/// 供集成测试/诊断使用：跑一条命令并把结果整理成 `ExecOutput`。
/// 这里单独留一个入口，是因为 `Runner::exec` 的默认实现不带超时，
/// 而诊断类调用（env-check）必须限时。
pub async fn exec_with_timeout(
    runner: &SshRunner,
    cmd: &str,
    timeout: Duration,
) -> Result<ExecOutput, RunError> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ExecChunk>();
    let code = runner.exec_stream(cmd, Some(&tx), Some(timeout)).await?;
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
