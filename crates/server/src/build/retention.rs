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
//!    **"最近 N 个"是按下载源各算一份的**（2026-12-05 拍板）：ImmortalWrt 与 OpenWrt
//!    各留最近 N 个，互不占用名额。两源合着数的话，在某一页连着构建 N 次就会把
//!    **另一页**的产物文件全删成"产物已清理" —— 用户只在另一页看到一堆下不了的固件，
//!    而这一页的操作看起来完全正常，最难往"是保留策略干的"上想。
//!    代价是磁盘峰值变成 2×N 个固件（单用户、内网、固件 10 MB 量级，可以接受）。
//!
//! 2. **构建机工具链缓存**（`/opt/wrtbuilder/ib/`）：一份 ImageBuilder 解压后 1~3 GB，
//!    装得下几十个组合就会把磁盘吃穿。总量超过 `ib_max_gb`（默认 20 GB，env `IWRT_IB_MAX_GB`）
//!    时按 **LRU 删整个组合目录**（含 tar 包与解压目录），一次都不留一半 —— 半个解压目录
//!    会被"缓存看起来在"骗到，下次构建在 `make image` 里报一句莫名其妙的错。
//!
//! LRU 的"最近使用"取 `<组合>/.iwrt-ib` 标记文件的 mtime：`toolchain::prepare()` 每次命中缓存
//! 都会把它 touch 一遍，所以这个时间就是"最后一次真正被构建用到"的时间。
//! 不用目录 mtime：`du`/`ls` 不改它，但重新解压会改，两者混在一起会让 LRU 猜错该删谁。
//!
//! 还有第三件清理，不在上面两账里：**用户主动触发的「清除历史」**
//! （[`clear_preview`] / [`clear_source`]）。它把某一个源的构建记录、本地产物文件、
//! 构建机残留目录，以及（勾选时）该源的工具链缓存一起删掉，**只动那一源**。
//! 为什么不复用上面的 LRU：LRU 是"超上限才删、按最近使用挑"，这里是"用户说全删就全删"，
//! 判据与边界完全不同（决策依据见 `plans/fix-warn-color-and-clear-history.md`）。

use std::path::Path;

use rusqlite::params;
use serde::Serialize;

use crate::config::{Config, Source};
use crate::db::Db;
use crate::error::ApiError;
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

/// 数一下目录里有多少文件、占多少字节（只统计要删的那几个，别全库扫）。
///
/// 两个数一起给：确认框里"8 个 / 132 MB"缺一不可 —— 只报字节数，
/// 用户看不出这 132 MB 是 8 个固件还是 8000 个碎片。
fn dir_usage(path: &Path) -> (u64, u64) {
    let mut total = 0u64;
    let mut files = 0u64;
    let Ok(rd) = std::fs::read_dir(path) else {
        return (0, 0);
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            let (f, b) = dir_usage(&p);
            files += f;
            total += b;
        } else {
            files += 1;
            total += meta.len();
        }
    }
    (files, total)
}

/// 从"已按 (source, created_at DESC) 排好"的 `(id, source)` 清单里挑出该删的：
/// **每个源各留最近 `keep` 个**，其余删。
///
/// 抽成纯函数是为了能脱离数据库钉死这条规则：两源合着数出过真实事故
/// （在一页连着构建 keep 次，就把另一页的产物文件全删成"产物已清理"）。
///
/// `keep=0` 表示"一个都不留"，不当成"全部保留"处理（与 [`prune_local`] 同口径）。
pub fn pick_local_prune(rows: &[(String, String)], keep: usize) -> Vec<String> {
    let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for (id, source) in rows {
        let n = seen.entry(source.as_str()).or_insert(0);
        *n += 1;
        if *n > keep {
            out.push(id.clone());
        }
    }
    out
}

/// 本地产物保留策略：留最近 `keep` 个，其余删文件 + `artifacts_kept=0`。
///
/// **"最近 `keep` 个"是每个下载源各算一份**（见模块头）：ImmortalWrt 留最近 `keep` 个、
/// OpenWrt 也留最近 `keep` 个，互不占用名额。
///
/// `keep=0` 表示"一个都不留"（有人就想只留日志），不当成"全部保留"处理。
pub async fn prune_local(cfg: &Config, db: &Db, keep: usize) -> Result<LocalPrune, ApiError> {
    let rows: Vec<(String, String)> = {
        let g = db.lock().await;
        let mut stmt = g
            .prepare(
                "SELECT b.id, b.source FROM builds b
                  WHERE b.artifacts_kept=1
                    AND EXISTS (SELECT 1 FROM artifacts a WHERE a.build_id=b.id AND a.present=1)
                  ORDER BY b.source, b.created_at DESC, b.id DESC",
            )
            .map_err(|e| ApiError::internal(format!("读取产物保留清单失败：{e}")))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| ApiError::internal(format!("读取产物保留清单失败：{e}")))?;
        rows.map(|x| x.map_err(|e| ApiError::internal(format!("读取产物保留清单失败：{e}"))))
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut report = LocalPrune::default();
    for id in pick_local_prune(&rows, keep) {
        let dir = crate::build::artifact::local_dir(cfg, &id);
        let size = dir_usage(&dir).1;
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
pub async fn ib_usage(runner: &dyn Runner, ib_dir: &str) -> Result<(u64, Vec<IbEntry>), RunError> {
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
pub async fn ib_total(runner: &dyn Runner, ib_dir: &str) -> Result<u64, RunError> {
    Ok(ib_usage(runner, ib_dir).await?.0)
}

/// 超上限就按 LRU 删整个组合目录。返回（删掉的路径，释放字节数）。
///
/// 删的是 `<ib>/<version>-<target>-<subtarget>/` 整目录 —— 里面的 tar 包和解压目录必须一起走。
/// `rm_rf` 自带前缀断言：路径不在 `ib_dir` 下面就直接拒绝，避免被奇怪的目录名带偏去删别处。
pub async fn evict_ib(runner: &dyn Runner, ib_dir: &str, limit_bytes: u64) -> Result<(Vec<String>, u64), RunError> {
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
pub async fn sweep_stale_remote_builds(db: &Db, runner: &dyn Runner, workdir: &str, current: &str) -> Vec<String> {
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

// ─────────────────────── 用户主动「清除历史」（只动一个源） ───────────────────────

/// 「清除历史」的预览（**只读**，一个字节都不删）。
///
/// 为什么先预览再删：这个操作不可逆，而"会删掉什么"横跨四个地方
/// （库里的记录、本地产物、构建机残留目录、工具链缓存）。
/// 让用户在确认框里看到真实数字，总好过事后才发现"我的固件怎么没了"。
#[derive(Debug, Serialize)]
pub struct ClearPreview {
    pub source: String,
    /// 面向用户的名字（确认框标题用）
    pub label: String,
    /// 该源的构建记录条数（含日志、产物清单、sha256）
    pub builds: i64,
    /// 其中"本地产物目录还在"的构建条数
    pub artifact_builds: i64,
    /// 本地产物文件个数
    pub artifact_files: i64,
    /// 本地产物字节数
    pub artifact_bytes: u64,
    /// 该源在 `ib_cache/` 里的工具链组合数
    pub ib_dirs: i64,
    /// 该源的工具链缓存字节数
    pub ib_bytes: u64,
    /// 工具链缓存扫不动时的原因（构建机连不上、目录权限不对……）。
    ///
    /// 为什么不直接报错让整次预览失败：记录与本地产物是**一定**清得掉的，
    /// 为"读不到构建机"把整个按钮废掉不划算。有了这个字段，
    /// 确认框照样能开、照样能清记录，只是工具链那一行改成"读不到"。
    pub ib_error: Option<String>,
    /// 本页有 `queued` / `running` 的构建：true 时不许清（执行接口回 409）
    pub blocked: bool,
    /// blocked 时是哪些构建。前端要点名，别只说"有构建在跑"
    pub blocked_builds: Vec<String>,
}

/// 「清除历史」的执行结果。
#[derive(Debug, Default, Serialize)]
pub struct ClearResult {
    pub source: String,
    /// 删掉的构建记录条数
    pub deleted_builds: i64,
    /// 连带删掉的日志行数
    pub deleted_events: i64,
    /// 连带删掉的产物清单行数
    pub deleted_artifact_rows: i64,
    /// 删掉的本地产物目录个数
    pub artifact_dirs: i64,
    /// 释放的本地字节数
    pub freed_bytes: u64,
    /// 这次有没有连工具链缓存一起清
    pub ib: bool,
    /// 删掉的工具链组合目录个数
    pub ib_dirs: i64,
    /// 工具链缓存释放的字节数（**估算**：`du` 是删之前量的）
    pub ib_freed_bytes: u64,
    /// 构建机上被一并清掉的残留构建目录名
    pub remote_build_dirs: Vec<String>,
    /// 没删干净的路径（权限/挂载问题）。不影响"记录已删"这个结论，但要让用户看见
    pub failed: Vec<String>,
}

/// 该源在 `ib_cache/` 里的组合目录。
///
/// 判据是**目录名以 `<slug>-` 开头**（`toolchain::ib_key()` 的第一段就是源 slug）。
/// 早于双源改造留下的**没有源前缀**的旧组合不会被任何一页认领 ——
/// 宁可留着占磁盘（`ib_max_gb` 的 LRU 上限照样管它），也不要猜它是谁的然后删错。
fn ib_entries_for(entries: &[IbEntry], source: Source) -> Vec<&IbEntry> {
    let prefix = format!("{}-", source.slug());
    entries
        .iter()
        .filter(|e| {
            Path::new(&e.path)
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with(&prefix))
                .unwrap_or(false)
        })
        .collect()
}

/// 该源有没有 `queued` / `running` 的构建（清除前的闸门）。
///
/// 只看**本页**：另一页在跑不影响 —— 它用的是另一源的 IB 组合与另一批构建目录，
/// 跟要删的东西没有交集。反过来，本页有在跑的构建时去删它的目录，
/// 会让那次构建中途报一句与真因毫不相干的错。
fn blocked_builds_q(g: &rusqlite::Connection, source: Source) -> Result<Vec<String>, ApiError> {
    let mut stmt = g
        .prepare("SELECT id FROM builds WHERE source=?1 AND status IN ('queued','running') ORDER BY queue_pos, created_at")
        .map_err(|e| ApiError::internal(format!("查询构建状态失败：{e}")))?;
    let rows = stmt
        .query_map(params![source.slug()], |r| r.get::<_, String>(0))
        .map_err(|e| ApiError::internal(format!("查询构建状态失败：{e}")))?;
    rows.map(|x| x.map_err(|e| ApiError::internal(format!("查询构建状态失败：{e}"))))
        .collect::<Result<Vec<_>, _>>()
}

/// 该源全部构建 id（新→旧）。
fn source_build_ids_q(g: &rusqlite::Connection, source: Source) -> Result<Vec<String>, ApiError> {
    let mut stmt = g
        .prepare("SELECT id FROM builds WHERE source=?1 ORDER BY created_at DESC, id DESC")
        .map_err(|e| ApiError::internal(format!("读取构建清单失败：{e}")))?;
    let rows = stmt
        .query_map(params![source.slug()], |r| r.get::<_, String>(0))
        .map_err(|e| ApiError::internal(format!("读取构建清单失败：{e}")))?;
    rows.map(|x| x.map_err(|e| ApiError::internal(format!("读取构建清单失败：{e}"))))
        .collect::<Result<Vec<_>, _>>()
}

/// 清除预览。只读。
pub async fn clear_preview(
    cfg: &Config,
    db: &Db,
    runner: &dyn Runner,
    source: Source,
) -> Result<ClearPreview, ApiError> {
    let (builds, blocked_builds, ids) = {
        let g = db.lock().await;
        let n: i64 = g
            .query_row(
                "SELECT COUNT(*) FROM builds WHERE source=?1",
                params![source.slug()],
                |r| r.get(0),
            )
            .map_err(|e| ApiError::internal(format!("统计构建记录失败：{e}")))?;
        (n, blocked_builds_q(&g, source)?, source_build_ids_q(&g, source)?)
    };

    // 本地产物：逐条看目录还在不在、里面多少文件多少字节。
    // 只扫该源的那几条，不扫全库 —— 另一源的目录跟这次操作无关。
    let mut artifact_builds = 0i64;
    let mut artifact_files = 0i64;
    let mut artifact_bytes = 0u64;
    for id in &ids {
        let dir = crate::build::artifact::local_dir(cfg, id);
        if dir.is_dir() {
            let (f, b) = dir_usage(&dir);
            artifact_builds += 1;
            artifact_files += f as i64;
            artifact_bytes = artifact_bytes.saturating_add(b);
        }
    }

    // 工具链缓存：与 LRU 用同一份扫描，再按源前缀挑出来。
    // 扫不动不算失败（见 `ib_error` 的说明）：数字报 0，把原因带回去让前端说清楚。
    let (ib_dirs, ib_bytes, ib_error) = match ib_usage(runner, &cfg.ib_cache_dir).await {
        Ok((_, all)) => {
            let mine = ib_entries_for(&all, source);
            (mine.len() as i64, mine.iter().map(|e| e.bytes).sum(), None)
        }
        Err(e) => (0, 0, Some(format!("读不到工具链缓存 {}：{e}", cfg.ib_cache_dir))),
    };

    Ok(ClearPreview {
        source: source.slug().to_string(),
        label: source.label().to_string(),
        builds,
        artifact_builds,
        artifact_files,
        artifact_bytes,
        ib_dirs,
        ib_bytes,
        ib_error,
        blocked: !blocked_builds.is_empty(),
        blocked_builds,
    })
}

/// 执行清除。**只动 `source` 这一源**，另一源的东西一个都不碰。
///
/// 顺序是刻意的：**先删文件，最后删库**。反过来（先删库）一旦删文件失败，
/// 磁盘上就留下一批**没有任何记录指向**的孤儿目录 —— 保留策略是按 `builds` 表挑目标的，
/// 再也扫不到它们，只能人工去 `rm`。现在这个顺序最坏情况是"记录还在、文件没了"，
/// 那个状态页面本来就会显示，也能重试。
///
/// 删不掉的路径进 [`ClearResult::failed`]，不让整次操作半途而废：
/// 用户点的是"清除历史"，不是"原子地清除历史"。
pub async fn clear_source(
    cfg: &Config,
    db: &Db,
    runner: &dyn Runner,
    source: Source,
    ib: bool,
) -> Result<ClearResult, ApiError> {
    let blocked = {
        let g = db.lock().await;
        blocked_builds_q(&g, source)?
    };
    if !blocked.is_empty() {
        return Err(ApiError::conflict(
            crate::error::Code::BuildRunning,
            format!(
                "{} 这边还有构建在排队或正在跑（{}），先等它们结束再清除历史",
                source.label(),
                blocked.join("、")
            ),
            Some(serde_json::json!({ "build_ids": blocked })),
        ));
    }

    let ids = {
        let g = db.lock().await;
        source_build_ids_q(&g, source)?
    };

    let mut report = ClearResult { source: source.slug().to_string(), ..Default::default() };

    // 1) 本地产物目录
    for id in &ids {
        let dir = crate::build::artifact::local_dir(cfg, id);
        let bytes = dir_usage(&dir).1;
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                report.artifact_dirs += 1;
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
            }
            // 目录本来就不在（保留策略删过、或用户手工删过）：不算失败
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => report.failed.push(format!("{}：{e}", dir.display())),
        }
    }

    // 2) 构建机上的残留构建目录：一次 find 拿全量名字，与库里的 id 求交集。
    //    不做"按 id 逐个 rm"：N 条构建就是 N 次 SSH 往返，而这里只需要一次。
    //
    //    扫不动就记一笔继续走，不中断：残留目录是**顺带**清的，
    //    用户点"清除历史"要的是记录与固件没了。为一句"构建机连不上"把整次清空中断，
    //    用户只能再点一遍，而第二遍还是卡在同一个地方。
    //    （与 `sweep_stale_remote_builds` 同口径：那边扫失败也只 warn 一句就返回空。）
    match list_remote_build_dirs(runner, &cfg.workdir).await {
        Ok(existing) => {
            for name in existing.iter().filter(|n| ids.iter().any(|id| id == *n)) {
                let path = format!("{}/builds/{name}", cfg.workdir.trim_end_matches('/'));
                match runner.rm_rf(&path, &cfg.workdir).await {
                    Ok(()) => report.remote_build_dirs.push(name.clone()),
                    Err(e) => report.failed.push(format!("{path}：{e}")),
                }
            }
        }
        Err(e) => report.failed.push(format!("构建机残留目录没扫成：{e}")),
    }

    // 3) 工具链缓存（勾选了才删）。按源前缀挑，另一源的组合一个都不碰。
    //    同样：扫不动只记一笔，别把已经删到一半的记录留在库里。
    if ib {
        report.ib = true;
        match ib_usage(runner, &cfg.ib_cache_dir).await {
            Ok((_, all)) => {
                for e in ib_entries_for(&all, source) {
                    report.ib_freed_bytes = report.ib_freed_bytes.saturating_add(e.bytes);
                    match runner.rm_rf(&e.path, &cfg.ib_cache_dir).await {
                        Ok(()) => report.ib_dirs += 1,
                        Err(err) => report.failed.push(format!("{}：{err}", e.path)),
                    }
                }
            }
            Err(e) => report.failed.push(format!("工具链缓存没扫成 {}：{e}", cfg.ib_cache_dir)),
        }
    }

    // 4) 最后删库：一个事务、三张表。子查询引用 builds，所以必须先删两张子表。
    //    表之间没有外键约束（schema 里就没声明），所以三条 DELETE 都得显式写。
    {
        let mut g = db.lock().await;
        let tx = g
            .transaction()
            .map_err(|e| ApiError::internal(format!("开启清理事务失败：{e}")))?;
        let events = tx
            .execute(
                "DELETE FROM build_events WHERE build_id IN (SELECT id FROM builds WHERE source=?1)",
                params![source.slug()],
            )
            .map_err(|e| ApiError::internal(format!("删除构建日志失败：{e}")))?;
        let artifacts = tx
            .execute(
                "DELETE FROM artifacts WHERE build_id IN (SELECT id FROM builds WHERE source=?1)",
                params![source.slug()],
            )
            .map_err(|e| ApiError::internal(format!("删除产物清单失败：{e}")))?;
        let builds = tx
            .execute("DELETE FROM builds WHERE source=?1", params![source.slug()])
            .map_err(|e| ApiError::internal(format!("删除构建记录失败：{e}")))?;
        tx.commit()
            .map_err(|e| ApiError::internal(format!("提交清理事务失败：{e}")))?;
        report.deleted_builds = builds as i64;
        report.deleted_events = events as i64;
        report.deleted_artifact_rows = artifacts as i64;
    }

    Ok(report)
}

/// `<workdir>/builds` 下现存的目录名。目录不存在回空表
/// （还没用这个模式跑过构建是正常状态，不是错误）。
async fn list_remote_build_dirs(runner: &dyn Runner, workdir: &str) -> Result<Vec<String>, RunError> {
    let root = format!("{}/builds", workdir.trim_end_matches('/'));
    let out = runner
        .exec(&format!(
            "find {} -mindepth 1 -maxdepth 1 -type d -printf '%f\n' 2>/dev/null",
            crate::spec::sh_quote(&root)
        ))
        .await?;
    Ok(out.stdout.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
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

    /// 保留名额按源各算一份。这条规则出过真实事故，必须钉死：
    /// 两源合着数的话，在 OpenWrt 页连着构建 keep 次就会把 ImmortalWrt 页的产物删光，
    /// 而用户在 OpenWrt 页看不出任何异常。
    #[test]
    fn keep_is_counted_per_source_not_across_both() {
        // 输入按 (source, created_at DESC) 排好，与 SQL 的 ORDER BY 一致
        let rows = vec![
            ("o1".to_string(), "openwrt".to_string()),
            ("o2".to_string(), "openwrt".to_string()),
            ("i1".to_string(), "immortalwrt".to_string()),
            ("i2".to_string(), "immortalwrt".to_string()),
        ];
        // keep=1：每源各留最新一个，各删一个
        assert_eq!(pick_local_prune(&rows, 1), vec!["o2".to_string(), "i2".to_string()]);
        // keep=2：两源都没超，一个都不删
        assert!(pick_local_prune(&rows, 2).is_empty());
        // keep=0：全删（"一个都不留"，不是"全部保留"）
        assert_eq!(pick_local_prune(&rows, 0).len(), 4);
    }

    /// 单源场景与改造前行为一致（回归保护：别把老行为改坏了）
    #[test]
    fn single_source_keeps_newest_n_as_before() {
        let rows = vec![
            ("b4".to_string(), "immortalwrt".to_string()),
            ("b3".to_string(), "immortalwrt".to_string()),
            ("b2".to_string(), "immortalwrt".to_string()),
            ("b1".to_string(), "immortalwrt".to_string()),
        ];
        assert_eq!(pick_local_prune(&rows, 2), vec!["b2".to_string(), "b1".to_string()]);
    }

    /// 「清除历史」只认领带本源前缀的工具链目录。
    /// 没有源前缀的旧目录谁都不认领 —— 宁可留着占磁盘（LRU 上限照样管），
    /// 也不要猜它是谁的然后删错另一源的缓存。
    #[test]
    fn clear_claims_only_its_own_source_ib_dirs() {
        let all = [
            e("/ib/immortalwrt-24.10.7-ath79-generic", 1_000, 1),
            e("/ib/immortalwrt-snapshots-x86-64", 2_000, 2),
            e("/ib/openwrt-24.10.7-ath79-generic", 3_000, 3),
            e("/ib/23.05.0-ath79-generic", 9_000, 4),
        ];
        let iw: Vec<String> = ib_entries_for(&all, Source::Immortalwrt)
            .iter()
            .map(|e| e.path.clone())
            .collect();
        assert_eq!(iw, vec!["/ib/immortalwrt-24.10.7-ath79-generic", "/ib/immortalwrt-snapshots-x86-64"]);
        let ow: Vec<String> = ib_entries_for(&all, Source::Openwrt).iter().map(|e| e.path.clone()).collect();
        assert_eq!(ow, vec!["/ib/openwrt-24.10.7-ath79-generic"]);
        // 两源认领的加起来 ≠ 全表：那份没前缀的旧目录不属于任何一页
        assert_ne!(iw.len() + ow.len(), all.len());
    }
}
