//! 保留与清理策略（task-2.8）。
//!
//! 两件独立的账，别混在一起：
//!
//! 1. **本地产物**（`data/builds/<id>/`）：这是要发给用户下载的文件，只留最近 `keep_build_artifacts`
//!    个（默认 10，env `IWRT_KEEP_BUILD_ARTIFACTS`）。超出的删文件、**保留 `builds` 记录与
//!    `build_events` 日志**，并把该行的 `artifacts_kept` 置 0 —— 页面于是显示"产物已清理"，
//!    下载接口回 409 说清"记录还在，文件没了，需要请重新构建"。
//!    为什么删文件不删记录：日志和 sha256 是排障依据（"上个月那次为什么没网"），
//!    删了就没法复盘；而固件本身随时能重做。
//!
//! 2. **构建机工具链缓存**（`/opt/wrtbuilder/ib/`）：一份 ImageBuilder 解压后 1~3 GB，
//!    装得下几十个组合就会把磁盘吃穿。总量超过 `ib_max_gb`（默认 20 GB，env `IWRT_IB_MAX_GB`）
//!    时按 **LRU 删整个组合目录**（含 tar 包与解压目录），一次都不留一半 —— 半个解压目录
//!    会被"缓存看起来在"骗到，下次构建在 `make image` 里报一句莫名其妙的错。
//!
//! LRU 的"最近使用"取 `<组合>/.iwrt-ib` 标记文件的 mtime：`toolchain::prepare()` 每次命中缓存
//! 都会把它 touch 一遍，所以这个时间就是"最后一次真正被构建用到"的时间。
//! 不用目录 mtime：`du`/`ls` 不改它，但重新解压会改，两者混在一起会让 LRU 猜错该删谁。

use std::path::Path;

use rusqlite::params;
use serde::Serialize;

use crate::config::Config;
use crate::db::Db;
use crate::error::ApiError;
use crate::runner::ssh::SshRunner;
use crate::runner::{human_bytes, RunError, Runner};

/// 本地产物清理结果。
#[derive(Debug, Default, Serialize)]
pub struct LocalPrune {
    /// 删掉了哪些构建的产物目录（build id）
    pub deleted: Vec<String>,
    /// 释放的字节数（按删前的目录大小累加；目录已经不在的记 0）
    pub freed: u64,
    /// 没删干净的路径（权限/挂载问题）。不影响结论，但要在日志里出现
    pub failed: Vec<String>,
}

/// 一个 ib/ 组合目录的用量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IbEntry {
    /// 绝对路径（删的时候原样用，不重新拼）
    pub path: String,
    pub bytes: u64,
    /// "最后一次被构建用到"的时间戳（`.iwrt-ib` 的 mtime）
    pub last_used: i64,
}

/// 该删哪些组合：`total` 在 `limit` 之内就什么都不删；超了就从最久没用的开始删，
/// 删到总量回到限内为止。
///
/// 为什么"删到限内"而不是"删一半"：用户下次构建用的多半还是同一个组合，
/// 一次多删几个只会变成"莫名重下 100 MB"；反过来如果只删刚好够的那点，
/// 下一轮又超、又删，缓存反复被清，谁都攒不起来。
pub fn pick_lru(entries: &[IbEntry], total: u64, limit: u64) -> Vec<String> {
    if total <= limit {
        return Vec::new();
    }
    let mut sorted: Vec<&IbEntry> = entries.iter().collect();
    // 时间相同的按路径排，保证同样输入永远同样的输出（否则测试与线上可能给出不同答案）
    sorted.sort_by(|a, b| a.last_used.cmp(&b.last_used).then_with(|| a.path.cmp(&b.path)));
    let mut freed = 0u64;
    let mut out = Vec::new();
    for e in sorted {
        out.push(e.path.clone());
        freed = freed.saturating_add(e.bytes);
        if total.saturating_sub(freed) <= limit {
            break;
        }
    }
    out
}

/// 数一下本地产物目录占了多少字节（只统计要删的那几个，别全库扫）。
fn dir_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = e.metadata() else { continue };
        total += if meta.is_dir() { dir_bytes(&p) } else { meta.len() };
    }
    total
}

/// 本地产物保留策略：留最近 `keep` 个，其余删文件 + `artifacts_kept=0`。
///
/// `keep=0` 表示"一个都不留"（有人就想只留日志），不当成"全部保留"处理。
pub async fn prune_local(cfg: &Config, db: &Db, keep: usize) -> Result<LocalPrune, ApiError> {
    let ids: Vec<String> = {
        let g = db.lock().await;
        let mut stmt = g
            .prepare(
                "SELECT b.id FROM builds b
                  WHERE b.artifacts_kept=1
                    AND EXISTS (SELECT 1 FROM artifacts a WHERE a.build_id=b.id AND a.present=1)
                  ORDER BY b.created_at DESC, b.id DESC",
            )
            .map_err(|e| ApiError::internal(format!("读取产物保留清单失败：{e}")))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| ApiError::internal(format!("读取产物保留清单失败：{e}")))?;
        rows.map(|x| x.map_err(|e| ApiError::internal(format!("读取产物保留清单失败：{e}"))))
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut report = LocalPrune::default();
    for id in ids.into_iter().skip(keep) {
        let dir = crate::build::artifact::local_dir(cfg, &id);
        let size = dir_bytes(&dir);
        if dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                report.failed.push(format!("{}：{e}", dir.display()));
                continue; // 文件还在就别把记录标成"已清理"，否则下载接口会说谎
            }
        }
        report.deleted.push(id.clone());
        report.freed += size;
        let g = db.lock().await;
        g.execute("UPDATE builds SET artifacts_kept=0 WHERE id=?1", params![id])
            .map_err(|e| ApiError::internal(format!("标记产物已清理失败 {id}：{e}")))?;
    }
    Ok(report)
}

/// 列出 ib/ 下每个组合目录的用量。
///
/// 只认**目录**（组合缓存），顶层散着的临时文件不动：那是别人手工放的，我们没资格删。
/// `last_used` 优先取 `.iwrt-ib` 的 mtime，取不到才退回目录 mtime（半成品目录）。
pub async fn ib_usage(runner: &SshRunner, ib_dir: &str) -> Result<(u64, Vec<IbEntry>), RunError> {
    let probe = format!(
        "for d in {q}/*/; do [ -d \"$d\" ] || continue; b=$(du -sb \"$d\" 2>/dev/null | cut -f1); m=$(find \"$d\" -maxdepth 2 -name .iwrt-ib -printf '%T@' -quit 2>/dev/null); [ -n \"$m\" ] || m=$(stat -c %Y \"$d\"); printf '%s\\t%s\\t%s\\n' \"${{m%.*}}\" \"${{b:-0}}\" \"$d\"; done",
        q = crate::spec::sh_quote(ib_dir)
    );
    let out = runner.exec(&probe).await?;
    let mut entries = Vec::new();
    for line in out.stdout.lines() {
        let mut it = line.split('\t');
        let (Some(m), Some(b), Some(p)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let (Ok(last_used), Ok(bytes)) = (m.parse::<i64>(), b.parse::<u64>()) else {
            continue;
        };
        entries.push(IbEntry { path: p.trim_end_matches('/').to_string(), bytes, last_used });
    }
    let total: u64 = entries.iter().map(|e| e.bytes).sum();
    Ok((total, entries))
}

/// `ib/` 组合目录的总量（只为日志里的"原来占多少"，不参与决策）。
pub async fn ib_total(runner: &SshRunner, ib_dir: &str) -> Result<u64, RunError> {
    Ok(ib_usage(runner, ib_dir).await?.0)
}

/// 超上限就按 LRU 删整个组合目录。返回（删掉的路径，释放字节数）。
///
/// 删的是 `<ib>/<version>-<target>-<subtarget>/` 整目录 —— 里面的 tar 包和解压目录必须一起走。
/// `rm_rf` 自带前缀断言：路径不在 `ib_dir` 下面就直接拒绝，避免被奇怪的目录名带偏去删别处。
pub async fn evict_ib(runner: &SshRunner, ib_dir: &str, limit_bytes: u64) -> Result<(Vec<String>, u64), RunError> {
    let (total, entries) = ib_usage(runner, ib_dir).await?;
    let doomed = pick_lru(&entries, total, limit_bytes);
    let mut freed = 0u64;
    let mut deleted = Vec::new();
    for path in doomed {
        let bytes = entries.iter().find(|e| e.path == path).map(|e| e.bytes).unwrap_or(0);
        runner.rm_rf(&path, ib_dir).await?;
        freed += bytes;
        deleted.push(path);
    }
    Ok((deleted, freed))
}

/// 给人看的一句话（构建日志与启动日志共用）。
pub fn describe_ib(deleted: &[String], freed: u64, total_before: u64) -> String {
    format!(
        "ib/ 缓存 {} 已超上限，按 LRU 删掉 {} 个组合（释放 {}）：{}",
        human_bytes(total_before),
        deleted.len(),
        human_bytes(freed),
        deleted
            .iter()
            .map(|p| Path::new(p).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| p.clone()))
            .collect::<Vec<_>>()
            .join("、")
    )
}

/// 哪些 `builds/<id>` 目录该删：不在"活构建"名单里、也不是本次构建的，全删。
///
/// 为什么要多这一步：进程被 SIGKILL 时收尾根本不会跑（端到端 A 验重启恢复时就把一个
/// `builds/<id>` 永久留在了构建机上），而体检只报"还有 N 个残留目录"，不会自己好。
/// 队列是串行的，所以此刻除本次之外不可能有正在跑的构建；仍把 `queued`/`running`
/// 的 id 一并当活名单传进来，万一以后放开并发也不会误删。
pub fn stale_build_dirs(names: &[String], live: &[String], current: &str) -> Vec<String> {
    names
        .iter()
        .filter(|n| *n != current && !live.iter().any(|l| l == *n))
        .cloned()
        .collect()
}

/// 扫一遍构建机的 `<workdir>/builds/`，删掉已经没有对应活构建的目录。
/// 返回删掉的目录名（进日志与摘要）。失败不抛：残留目录不改变构建结论。
pub async fn sweep_stale_remote_builds(db: &Db, runner: &SshRunner, workdir: &str, current: &str) -> Vec<String> {
    let root = format!("{workdir}/builds");
    let out = match runner.exec(&format!("find {} -mindepth 1 -maxdepth 1 -type d -printf '%f\n' 2>/dev/null", crate::spec::sh_quote(&root))).await {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(error = %e, "扫描远端 builds 目录失败，跳过残留清理");
            return Vec::new();
        }
    };
    let dirs: Vec<String> = out.stdout.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    if dirs.is_empty() {
        return Vec::new();
    }
    let live: Vec<String> = {
        let g = db.lock().await;
        let mut st = match g.prepare("SELECT id FROM builds WHERE status IN ('queued','running')") {
            Ok(st) => st,
            Err(_) => return Vec::new(),
        };
        use rusqlite::Row;
        st.query_map([], |r: &Row| r.get::<_, String>(0)).map(|rows| rows.filter_map(|x| x.ok()).collect()).unwrap_or_default()
    };
    let mut removed = Vec::new();
    for name in stale_build_dirs(&dirs, &live, current) {
        let path = format!("{root}/{name}");
        match runner.rm_rf(&path, workdir).await {
            Ok(()) => removed.push(name),
            Err(e) => tracing::warn!(path, error = %e, "删除远端残留构建目录失败"),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(path: &str, bytes: u64, last_used: i64) -> IbEntry {
        IbEntry { path: path.into(), bytes, last_used }
    }

    #[test]
    fn under_limit_deletes_nothing() {
        let v = [e("/ib/a", 5_000, 10), e("/ib/b", 5_000, 20)];
        assert_eq!(pick_lru(&v, 10_000, 20_000), Vec::<String>::new());
        // 刚好等于上限也不算超（"20 GB 上限"的意思是到 20 GB 还能用）
        assert_eq!(pick_lru(&v, 20_000, 20_000), Vec::<String>::new());
    }

    #[test]
    fn deletes_oldest_first_only_until_back_under_limit() {
        let v = [e("/ib/oldest", 8_000, 100), e("/ib/middle", 3_000, 200), e("/ib/newest", 3_000, 300)];
        // 总 14000 / 上限 10000：删最老的 8000 就回到限内，后面两个不该动
        assert_eq!(pick_lru(&v, 14_000, 10_000), vec!["/ib/oldest".to_string()]);
        // 上限 5000：删掉 oldest 还剩 6000 > 5000，于是再删 middle；newest（刚用过的）保住
        assert_eq!(pick_lru(&v, 14_000, 5_000), vec!["/ib/oldest".to_string(), "/ib/middle".to_string()]);
        // 边界：删到"正好等于上限"就停手（6000 ≤ 6000），不必多删一个让下次又重下
        assert_eq!(pick_lru(&v, 14_000, 6_000), vec!["/ib/oldest".to_string()]);
        // 上限 0：全删（宁可重下，也别把磁盘写满 —— 写满的现象是 make 随机失败）
        assert_eq!(pick_lru(&v, 14_000, 0).len(), 3);
    }

    #[test]
    fn same_timestamp_is_broken_by_path() {
        let v = [e("/ib/z", 1_000, 7), e("/ib/a", 1_000, 7)];
        assert_eq!(pick_lru(&v, 2_000, 1_000), vec!["/ib/a".to_string()]);
    }

    #[test]
    fn stale_dirs_skip_live_and_current() {
        let names: Vec<String> = ["b-old", "b-running", "b-queued", "b-now"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let live = vec!["b-running".to_string(), "b-queued".to_string()];
        // 本次构建的目录由常规收尾负责，这里不碰；queued/running 更不该碰
        assert_eq!(stale_build_dirs(&names, &live, "b-now"), vec!["b-old".to_string()]);
        // 只认名字比对：同一个 id 不会因为是 current 而被删两次，也不会漏删
        // 全部在活名单里 → 一个都不该动
        assert_eq!(stale_build_dirs(&names, &names, "b-now"), Vec::<String>::new());
        assert!(stale_build_dirs(&[], &[], "b-now").is_empty());
    }

    #[test]
    fn describe_names_the_combos_not_the_full_path() {
        let s = describe_ib(&["/opt/wrtbuilder/ib/24.10.7-ath79-generic".into()], 3_221_225_472, 24_746_385_664);
        assert!(s.contains("24.10.7-ath79-generic") && !s.contains("/opt/wrtbuilder"), "{s}");
        assert!(s.contains("GB"), "{s}");
    }
}
