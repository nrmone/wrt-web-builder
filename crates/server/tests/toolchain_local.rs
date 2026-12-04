//! 共享 ImageBuilder 缓存的残留清理（`build::toolchain::purge_shared_ib_state`）在
//! **真文件系统**上的行为。用 `LocalRunner`（本机 `/bin/sh`）跑，不需要构建机。
//!
//! 这里要钉住的是“不该删的一个都没动”：清错一次 `packages/` 或 `linux-*`，
//! 下一次构建只会得到一句与真因毫不相干的 opkg/apk 报错，而且要重下 100 MB 才能恢复。
//!
//! ```bash
//! cargo test -p wrt-web-builder --test toolchain_local -- --nocapture
//! ```

use std::path::{Path, PathBuf};

use wrt_web_builder::build::toolchain;
use wrt_web_builder::runner::local::LocalRunner;
use wrt_web_builder::runner::Runner;

/// 造一棵假 IB：官方包、残留包、生成的索引、半截 rootfs、linux-* 预置包各就各位。
/// 名字全按实测官方包体与真实构建后的目录形状写（24.10 opkg + 25.12 apk 混合，
/// 因为清理要同时扛住两种包管理器）。
fn fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("iwrt-purge-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let ib_dir = base.join("ib").join("24.10.7-x86-64-generic");
    let ib_root = ib_dir.join("immortalwrt-imagebuilder-24.10.7-x86-64.Linux-x86_64");
    let mk = |rel: &str| {
        let p = ib_root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "x").unwrap();
    };
    // 官方自带的包（会在 .iwrt-ib-packages 里）
    mk("packages/README.md");
    mk("packages/libc-1.2.5-r5.apk");
    mk("packages/kernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk");
    mk("packages/Packages");
    // 上一次构建残留的第三方包（不在官方清单里）
    mk("packages/foo_1.0_x86_64.ipk");
    mk("packages/my-mod_2~rc1_x86_64.ipk");
    // make 自己生成的索引（删了会重建；留着会让索引写着已删掉的包）
    mk("packages/Packages.gz");
    mk("packages/packages.adb");
    // 半截 rootfs：上次 make image 被杀留下的（要删）
    mk("build_dir/target-x86_64_glibc/root-x86/lib/apk/db/installed");
    mk("build_dir/target-x86_64_glibc/root-ath79/etc/hostname");
    // 预置 libc/kernel 的包文件在 linux-* 下：**绝不能删**（删了装包只会报无关的错）
    mk("build_dir/target-x86_64_glibc/linux-ath79/libc_1.2.5-r5_x86_64.ipk");
    mk("build_dir/target-x86_64_glibc/linux-ath79/kernel_6.12_x86_64.ipk");
    // 名字里带 root 但不是 root-* 的目录：不能误删
    mk("build_dir/target-x86_64_glibc/rootless-build/keepme");
    mk("build_dir/kernel-build-artifacts/root-thing/keepme");
    std::fs::create_dir_all(&ib_dir).unwrap();
    (base, ib_dir, ib_root)
}

fn write_allowlist(ib_dir: &Path, body: &str) {
    std::fs::write(toolchain::packages_allowlist_path(&ib_dir.to_string_lossy()), body).unwrap();
}

fn exists(ib_root: &Path, rel: &str) -> bool {
    ib_root.join(rel).exists()
}

#[tokio::test]
async fn purge_removes_residue_but_keeps_official_and_linux() {
    let (base, ib_dir, ib_root) = fixture("ok");
    let ib_dir = ib_dir.to_string_lossy().to_string();
    let ib_root_s = ib_root.to_string_lossy().to_string();
    write_allowlist(
        Path::new(&ib_dir),
        "Packages\nREADME.md\nkernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk\nlibc-1.2.5-r5.apk\n",
    );

    let runner = LocalRunner::new();
    let p = toolchain::purge_shared_ib_state(&runner, &ib_dir, &ib_root_s, &[])
        .await
        .expect("清理该跑成");

    // 1. 残留包删了，按名字列出来（日志与摘要要用它回答“本次清了什么”）
    let mut pkgs = p.packages.clone();
    pkgs.sort();
    assert_eq!(pkgs, vec!["foo_1.0_x86_64.ipk", "my-mod_2~rc1_x86_64.ipk"]);
    // 2. 包索引也删（make 会重建），但记在 indexes 里，不混进“残留包”。
    //    注：24.10 官方包里确实带一份 `Packages`，但它属于**派生文件**：
    //    留着就会出现“索引里写着上一轮那个已被删掉的包”（删文件不会让索引变新，make 不会主动重建），
    //    所以按索引处理而不是按白名单保留。
    let mut idx = p.indexes.clone();
    idx.sort();
    assert_eq!(idx, vec!["Packages", "Packages.gz", "packages.adb"]);
    assert!(p.failed.is_empty(), "不该有失败：{:?}", p.failed);
    assert!(!p.allowlist_missing);

    // 3. 官方包一个不少（只有索引被刷掉）
    assert!(exists(&ib_root, "packages/README.md"));
    assert!(exists(&ib_root, "packages/libc-1.2.5-r5.apk"));
    assert!(exists(&ib_root, "packages/kernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk"));
    // 4. linux-* 必须活着：那是预置 libc/kernel 的包文件所在，删了下次只会报无关错误
    assert!(exists(
        &ib_root,
        "build_dir/target-x86_64_glibc/linux-ath79/libc_1.2.5-r5_x86_64.ipk"
    ));
    assert!(exists(
        &ib_root,
        "build_dir/target-x86_64_glibc/linux-ath79/kernel_6.12_x86_64.ipk"
    ));
    // 5. 名字带 root 但不是 `<build_dir>/target-*/root-*` 的目录不动
    assert!(exists(&ib_root, "build_dir/target-x86_64_glibc/rootless-build/keepme"));
    assert!(exists(&ib_root, "build_dir/kernel-build-artifacts/root-thing/keepme"));
    // 6. 半截 rootfs 整目录删掉（里面那个 db 文件也没了）
    let mut roots = p.root_dirs.clone();
    roots.sort();
    assert_eq!(
        roots,
        vec![
            format!("{ib_root_s}/build_dir/target-x86_64_glibc/root-ath79"),
            format!("{ib_root_s}/build_dir/target-x86_64_glibc/root-x86"),
        ]
    );
    assert!(!exists(&ib_root, "build_dir/target-x86_64_glibc/root-x86/lib/apk/db/installed"));
    assert!(!exists(&ib_root, "build_dir/target-x86_64_glibc/root-ath79/etc/hostname"));
    // 7. 幂等：再跑一次什么都不删（不会有下一次构建“越清越少”的担心）
    let p2 = toolchain::purge_shared_ib_state(&runner, &ib_dir, &ib_root_s, &[])
        .await
        .expect("第二次也该跑成");
    assert!(p2.packages.is_empty() && p2.indexes.is_empty() && p2.root_dirs.is_empty());
    assert!(exists(
        &ib_root,
        "build_dir/target-x86_64_glibc/linux-ath79/libc_1.2.5-r5_x86_64.ipk"
    ));

    let _ = std::fs::remove_dir_all(&base);
}

/// 老缓存（这套机制上线前建的）没有官方清单：宁可留着残留，也不能把 `packages/` 清空。
/// 现象对比：误删预置包 → `make image` 只会报 `ERROR: Unable to find a kernel for the target`
/// 或一句零参数 opkg 用法错，用户完全查不到是“我们清错了”。
#[tokio::test]
async fn purge_refuses_residue_removal_without_allowlist() {
    let (base, ib_dir, ib_root) = fixture("noallow");
    let ib_dir_s = ib_dir.to_string_lossy().to_string();
    let ib_root_s = ib_root.to_string_lossy().to_string();

    let runner = LocalRunner::new();
    let p = toolchain::purge_shared_ib_state(&runner, &ib_dir_s, &ib_root_s, &[])
        .await
        .expect("没清单也不该报错，只该报告没清");

    assert!(p.allowlist_missing);
    assert!(p.packages.is_empty(), "没清单就不该删任何包");
    assert!(exists(&ib_root, "packages/foo_1.0_x86_64.ipk"), "残留包留着（下次构建仍会看到）");
    assert!(exists(&ib_root, "packages/libc-1.2.5-r5.apk"));
    // root-* 与清单无关，照删：它的判定只看路径形状，不依赖白名单
    assert!(!exists(&ib_root, "build_dir/target-x86_64_glibc/root-x86/lib/apk/db/installed"));
    assert!(exists(
        &ib_root,
        "build_dir/target-x86_64_glibc/linux-ath79/libc_1.2.5-r5_x86_64.ipk"
    ));

    let _ = std::fs::remove_dir_all(&base);
}

/// 收尾调用带上「本次上传名单」时：**缺官方清单**（`allowlist_missing=true`）也要删掉本次上传的包。
/// 这是老缓存场景下的真 bug：按清单的那半判据不敢删任何包，曾经唯一的精确删除器（`Deployed::cleanup`）
/// 又因前缀脱钩被挡死 → 本次上传的 apk 真的留在 `packages/`，下一次构建把它当包源烘进固件。
/// 同时“更早轮次”的残留（不在名单里）没清单仍不敢动，官方包一个不动。
#[tokio::test]
async fn purge_uploaded_list_without_allowlist_still_removes_uploads() {
    let (base, ib_dir, ib_root) = fixture("noallow-uploaded");
    let ib_dir_s = ib_dir.to_string_lossy().to_string();
    let ib_root_s = ib_root.to_string_lossy().to_string();
    let runner = LocalRunner::new();
    let uploaded = vec![
        format!("{ib_root_s}/packages/foo_1.0_x86_64.ipk"),
        format!("{ib_root_s}/packages/packages.adb"),
    ];
    let p = toolchain::purge_shared_ib_state(&runner, &ib_dir_s, &ib_root_s, &uploaded)
        .await
        .expect("没清单也该把本次名单删掉");

    assert!(p.allowlist_missing, "这条用例就是造缺清单的场景");
    assert_eq!(p.packages, vec!["foo_1.0_x86_64.ipk"], "本次上传的包要按名字进摘要");
    assert_eq!(p.failed, Vec::<String>::new(), "{:?}", p.failed);

    assert!(!exists(&ib_root, "packages/foo_1.0_x86_64.ipk"), "本次上传的必须删掉");
    assert!(!exists(&ib_root, "packages/packages.adb"));
    // 不在本次名单里的“更早残留”：没清单仍不敢动（误删官方预置包会直接让构建挂）
    assert!(exists(&ib_root, "packages/my-mod_2~rc1_x86_64.ipk"));
    assert!(exists(&ib_root, "packages/libc-1.2.5-r5.apk"));
    assert!(exists(&ib_root, "packages/kernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk"));

    let _ = std::fs::remove_dir_all(&base);
}

/// 名单里的路径**不落在 IB 根内**时：不删、点名进 `failed`。
/// 名单来自我们自己拼的路径（`RepoDirs`），一旦拼错（历史上 `ib_cache` 就挂在 workdir 下面过），
/// 不加这道断言就会把一条 `/data/builder/...` 混进 `rm -f`。
#[tokio::test]
async fn purge_rejects_uploaded_paths_outside_ib_root() {
    let (base, ib_dir, ib_root) = fixture("outside-uploaded");
    let ib_dir_s = ib_dir.to_string_lossy().to_string();
    let ib_root_s = ib_root.to_string_lossy().to_string();
    let runner = LocalRunner::new();
    // fixture 的兄弟目录：模拟「把 workdir 下的文件当本次上传」的错拼
    let evil = base.join("builder/builds/b1/repo/dl/victim.ipk");
    std::fs::create_dir_all(evil.parent().unwrap()).unwrap();
    std::fs::write(&evil, "do not delete me").unwrap();

    let p = toolchain::purge_shared_ib_state(&runner, &ib_dir_s, &ib_root_s, &[evil.to_string_lossy().to_string()])
        .await
        .expect("越界名单不该让整次清理报错");

    assert!(evil.exists(), "越界路径必须没被删：{:?}", p.failed);
    assert_eq!(p.failed.len(), 1, "{:?}", p.failed);
    let msg = &p.failed[0];
    assert!(msg.contains("victim.ipk") && msg.contains("不在允许的前缀"), "文案要能定位：{msg}");

    let _ = std::fs::remove_dir_all(&base);
}
/// `describe_purge` 是要进日志的：说清删了什么、没清单要说“没敢清”，不能只说“清理完成”。
#[test]
fn describe_purge_is_readable_and_specific() {
    let p = toolchain::Purged {
        packages: vec!["foo_1.0_x86_64.ipk".into()],
        indexes: vec!["Packages.gz".into()],
        root_dirs: vec!["/ib/x/build_dir/target-x86_64_glibc/root-x86".into()],
        ..Default::default()
    };
    let s = toolchain::describe_purge(&p);
    assert!(s.contains("foo_1.0_x86_64.ipk"), "{s}");
    assert!(s.contains("Packages.gz"), "{s}");
    assert!(s.contains("root-* 残留 1 个"), "{s}");
    assert!(s.contains("linux-* 不动"), "{s}");

    let empty = toolchain::Purged::default();
    let s2 = toolchain::describe_purge(&empty);
    assert!(s2.contains("没残留包"), "{s2}");
}

/// 本机执行器要能删掉只读目录里的东西（`root-*` 里可能有 0444 的目录），
/// 顺带确认 `rm_rf` 的前缀守卫不会挡住 IB 内部的正常路径。
#[tokio::test]
async fn rm_rf_prefix_guard_allows_paths_inside_ib_root() {
    let (base, _ib_dir, ib_root) = fixture("rmrf");
    let runner = LocalRunner::new();
    let inside = ib_root.join("build_dir/target-x86_64_glibc/root-x86");
    runner
        .rm_rf(&inside.to_string_lossy(), &ib_root.to_string_lossy())
        .await
        .expect("IB 内的路径该放行");
    assert!(!inside.exists());
    // 前缀外的路径必须被拒（防止 find 输出一条怪路径就删到 IB 外面）
    let outside = base.join("ib");
    let err = runner
        .rm_rf(&outside.to_string_lossy(), &ib_root.to_string_lossy())
        .await
        .expect_err("前缀外必须拒绝");
    let msg = err.to_string();
    assert!(outside.exists(), "被拒就不该真的删：{msg}");
    let _ = std::fs::remove_dir_all(&base);
}
