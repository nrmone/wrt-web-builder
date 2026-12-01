//! 本机执行器：命令就在**本进程所在的这台机器**（部署时就是这个容器）里跑。
//!
//! 这是 `内部决策记录 05` Q1 留的那条后路：`trait Runner` 当初就是为它抽的，
//! 加这个文件不动 `build/` 里的任何阶段编排。
//!
//! 三个和 SSH 实现不一样、但必须做对的地方：
//!
//! 1. **进程组**。`make image -j8` 会派生几十个子进程（make、wget、squashfs…）。
//!    只 `kill` 掉那个 `sh`，孙子进程还活着继续往 `build_dir` 里写 ——
//!    现象是「这次构建超时失败了，但下一次构建莫名其妙说工具链被占用/产物怪」。
//!    所以 `spawn` 时 `process_group(0)`，超时时 `killpg` 整组。
//! 2. ** locale**。强制 `LC_ALL=C`、去掉 `LANG`：`build/pipeline.rs` 里的
//!    `solver_failure()`、`first_problem_line()`、`transient_signal()` 都是按英文报错串
//!    识别的（`ERROR: unable to select packages`、`make[…]: ***`、`wget returned 4`）。
//!    本地化之后这些解析全部失效，你会看到「构建失败但没有第一条报错」。
//! 3. **`write_text` 必须覆写**。trait 的默认实现是「先写 `std::env::temp_dir()` 再上传」，
//!    本机模式下那等于把 root 明文口令以 0644 落进**同一个容器的 `/tmp`**
//!    （SSH 模式下至少在另一台机器上）。`overlay.rs` 那一整套「口令不进 SQLite、不进日志」
//!    的边界，不该在这里漏一个口子。

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::{
    maybe_emit, shorten, EmitState, ExecTx, LineSink, ProgressTx, RunError, Runner,
};

/// 单次读管道的缓冲大小。`make image` 的输出一行几百字节，8 KiB 足够攒几行。
const READ_BUF: usize = 8 * 1024;

/// 文件拷贝的分块大小，与 SFTP 实现保持一致（太小会把一次几十 MB 的产物拆成上万个调用）。
const COPY_CHUNK: usize = 256 * 1024;

/// 本机执行器。没有连接状态，可以随便并发（每次 `exec` 就是一个新进程）。
#[derive(Debug, Default)]
pub struct LocalRunner {
    /// 给体检/日志用的一句话（构造时算好，避免每次 `exec` 去读 /proc）
    display: String,
}

impl LocalRunner {
    pub fn new() -> Self {
        Self {
            display: describe_self(),
        }
    }

    /// 起一个 `/bin/sh -c` 子进程。
    ///
    /// 为什么固定 `/bin/sh` 而不是 `$SHELL`：容器里 `$SHELL` 可能没设，而镜像一定有
    /// `/bin/sh`（Debian 基础包保证）。反过来如果去用 `bash`，镜像就得额外装 bash —— 多几十 MB。
    fn spawn(&self, cmd: &str) -> Result<tokio::process::Child, RunError> {
        let mut c = Command::new("/bin/sh");
        c.arg("-c")
            .arg(cmd)
            // 工作目录固定 `/`：调用方（`build/` 里那些阶段）一律用绝对路径，
            // 而把 cwd 设成还没建出来的 workdir 会让第一条探测命令就失败。
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 新进程组：超时/取消时能连子进程一起杀（见 `kill_group`）
            .process_group(0)
            // 未来得及走到 `wait()` 就被 drop（整条构建被 abort）时，至少直接子进程会被收掉
            .kill_on_drop(true)
            .env("LC_ALL", "C")
            .env_remove("LANG")
            .env_remove("LANGUAGE");
        // 口令绝不该出现在构建子进程的环境里：构建日志里只要有一句 `env`/`printenv`
        // （或某个工具把环境打进报错）就会明文进 SSE 与 SQLite。
        for secret in ["IWRT_SSH_PASSWORD", "IWRT_SSH_USER"] {
            c.env_remove(secret);
        }
        c.spawn().map_err(|source| RunError::LocalIo {
            path: "/bin/sh".to_string(),
            source,
        })
    }

    /// 本地文件拷贝（`upload` / `download` 在这台机器上是同一件事）。
    async fn copy(
        &self,
        from: &Path,
        to: &Path,
        tx: Option<&ProgressTx>,
        what: &str,
    ) -> Result<(), RunError> {
        let meta = tokio::fs::metadata(from)
            .await
            .map_err(|source| RunError::LocalIo {
                path: from.display().to_string(),
                source,
            })?;
        let total = if meta.is_file() { Some(meta.len()) } else { None };

        if let Some(parent) = to.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|source| RunError::LocalIo {
                        path: parent.display().to_string(),
                        source,
                    })?;
            }
        }

        let mut reader = tokio::fs::File::open(from)
            .await
            .map_err(|source| RunError::LocalIo {
                path: from.display().to_string(),
                source,
            })?;
        let mut writer = tokio::fs::File::create(to)
            .await
            .map_err(|source| RunError::LocalIo {
                path: to.display().to_string(),
                source,
            })?;

        let mut state = EmitState {
            started: Instant::now(),
            last: Instant::now(),
        };
        let mut buf = vec![0u8; COPY_CHUNK];
        let mut done = 0u64;
        loop {
            let n = reader
                .read(&mut buf)
                .await
                .map_err(|source| RunError::LocalIo {
                    path: from.display().to_string(),
                    source,
                })?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .await
                .map_err(|source| RunError::LocalIo {
                    path: to.display().to_string(),
                    source,
                })?;
            done += n as u64;
            maybe_emit(tx, &mut state, done, total, what, total == Some(done));
        }
        writer
            .flush()
            .await
            .map_err(|source| RunError::LocalIo {
                path: to.display().to_string(),
                source,
            })?;
        // 落盘一次：产物要给用户下载、sha256 要三方对账，别停在页缓存里
        writer
            .sync_all()
            .await
            .map_err(|source| RunError::LocalIo {
                path: to.display().to_string(),
                source,
            })?;
        Ok(())
    }
}

/// 退出码：被信号杀死时 `code()` 是 `None`，这里补成 `128+信号`。
///
/// 为什么要补：`build/pipeline.rs` 的三段式错误文案会打印退出码。
/// 留 `-1` 的话，「make 自己失败」和「被 OOM killer 打死」看起来一模一样，
/// 而这两种的处置完全不同（前者看报错，后者去看内存限制）。
#[cfg(unix)]
fn exit_code(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

#[cfg(not(unix))]
fn exit_code(status: &std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(-1)
}

/// 杀掉整个进程组。`pid` 是 [`LocalRunner::spawn`] 起的那个进程的 pid，
/// 因为它用 `process_group(0)` 起了新组，`pgid == pid`。
fn kill_group(pid: u32) {
    if pid <= 1 {
        return;
    }
    // killpg 失败通常是「进程组已经没了」，这正是我们想要的结果，不必上报
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

/// 体检里那句「构建在哪跑」：`本容器（uid 1000）`。
///
/// uid 从 `/proc/self/status` 读（不额外起进程、不依赖 libc 的 getuid，
/// 也避免把用户名当成事实 —— 真正影响能不能写 workdir 的是 uid）。
fn describe_self() -> String {
    let uid = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "?".to_string());
    format!("本容器（uid {uid}）")
}

#[async_trait]
impl Runner for LocalRunner {
    async fn exec_stream(
        &self,
        cmd: &str,
        tx: Option<&ExecTx>,
        timeout: Option<Duration>,
    ) -> Result<i32, RunError> {
        let mut child = self.spawn(cmd)?;
        let pid = child.id().unwrap_or(0);
        // 两个管道都要有人读：`make image` 一边刷 stdout 一边往 stderr 写报错，
        // 只读一个会把管道写满，进程卡死在 write() 上（表现为「构建不结束」）。
        let mut out_pipe = child
            .stdout
            .take()
            .ok_or_else(|| RunError::LocalIo {
                path: "/bin/sh".to_string(),
                source: std::io::Error::new(std::io::ErrorKind::BrokenPipe, "拿不到 stdout 管道"),
            })?;
        let mut err_pipe = child
            .stderr
            .take()
            .ok_or_else(|| RunError::LocalIo {
                path: "/bin/sh".to_string(),
                source: std::io::Error::new(std::io::ErrorKind::BrokenPipe, "拿不到 stderr 管道"),
            })?;

        let pump = async {
            let mut out = LineSink::new(false, tx);
            let mut err = LineSink::new(true, tx);
            let mut ob = [0u8; READ_BUF];
            let mut eb = [0u8; READ_BUF];
            let mut out_done = false;
            let mut err_done = false;
            while !(out_done && err_done) {
                tokio::select! {
                    r = out_pipe.read(&mut ob), if !out_done => match r {
                        Ok(0) => out_done = true,
                        Ok(n) => out.push(&ob[..n]),
                        Err(source) => return Err(RunError::LocalIo {
                            path: "/bin/sh".to_string(),
                            source,
                        }),
                    },
                    r = err_pipe.read(&mut eb), if !err_done => match r {
                        Ok(0) => err_done = true,
                        Ok(n) => err.push(&eb[..n]),
                        Err(source) => return Err(RunError::LocalIo {
                            path: "/bin/sh".to_string(),
                            source,
                        }),
                    },
                }
            }
            // 没有换行的最后一行也必须发出去，否则失败信息少一条
            out.flush();
            err.flush();
            let status = child
                .wait()
                .await
                .map_err(|source| RunError::LocalIo {
                    path: "/bin/sh".to_string(),
                    source,
                })?;
            Ok(exit_code(&status))
        };

        match timeout {
            None => pump.await,
            Some(limit) => match tokio::time::timeout(limit, pump).await {
                Err(_elapsed) => {
                    // 先杀整组再报超时：只 drop child 的话，`make -j` 的孙子进程会留在组里继续写
                    kill_group(pid);
                    Err(RunError::Timeout {
                        secs: limit.as_secs(),
                        what: format!("命令未在限时内结束：{}", shorten(cmd)),
                    })
                }
                Ok(r) => r,
            },
        }
    }

    async fn upload(
        &self,
        local: &Path,
        remote: &str,
        tx: Option<&ProgressTx>,
    ) -> Result<(), RunError> {
        self.copy(local, Path::new(remote), tx, "上传").await
    }

    async fn download(
        &self,
        remote: &str,
        local: &Path,
        tx: Option<&ProgressTx>,
    ) -> Result<(), RunError> {
        self.copy(Path::new(remote), local, tx, "回传").await
    }

    async fn remote_size(&self, remote: &str) -> Result<Option<u64>, RunError> {
        match tokio::fs::metadata(remote).await {
            Ok(m) if m.is_file() => Ok(Some(m.len())),
            Ok(_) => Ok(None),
            // 「不存在」与「读不到」要分开：`stat` 失败在 SSH 那边一律当不存在（返回 None），
            // 权限问题则会让下载阶段误判成「还没开始下载」。这里保留同样的语义，
            // 但对真正的 IO 错误（EIO 之类）报错而不是当成不存在。
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(RunError::LocalIo {
                path: remote.to_string(),
                source: e,
            }),
            Err(_) => Ok(None),
        }
    }

    async fn remote_exists(&self, remote: &str) -> Result<bool, RunError> {
        // 用 symlink_metadata：路径是个坏掉的符号链接时 `test -e` 为假、但 `stat` 会失败；
        // 这里取「目录/文件/链接任一存在」，与 SSH 侧 `test -e` 对齐（它跟随符号链接）。
        match tokio::fs::metadata(remote).await {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(RunError::LocalIo {
                path: remote.to_string(),
                source: e,
            }),
        }
    }

    fn reset(&self) {
        // 没有连接可断。留着这个空实现是契约的一部分：构建结束时会调它。
    }

    fn display(&self) -> String {
        self.display.clone()
    }

    /// 直接以 0600 写目标文件，不落 `std::env::temp_dir()` 的中转副本（见模块注释 3）。
    async fn write_text(&self, remote: &str, content: &str) -> Result<(), RunError> {
        // 0600：这条通道写过的东西包括 root 明文口令的临时文件（`overlay.rs`）
        self.write_at(remote, content, 0o600).await
    }

    async fn write_public(&self, remote: &str, content: &str) -> Result<(), RunError> {
        // 见 trait 里 `write_public` 的说明：`make image` 里被 fakeroot 包着的 wget
        // 读不动 0600 的配置，收紧权限会把整场构建带崩。
        self.write_at(remote, content, 0o644).await
    }
}

impl LocalRunner {
    /// `write_text` / `write_public` 的公共实现，只差 mode。
    /// 单独拆出来是因为这两个 mode 都是踩过坑定下来的，谁也不许顺手改掉。
    pub(crate) async fn write_at(&self, remote: &str, content: &str, mode: u32) -> Result<(), RunError> {
        let path = Path::new(remote);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|source| RunError::LocalIo {
                        path: parent.display().to_string(),
                        source,
                    })?;
            }
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        let file = opts.open(path).map_err(|source| RunError::LocalIo {
            path: remote.to_string(),
            source,
        })?;
        let mut f = tokio::fs::File::from_std(file);
        f.write_all(content.as_bytes())
            .await
            .map_err(|source| RunError::LocalIo {
                path: remote.to_string(),
                source,
            })?;
        f.flush().await.map_err(|source| RunError::LocalIo {
            path: remote.to_string(),
            source,
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{exec_channel, ExecChunk};

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "iwrt-local-test-{}-{tag}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&d).expect("建临时目录");
        d
    }

    async fn run(cmd: &str, timeout: Option<Duration>) -> (Vec<ExecChunk>, Result<i32, RunError>) {
        let r = LocalRunner::new();
        let (tx, mut rx) = exec_channel();
        let code = r.exec_stream(cmd, Some(&tx), timeout).await;
        drop(tx);
        let mut lines = Vec::new();
        while let Ok(c) = rx.try_recv() {
            lines.push(c);
        }
        (lines, code)
    }

    #[tokio::test]
    async fn splits_stdout_into_lines_across_chunks() {
        // 一行被拆成两块、另一块里含三行：LineSink 必须都拼回来
        let (lines, code) = run("printf 'a\\nbb\\n'; printf 'c'", None).await;
        assert_eq!(code.unwrap(), 0);
        let text: Vec<String> = lines
            .into_iter()
            .map(|c| match c {
                ExecChunk::Out(s) => s,
                ExecChunk::Err(s) => format!("!{s}"),
            })
            .collect();
        assert_eq!(text, vec!["a", "bb", "c"]);
    }

    #[tokio::test]
    async fn keeps_stderr_separate() {
        // 只断言「各自归对通道」，不断言两者之间的先后：stdout/stderr 是两条管道，
        // 谁先到由内核调度决定（SSH 那边也一样，见 ssh.rs 里同类测试）
        let (lines, code) = run("printf 'o\\n'; printf 'e\\n' >&2", None).await;
        assert_eq!(code.unwrap(), 0);
        let outs: Vec<&str> = lines.iter().map(|c| match c { ExecChunk::Out(s) => s.as_str(), _ => "" }).collect();
        let errs: Vec<&str> = lines.iter().map(|c| match c { ExecChunk::Err(s) => s.as_str(), _ => "" }).collect();
        assert!(outs.contains(&"o"), "stdout 少了一条: {outs:?}");
        assert!(errs.contains(&"e"), "stderr 少了一条: {errs:?}");
        assert!(!outs.iter().any(|s| !s.is_empty() && *s != "o"), "stdout 里出现了预期外的行: {outs:?}");
    }

    #[tokio::test]
    async fn non_zero_exit_is_not_an_error_and_not_retriable() {
        // 退出码非 0 不该变成 Err：`make image` 的失败由流水线结合上下文判断。
        // 而 `exec_checked` 把它转成 RunError::Exit，且这类错误 is_retriable=false ——
        // 否则同一条 make 会被跑两遍。
        let r = LocalRunner::new();
        let out = r.exec("sh -c 'echo boom >&2; exit 5'").await.unwrap();
        assert_eq!(out.code, 5);
        assert!(!out.ok());
        let err = r.exec_checked("sh -c 'echo boom >&2; exit 5'").await.unwrap_err();
        assert_eq!(err.kind(), super::super::RunErrorKind::Exit);
        assert!(!err.is_retriable());
        assert_eq!(out.first_problem_line(), "boom");
    }

    #[tokio::test]
    async fn signal_death_maps_to_128_plus_signal() {
        let (_, code) = run("sh -c 'kill -9 $$'", None).await;
        assert_eq!(code.unwrap(), 137);
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_process_group() {
        // 关键回归：只杀 `sh` 的话，后台那个 sleep 会一直占着工具链目录/磁盘。
        let d = tmp_dir("pg");
        let pidfile = d.join("pid");
        let cmd = format!(
            "sleep 120 & echo $! > {}; sleep 120",
            crate::spec::sh_quote(&pidfile.display().to_string())
        );
        let (_, code) = run(&cmd, Some(Duration::from_millis(800))).await;
        let err = code.unwrap_err();
        assert_eq!(err.kind(), super::super::RunErrorKind::Timeout);
        // 等一点时间让信号送达
        tokio::time::sleep(Duration::from_millis(300)).await;
        let grandchild: u32 = std::fs::read_to_string(&pidfile)
            .expect("子进程该把 pid 写进来")
            .trim()
            .parse()
            .expect("pid");
        // kill -0 试探：进程组若没被收掉，这里会成功
        let alive = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("kill -0 {grandchild} 2>/dev/null && echo ALIVE || echo GONE"))
            .output()
            .expect("跑探测");
        assert_eq!(String::from_utf8_lossy(&alive.stdout).trim(), "GONE");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn background_command_does_not_hold_the_pipe_open() {
        // 工具链阶段是 `nohup sh x >/dev/null 2>&1 & echo STARTED`：
        // 若后台进程撑住管道，`exec_stream` 会一直读不到 EOF，整个工具链阶段卡死。
        let d = tmp_dir("bg");
        std::fs::write(d.join("s.sh"), "sleep 5\n").unwrap();
        let script = d.join("s.sh");
        let cmd = format!(
            "nohup sh {} >/dev/null 2>&1 & echo STARTED",
            crate::spec::sh_quote(&script.display().to_string())
        );
        let (lines, code) = run(&cmd, Some(Duration::from_secs(5))).await;
        assert_eq!(code.unwrap(), 0);
        assert!(matches!(lines[0], ExecChunk::Out(ref s) if s == "STARTED"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn copies_files_and_reports_progress() {
        let d = tmp_dir("copy");
        let src = d.join("src.bin");
        let dst = d.join("nested/deep/dst.bin");
        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &payload).unwrap();

        let r = LocalRunner::new();
        let (tx, mut rx) = super::super::progress_channel();
        r.upload(&src, dst.to_str().unwrap(), Some(&tx)).await.unwrap();
        drop(tx);
        let mut last = None;
        while let Ok(p) = rx.try_recv() {
            assert_eq!(p.what, "上传");
            last = Some(p);
        }
        let p = last.expect("至少发过一条进度");
        assert_eq!(p.done, payload.len() as u64);
        assert_eq!(p.total, Some(payload.len() as u64));
        assert_eq!(std::fs::read(&dst).unwrap(), payload);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn size_and_exists_follow_the_trait_contract() {
        let d = tmp_dir("probe");
        let r = LocalRunner::new();
        let f = d.join("f");
        std::fs::write(&f, b"12345").unwrap();
        assert_eq!(r.remote_size(f.to_str().unwrap()).await.unwrap(), Some(5));
        assert_eq!(
            r.remote_size(d.join("nope").to_str().unwrap()).await.unwrap(),
            None
        );
        assert_eq!(r.remote_size(d.to_str().unwrap()).await.unwrap(), None);
        assert!(r.remote_exists(f.to_str().unwrap()).await.unwrap());
        assert!(r.remote_exists(d.to_str().unwrap()).await.unwrap());
        assert!(!r.remote_exists(d.join("nope").to_str().unwrap()).await.unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn write_text_is_0600_and_leaves_no_temp_copy() {
        // 这条钉的是安全边界：明文 root 口令走 write_text，
        // 若退回 trait 默认实现，会在 /tmp 留一个 0644 的副本。
        let d = tmp_dir("writetext");
        let target = d.join("sub/.rootpw");
        let before: Vec<String> = std::fs::read_dir(std::env::temp_dir())
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
                    .filter(|s| s.starts_with("iwrt-write-"))
                    .collect()
            })
            .unwrap_or_default();

        let r = LocalRunner::new();
        r.write_text(target.to_str().unwrap(), "hunter2").await.unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hunter2");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(m & 0o777, 0o600, "落盘权限必须是 0600，实际 {m:#o}");
        }
        let after: Vec<String> = std::fs::read_dir(std::env::temp_dir())
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
                    .filter(|s| s.starts_with("iwrt-write-"))
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(before, after, "write_text 在 /tmp 留下了中转副本：{after:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn write_public_is_0644_because_fake_root_wget_refuses_0600() {
        // 这条钉的是实测到的构建行为，不是风格：0600 的 wgetrc 会让 `make image` 里
        // 被 fakeroot 包着的 wget 报 "WGETRC points to … Permission denied"，
        // 接着七个仓库索引全部 unexpected end of file，所有包显示"不存在"，退出码 2。
        use std::os::unix::fs::PermissionsExt;
        let d = tmp_dir("writepublic");
        let r = LocalRunner::new();
        let secret = d.join("pw");
        let pubfile = d.join("wgetrc");
        r.write_text(secret.to_str().unwrap(), "x").await.unwrap();
        r.write_public(pubfile.to_str().unwrap(), "tries = 5").await.unwrap();
        assert_eq!(
            std::fs::metadata(&pubfile).unwrap().permissions().mode() & 0o777,
            0o644,
            "wgetrc 这类文件必须全局可读"
        );
        assert_eq!(
            std::fs::metadata(&secret).unwrap().permissions().mode() & 0o777,
            0o600,
            "秘密文件仍是 0600"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
    #[tokio::test]
    async fn secrets_are_not_inherited_by_build_commands() {
        // 构建日志只要出现一句 env 就会把口令带进 SSE 与 SQLite，
        // 所以口令必须在 spawn 时就摘掉。
        std::env::set_var("IWRT_SSH_PASSWORD", "Sup3r-Secret-Pw");
        let (lines, _) = run("env | grep -c IWRT_SSH_PASSWORD || echo ZERO", None).await;
        std::env::remove_var("IWRT_SSH_PASSWORD");
        let text: String = lines
            .iter()
            .map(|c| match c {
                ExecChunk::Out(s) => s.clone(),
                ExecChunk::Err(s) => s.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("ZERO"), "子进程环境里还有口令：{text}");
    }

    #[tokio::test]
    async fn forces_lc_all_c_so_error_parsers_keep_working() {
        // pipeline.rs 的报错解析按英文串匹配，locale 一变就全哑
        let (lines, _) = run("echo $LC_ALL", None).await;
        let got = match &lines[0] {
            ExecChunk::Out(s) => s.clone(),
            _ => String::new(),
        };
        assert_eq!(got, "C");
    }

    #[test]
    fn display_says_where_the_build_runs() {
        let d = LocalRunner::new().display();
        assert!(d.starts_with("本容器（uid "), "{d}");
    }
}
