//! 第三方包下载缓存（`build::repo` 的缓存一节）在真文件系统上的行为，用 `LocalRunner` 跑，
//! 不需要构建机也不需要联网。
//!
//! 这里要钉住三件事：
//! 1. 命中缓存就**不该走网络**（用一个必然连不上的地址做证明）；
//! 2. 日志要能回答“用的是哪一天、哪个 sha256 的文件”——这是不做上游探测的补偿手段；
//! 3. 体积上限按 LRU 删，且只删缓存目录里的东西。
//!
//! ```bash
//! cargo test -p wrt-web-builder --test repo_cache_local -- --nocapture
//! ```

use std::path::{Path, PathBuf};

use wrt_web_builder::build::repo;
use wrt_web_builder::runner::local::LocalRunner;
use wrt_web_builder::runner::Runner;

fn tmp(tag: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("iwrt-repo-cache-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn write_file(p: &Path, len: usize) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, vec![b'x'; len]).unwrap();
}

#[tokio::test]
async fn store_then_lookup_reports_sha_size_and_time() {
    let base = tmp("store");
    let cache = repo::cache_dir(&base.to_string_lossy());
    let runner = LocalRunner::new();
    let url = "https://example.com/files/app_1.0_x86_64.ipk";
    let src = base.join("seed/app_1.0_x86_64.ipk");
    write_file(&src, 1234);

    let stored = repo::cache_store(&runner, &cache, url, &src.to_string_lossy())
        .await
        .expect("写缓存该成功");
    assert_eq!(stored.size, 1234);
    assert_eq!(stored.sha256.len(), 64, "要记真 sha256，日志里靠它认版本");
    assert!(Path::new(&stored.path).exists(), "文件该复制进缓存了");

    // `.meta` 是人能在构建机上直接 `cat` 的：url / file / sha256 / size / cached_at
    let meta_path = Path::new(&stored.path).parent().unwrap().join(".meta");
    let meta = std::fs::read_to_string(&meta_path).unwrap();
    for key in ["url=https://example.com/files/app_1.0_x86_64.ipk", "sha256=", "size=1234", "cached_at="] {
        assert!(meta.contains(key), "`.meta` 缺 {key}：\n{meta}");
    }

    let hit = repo::cache_lookup(&runner, &cache, url)
        .await
        .expect("查询本身该成功")
        .expect("刚写进去就该命中");
    assert_eq!(hit.path, stored.path);
    assert_eq!(hit.sha256, stored.sha256);
    assert_eq!(hit.on_disk, hit.size, "大小一致才算能用");
    assert!(!hit.cached_at.is_empty(), "日志要写缓存时间");

    // 另一条 URL（哪怕文件名一样）不得命中同一个条目
    let other = repo::cache_lookup(&runner, &cache, "https://example.com/other/app_1.0_x86_64.ipk")
        .await
        .expect("查询本身该成功");
    assert!(other.is_none(), "同名不同 URL 不能串味");

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn fetch_hits_cache_without_network_and_refresh_bypasses_cache() {
    let base = tmp("fetch");
    let cache = repo::cache_dir(&base.to_string_lossy());
    let build_dir = base.join("builds/b1");
    let dirs = repo::RepoDirs::new(&build_dir.to_string_lossy(), "/no-such-ib-root");
    let runner = LocalRunner::new();
    // 9 = discard 端口，这里必然连不上：用它当"有没有走网络"的探针
    let url = "http://127.0.0.1:9/never.ipk";
    let seed = base.join("seed/never.ipk");
    write_file(&seed, 700);
    let stored = repo::cache_store(&runner, &cache, url, &seed.to_string_lossy())
        .await
        .expect("喂缓存");

    let f = repo::fetch(&runner, &dirs, &cache, url, 0, false)
        .await
        .expect("命中缓存就该成功，不该去连 127.0.0.1:9");
    assert!(f.from_cache);
    assert_eq!(f.size, stored.size);
    assert!(f.note.contains("缓存于"), "日志要写缓存时间：{}", f.note);
    assert!(f.note.contains("sha256"), "日志要写 sha256：{}", f.note);
    // 落在按来源编号的目录里（两条 URL 同名时不会互相覆盖）
    assert!(f.path.ends_with("/repo/dl/0/never.ipk"), "{}", f.path);
    assert!(Path::new(&f.path).exists());

    // 勾了「本次全部重新下载」：必须真的去下载 —— 这个地址连不上，所以只能失败
    let err = repo::fetch(&runner, &dirs, &cache, url, 1, true)
        .await
        .expect_err("勾了重新下载就不该用缓存");
    assert_eq!(err.stage(), "下载", "失败要归在下载阶段：{err}");

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn corrupt_cache_entry_is_dropped_and_re_downloaded() {
    let base = tmp("corrupt");
    let cache = repo::cache_dir(&base.to_string_lossy());
    let dirs = repo::RepoDirs::new(&base.join("builds/b2").to_string_lossy(), "/no-such-ib-root");
    let runner = LocalRunner::new();
    let url = "http://127.0.0.1:9/broken.ipk";
    let seed = base.join("seed/broken.ipk");
    write_file(&seed, 900);
    let stored = repo::cache_store(&runner, &cache, url, &seed.to_string_lossy())
        .await
        .expect("喂缓存");

    // 模拟"缓存文件被手改小 / 写了一半"：大小与 .meta 记的对不上
    std::fs::write(&stored.path, b"tiny").unwrap();

    let err = repo::fetch(&runner, &dirs, &cache, url, 0, false)
        .await
        .expect_err("条目不可信就该去重下，而这个地址连不上");
    assert_eq!(err.stage(), "下载", "{err}");
    // 那个坏条目已经被丢掉，不会留着下次再坑人
    // 那个坏条目已经被丢掉，不会留着下次再坑人
    assert!(
        !Path::new(&stored.path).parent().unwrap().exists(),
        "坏条目目录该被删掉：{}",
        stored.path
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn cache_prune_drops_the_least_recently_used_entry() {
    let base = tmp("prune");
    let cache = repo::cache_dir(&base.to_string_lossy());
    let runner = LocalRunner::new();
    // (标签, .meta 的 mtime)：mtime 就是"最后一次被用到"（命中时 cache_lookup 会 touch）
    let cases = [
        ("old", "2020-01-01 00:00:00"),
        ("mid", "2021-01-01 00:00:00"),
        ("new", "2030-01-01 00:00:00"),
    ];
    let mut urls: Vec<(&str, String)> = Vec::new();
    for (tag, _) in cases {
        let url = format!("https://example.com/{tag}/mod_1.0_x86_64.ipk");
        let src = base.join(format!("seed/{tag}.ipk"));
        write_file(&src, 900);
        repo::cache_store(&runner, &cache, &url, &src.to_string_lossy())
            .await
            .expect("喂缓存");
        urls.push((tag, url));
    }
    for ((tag, day), url) in cases.into_iter().zip(urls.iter().map(|(_, u)| u.clone())) {
        let entry = repo::cache_entry_dir(&cache, &url).unwrap();
        let _ = tag;
        runner
            .exec(&format!(
                "touch -d '{day}' {}/.meta",
                wrt_web_builder::spec::sh_quote(&entry)
            ))
            .await
            .unwrap();
    }

    let (total, entries) = repo::cache_usage(&runner, &cache).await.expect("用量");
    assert_eq!(entries.len(), 3, "{entries:?}");
    let oldest = entries.iter().min_by_key(|e| e.last_used).expect("有条目");
    // 上限设成"去掉最久没用那个刚好够"：结果就该只删它
    let limit = total - oldest.bytes;
    let (deleted, freed, total_before) = repo::cache_prune(&runner, &cache, limit)
        .await
        .expect("清理该跑成");
    assert_eq!(deleted.len(), 1, "只该删最久没用的那一个：{deleted:?}");
    assert!(deleted[0].ends_with("-mod_1.0_x86_64.ipk"), "{deleted:?}");
    assert_eq!(deleted[0], oldest.path);
    assert!(freed >= oldest.bytes && total_before >= total);
    assert!(!Path::new(&deleted[0]).exists(), "删了就该真没了");
    // 另外两条还能命中
    for (tag, url) in urls.iter() {
        let got = repo::cache_lookup(&runner, &cache, url).await.unwrap();
        if *tag == "old" {
            assert!(got.is_none(), "被 LRU 删掉的就不该再命中");
        } else {
            assert!(got.is_some(), "没被删的该还在：{tag}");
        }
    }
    // 上限之内什么都不删
    let (none, _, _) = repo::cache_prune(&runner, &cache, 1_000_000_000)
        .await
        .expect("没超上限也该正常返回");
    assert!(none.is_empty());

    let _ = std::fs::remove_dir_all(&base);
}

/// 缓存目录必须在 `workdir` 里：收尾与体检都按 `workdir` 划范围，跑到外面就没人管它。
#[test]
fn cache_dir_is_under_workdir() {
    let w = "/data/builder";
    let c = repo::cache_dir(w);
    assert!(c.starts_with(&format!("{w}/")), "{c} 不在 {w} 里");
    assert!(c.ends_with("repo-cache"), "{c}");
}
