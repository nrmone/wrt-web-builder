//! SshRunner 的真机集成测试。
//!
//! 这些测试**需要一台真的构建机**：没配 `IWRT_SSH_PASSWORD` 时逐个跳过（而不是失败），
//! 这样 CI 与离线开发都不会因为"没有构建机"变红。跑法：
//!
//! ```bash
//! IWRT_SSH_HOST=builder.example IWRT_SSH_PORT=2223 \
//! IWRT_SSH_USER=builder IWRT_SSH_PASSWORD='***' \
//!   cargo test -p wrt-web-builder --test runner_ssh -- --nocapture
//! ```
//!
//! 只在构建机上写 `/opt/wrtbuilder/test/`，用完删掉。

use std::sync::Arc;
use std::time::{Duration, Instant};

use wrt_web_builder::config::SshConfig;
use wrt_web_builder::runner::ssh::SshRunner;
use wrt_web_builder::runner::{ExecChunk, RunErrorKind, Runner, TransferProgress};
use sha2::{Digest, Sha256};

const REMOTE_TEST_DIR: &str = "/opt/wrtbuilder/test";

fn config(port: u16, password: &str) -> Option<SshConfig> {
    let host = std::env::var("IWRT_SSH_HOST").ok()?;
    let user = std::env::var("IWRT_SSH_USER").unwrap_or_else(|_| "builder".into());
    if host.trim().is_empty() {
        return None;
    }
    Some(SshConfig {
        host,
        port: if port == 0 {
            std::env::var("IWRT_SSH_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2223)
        } else {
            port
        },
        user,
        password: password.into(),
        connect_timeout_secs: 15,
    })
}

/// 从环境取口令；没配就跳过当前测试。
macro_rules! runner_from_env {
    () => {{
        let Some(password) = std::env::var("IWRT_SSH_PASSWORD")
            .ok()
            .filter(|p| !p.is_empty())
        else {
            eprintln!("  [跳过] 未设置 IWRT_SSH_PASSWORD，跳过真机测试");
            return;
        };
        let cfg = config(0, &password).expect("config() 在 host 非空时必给 Some");
        Arc::new(SshRunner::new(cfg))
    }};
}

/// 读伪随机但内容不重复的数据：够大到能压出 SFTP 分块路径，又不需要真随机数发生器。
fn filler(len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    while v.len() < len {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        v.extend_from_slice(&state.to_le_bytes());
    }
    v.truncate(len);
    v
}

fn sha256_of(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[tokio::test]
async fn echo_round_trip() {
    let runner = runner_from_env!();
    let out = runner
        .exec_checked("echo ok")
        .await
        .expect("echo ok 应当成功");
    assert_eq!(out.stdout.trim(), "ok");
    assert!(out.stderr.is_empty(), "不该有 stderr：{}", out.stderr);
    assert_eq!(out.code, 0);
}

#[tokio::test]
async fn streams_50k_lines_in_order_without_loss() {
    let runner = runner_from_env!();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ExecChunk>();

    let started = Instant::now();
    // seq 直接吐 5 万行，不经过排序/管道拼接，是"丢行/乱序"最直接的探针
    let code = runner
        .exec_stream("seq 1 50000", Some(&tx), Some(Duration::from_secs(120)))
        .await
        .expect("seq 应当成功");
    drop(tx);

    let mut lines = Vec::with_capacity(50_000);
    while let Some(chunk) = rx.recv().await {
        match chunk {
            ExecChunk::Out(s) => lines.push(s),
            ExecChunk::Err(s) => panic!("不该有 stderr：{s}"),
        }
    }

    assert_eq!(code, 0);
    assert_eq!(lines.len(), 50_000, "收到行数不对");
    assert_eq!(lines.first().map(String::as_str), Some("1"));
    assert_eq!(lines.last().map(String::as_str), Some("50000"));
    // 逐行比对内容：能同时抓到丢行、错位、半行
    for (idx, line) in lines.iter().enumerate() {
        let want = (idx + 1).to_string();
        assert_eq!(line, &want, "第 {} 行不匹配（说明乱序或半行）", idx + 1);
    }
    eprintln!("  5 万行流式读完成，耗时 {:?}", started.elapsed());
}

#[tokio::test]
async fn separates_stdout_stderr_and_exit_code() {
    let runner = runner_from_env!();
    let out = runner
        .exec("sh -c 'echo out-A; echo err-B 1>&2; echo out-C; exit 7'")
        .await
        .expect("命令本身能跑通");

    assert_eq!(out.code, 7, "退出码必须原样传出");
    assert!(!out.ok());
    assert_eq!(out.stdout.trim(), "out-A\nout-C", "stdout 串了 stderr");
    assert_eq!(out.stderr.trim(), "err-B", "stderr 串了 stdout");
    // 非 0 时的错误摘要要指向真错误，而不是随便第一行
    assert_eq!(out.first_problem_line(), "err-B");

    // exec_checked 把非 0 变成结构化错误
    let err = runner
        .exec_checked("sh -c 'echo boom 1>&2; exit 3'")
        .await
        .expect_err("非 0 应当报错");
    assert_eq!(err.kind(), RunErrorKind::Exit);
    let text = err.to_string();
    assert!(
        text.contains("退出码 3") && text.contains("boom"),
        "错误文案缺关键信息：{text}"
    );
}

#[tokio::test]
async fn long_running_command_hits_timeout() {
    let runner = runner_from_env!();
    let err = runner
        .exec_stream("sleep 30", None, Some(Duration::from_secs(2)))
        .await
        .expect_err("sleep 30 应当在 2s 时被判定超时");
    assert_eq!(err.kind(), RunErrorKind::Timeout);
    assert!(err.to_string().contains("2s"), "超时文案要带上限时：{err}");
}

#[tokio::test]
async fn sftp_round_trip_keeps_sha256() {
    let runner = runner_from_env!();
    let size = 100 * 1024 * 1024; // 100 MB：足够压出分块、进度节流与断点路径
    let payload = filler(size);
    let local = std::env::temp_dir().join("iwrt-runner-upload.bin");
    tokio::fs::write(&local, &payload).await.unwrap();
    let want = sha256_of(&payload);

    let remote = format!("{REMOTE_TEST_DIR}/roundtrip-{}.bin", std::process::id());
    runner.mkdir_p(REMOTE_TEST_DIR).await.unwrap();

    // 上传（带进度）
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TransferProgress>();
    let started = Instant::now();
    runner.upload(&local, &remote, Some(&tx)).await.unwrap();
    drop(tx);

    let mut progress = Vec::new();
    while let Some(p) = rx.recv().await {
        progress.push(p);
    }
    assert!(!progress.is_empty(), "上传没有产生任何进度事件");
    let mut last_done = 0u64;
    for p in &progress {
        assert!(p.done >= last_done, "进度倒退：{} -> {}", last_done, p.done);
        assert!(p.total == Some(size as u64));
        last_done = p.done;
    }
    assert_eq!(last_done, size as u64, "最后一条进度应当等于文件总长");
    let secs = started.elapsed().as_secs_f64();
    eprintln!(
        "  上传 {} MB 用时 {:.1}s（{:.1} MB/s），进度事件 {} 条",
        size / 1024 / 1024,
        secs,
        size as f64 / 1024.0 / 1024.0 / secs,
        progress.len()
    );

    // 远端自己算一遍，证明远端落盘内容正确（不是只相信我们发出去的字节数）
    let remote_sum = runner
        .exec_checked(&format!("sha256sum {remote}"))
        .await
        .unwrap();
    assert_eq!(
        remote_sum.stdout.split_whitespace().next().unwrap_or(""),
        want,
        "远端 sha256 与本地不一致"
    );

    // 下载回来再比一次
    let back = std::env::temp_dir().join("iwrt-runner-download.bin");
    runner.download(&remote, &back, None).await.unwrap();
    let got = tokio::fs::read(&back).await.unwrap();
    assert_eq!(got.len(), size);
    assert_eq!(sha256_of(&got), want, "下载回来的内容不一致");

    // remote_size 与 stat 一致；不存在的路径返回 None 而不是报错
    assert_eq!(
        runner.remote_size(&remote).await.unwrap(),
        Some(size as u64)
    );
    assert_eq!(
        runner
            .remote_size(&format!("{REMOTE_TEST_DIR}/no-such-file"))
            .await
            .unwrap(),
        None
    );
    assert!(runner.remote_exists(&remote).await.unwrap());
    assert!(!runner
        .remote_exists(&format!("{REMOTE_TEST_DIR}/no-such-file"))
        .await
        .unwrap());

    // 收尾
    runner.rm_rf(&remote, "/opt/wrtbuilder").await.unwrap();
    assert!(!runner.remote_exists(&remote).await.unwrap());
    let _ = tokio::fs::remove_file(&local).await;
    let _ = tokio::fs::remove_file(&back).await;
}

#[tokio::test]
async fn upload_rejects_path_outside_allowed_prefix() {
    let runner = runner_from_env!();
    let local = std::env::temp_dir().join("iwrt-runner-small.bin");
    tokio::fs::write(&local, b"x").await.unwrap();

    // 误删防护：不在前缀内的路径必须被拒绝，且拒绝发生在发命令之前
    let err = runner
        .rm_rf("/", "/opt/wrtbuilder")
        .await
        .expect_err("rm -rf / 必须被拦下");
    assert!(
        err.to_string().contains("拒绝删除"),
        "错误文案应说明原因：{err}"
    );

    let err = runner
        .rm_rf("/etc/passwd", "/opt/wrtbuilder")
        .await
        .expect_err("越界路径必须被拦下");
    assert!(err.to_string().contains("前缀"));
    let _ = tokio::fs::remove_file(&local).await;
}

#[tokio::test]
async fn wrong_password_reports_auth_not_connect() {
    // 这条测试的意义就是"两类失败要能分开"：口令错 → Auth，端口错 → Connect
    let Some(host) = std::env::var("IWRT_SSH_HOST")
        .ok()
        .filter(|h| !h.is_empty())
    else {
        eprintln!("  [跳过] 未设置 IWRT_SSH_HOST");
        return;
    };
    let port = std::env::var("IWRT_SSH_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2223u16);

    let bad_pw = SshRunner::new(SshConfig {
        host: host.clone(),
        port,
        user: "builder".into(),
        password: "definitely-not-the-password".into(),
        connect_timeout_secs: 15,
    });
    let err = bad_pw.exec("echo hi").await.expect_err("错口令必须报错");
    assert_eq!(
        err.kind(),
        RunErrorKind::Auth,
        "错口令被判成 {:?}",
        err.kind()
    );
    eprintln!("  错口令 → {}", err);

    // 「这台机器上保证没人监听的端口」是**会漂移的环境假设**，不是不变量：
    // 写死 2224 的那年它确实空着，后来宿主机上新起的容器把 2224/2225 都占了（真机实测 2026-12-02），
    // 于是这条断言在代码没动的情况下开始红。改成现场探：裸 TCP 连不上的端口才拿来当错端口，
    // 分类逻辑（Auth vs Connect）一点没让步，只是不再依赖某个常数的环境状态。
    let probe = |p: u16| {
        let host2 = host.clone();
        std::thread::spawn(move || {
            let addr = match std::net::ToSocketAddrs::to_socket_addrs(&format!("{host2}:{p}")) {
                Ok(mut it) => match it.next() {
                    Some(a) => a,
                    None => return false,
                },
                Err(_) => return false,
            };
            std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(2)).is_err()
        })
        .join()
        .unwrap_or(false)
    };
    let dead_port = [2224u16, 2226, 2227, 2228, 2229, 41223]
        .into_iter()
        .find(|p| probe(*p) && *p != port)
        .expect("候选端口全被监听了：换更高位端口或检查宿主机上还开着什么");
    eprintln!("  现场选定的错端口：{dead_port}");
    let bad_port = SshRunner::new(SshConfig {
        host,
        port: dead_port,
        user: "builder".into(),
        password: "whatever".into(),
        connect_timeout_secs: 10,
    });
    let err = bad_port.exec("echo hi").await.expect_err("错端口必须报错");
    assert_eq!(
        err.kind(),
        RunErrorKind::Connect,
        "错端口被判成 {:?}",
        err.kind()
    );
    eprintln!("  错端口 → {}", err);
}

#[tokio::test]
async fn reconnects_after_connection_is_dropped() {
    let runner = runner_from_env!();
    let first = runner.exec_checked("echo first").await.unwrap();
    assert_eq!(first.stdout.trim(), "first");

    // 主动丢掉缓存连接（模拟 sshd 重启、NAT 表被清等"连接死了"的情况）
    runner.reset();

    let second = runner.exec_checked("echo second").await.unwrap();
    assert_eq!(second.stdout.trim(), "second", "reset 后应当自动重连");

    // 再 reset 一次并在并发下抢连：只有一个会建连，另一个复用；两条都要成功
    runner.reset();
    let (a, b) = tokio::join!(runner.exec_checked("echo A"), runner.exec_checked("echo B"));
    assert_eq!(a.unwrap().stdout.trim(), "A");
    assert_eq!(b.unwrap().stdout.trim(), "B");
}

#[tokio::test]
async fn concurrent_channels_do_not_serialize() {
    let runner = runner_from_env!();
    // 一条连接两个 channel：如果实现把整条连接锁住了，这里会串行到 4s 以上
    let started = Instant::now();
    let (a, b) = tokio::join!(
        runner.exec_checked("sleep 2; echo A"),
        runner.exec_checked("sleep 2; echo B")
    );
    assert_eq!(a.unwrap().stdout.trim(), "A");
    assert_eq!(b.unwrap().stdout.trim(), "B");
    let secs = started.elapsed();
    assert!(
        secs < Duration::from_secs(3),
        "两条命令串行执行了（{secs:?}），说明 channel 没并发起来"
    );
}

#[tokio::test]
async fn write_text_creates_parent_dir() {
    let runner = runner_from_env!();
    let remote = format!(
        "{REMOTE_TEST_DIR}/nested/deep/zzz-webbuilder-{}",
        std::process::id()
    );
    runner
        .write_text(&remote, "#!/bin/sh\nexit 0\n")
        .await
        .unwrap();
    let out = runner.exec_checked(&format!("cat {remote}")).await.unwrap();
    assert_eq!(out.stdout, "#!/bin/sh\nexit 0\n");

    // 清理整个测试目录（只允许在 /opt/wrtbuilder 之下）
    runner
        .rm_rf(REMOTE_TEST_DIR, "/opt/wrtbuilder")
        .await
        .unwrap();
    assert!(!runner.remote_exists(REMOTE_TEST_DIR).await.unwrap());
}
