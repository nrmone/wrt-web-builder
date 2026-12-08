//! 第三方包 `deploy → 收尾清理` 在**真文件系统**上的回归测试（不需要构建机）。
//!
//! 钉的是 2026-12-04 那次假警报的根因：收尾的 `Deployed::cleanup` 拿 **workdir** 当前缀去删
//! `ib_cache` 下的文件 —— 两个目录是并列兄弟（旧布局里才是父子），`rm_rf` 的前缀守卫每条都拒，
//! 于是每条带第三方包的构建都报 9 条 `residue_left`（文件其实随后被 purge 删掉了，纯误导）。
//! 更糟的场景是老缓存缺官方清单：那时名单清理是唯一手段，被挡死就是**真残留**。
//!
//! 这里刻意按 `config::derive_paths` 现在的**并列布局**（`<data>/builder` 与 `<data>/ib_cache`）
//! 搭目录，以后布局再挪，这里先炸。
//!
//! ```bash
//! cargo test -p wrt-web-builder --test repo_local -- --nocapture
//! ```

use std::path::Path;

use wrt_web_builder::build::{repo, toolchain};
use wrt_web_builder::runner::local::LocalRunner;

/// 按生产布局搭一份 `<data>`：builder（workdir）与 ib_cache/<key>/<IB 根> 并列。
/// 返回 (data, workdir, ib_dir, ib_root)，全部是字符串路径。
fn sibling_layout(tag: &str) -> (std::path::PathBuf, String, String, String) {
    let data = std::env::temp_dir().join(format!("iwrt-repolocal-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let workdir = data.join("builder");
    let ib_dir = data.join("ib_cache").join("24.10.7-x86-64-generic");
    let ib_root = ib_dir.join("immortalwrt-imagebuilder-24.10.7-x86-64.Linux-x86_64");
    std::fs::create_dir_all(ib_root.join("packages")).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();
    (
        data,
        workdir.to_string_lossy().to_string(),
        ib_dir.to_string_lossy().to_string(),
        ib_root.to_string_lossy().to_string(),
    )
}

/// 官方预置三个包 + 一份上一轮的残留包 + 官方清单。名字按实测官方包体写。
fn seed_official_packages(ib_root: &str, ib_dir: &str) {
    let mk = |rel: &str| {
        let p = Path::new(ib_root).join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "official").unwrap();
    };
    mk("packages/README.md");
    mk("packages/libc-1.2.5-r5.apk");
    mk("packages/kernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk");
    mk("packages/stale-from-last-build_1.0_all.ipk");
    std::fs::write(
        toolchain::packages_allowlist_path(ib_dir),
        "README.md\nlibc-1.2.5-r5.apk\nkernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk\n",
    )
    .unwrap();
}

fn exists(ib_root: &str, rel: &str) -> bool {
    Path::new(ib_root).join(rel).exists()
}

/// 主回归：并列布局下 `deploy → purge(本次名单)`，上传的包与索引删净、官方包一个没动、
/// `failed` 为空 —— **没有任何一条「不在允许的前缀」误报**。
/// 顺带确认更早轮次的残留（不在本次名单、也不在官方清单）被按清单的判据一起删掉。
#[tokio::test]
async fn deploy_then_cleanup_in_sibling_layout() {
    let (data, _workdir, ib_dir, ib_root) = sibling_layout("deploy");
    seed_official_packages(&ib_root, &ib_dir);

    // 本次要上传的两个包：放 workdir 侧的 builds/<id>/repo/dl 里（deploy 用 `cp -f`，内容随意）
    let build_dir = format!("{_workdir}/builds/b1");
    let dirs = repo::RepoDirs::new(&build_dir, &ib_root);
    std::fs::create_dir_all(&dirs.dl).unwrap();
    let srcs: Vec<String> = ["nikki_1.26.2-r1_all.ipk", "mihomo_1.18.0_x86_64.ipk"]
        .iter()
        .map(|n| {
            let p = Path::new(&dirs.dl).join(n);
            std::fs::write(&p, "thirdparty").unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();

    let runner = LocalRunner::new();
    let deployed = repo::deploy(&runner, &dirs, &srcs).await.expect("deploy 该成功");
    assert_eq!(deployed.ib_root, ib_root, "Deployed 要记住当初的 IB 根");
    assert_eq!(deployed.files.len(), 2);
    assert!(exists(&ib_root, "packages/nikki_1.26.2-r1_all.ipk"), "包应已进 packages/");
    assert!(exists(&ib_root, "packages/mihomo_1.18.0_x86_64.ipk"));

    // 收尾：与 pipeline::cleanup 同一条路 —— 名单喂给 purge，不再有独立的 Deployed::cleanup
    let p = toolchain::purge_shared_ib_state(&runner, &ib_dir, &ib_root, &deployed.to_purge())
        .await
        .expect("清理该跑成");
    assert!(p.failed.is_empty(), "并列布局下不该有任何「不在允许的前缀」：{:?}", p.failed);

    // 1. 本次上传的删净，并按名字进摘要（`after_packages` 要继续列得出它们）
    assert!(!exists(&ib_root, "packages/nikki_1.26.2-r1_all.ipk"));
    assert!(!exists(&ib_root, "packages/mihomo_1.18.0_x86_64.ipk"));
    let mut names = p.packages.clone();
    names.sort();
    assert_eq!(
        names,
        vec![
            "mihomo_1.18.0_x86_64.ipk",
            "nikki_1.26.2-r1_all.ipk",
            "stale-from-last-build_1.0_all.ipk"
        ],
        "本次上传 + 上一轮残留都要删、都要报告"
    );
    // 2. 官方包一个没动
    assert!(exists(&ib_root, "packages/README.md"));
    assert!(exists(&ib_root, "packages/libc-1.2.5-r5.apk"));
    assert!(exists(&ib_root, "packages/kernel-6.12.103~0413601b1c3f0490e17f340fe09229ea-r1.apk"));
    // 3. workdir 侧毫发无损：清理只应发生在 IB 根里
    assert!(Path::new(&srcs[0]).exists(), "dl/ 里的源文件不归这次清理管");
    assert!(Path::new(&_workdir).exists());

    let _ = std::fs::remove_dir_all(&data);
}

/// 名单里的路径落在 IB 根外（模拟 `RepoDirs` 拼错 / 布局再挪动导致的脱钩）：
/// 必须**不删**、点名进 `failed`（它会汇进 `residue_left`，文案能定位）。
#[tokio::test]
async fn uploaded_path_outside_ib_root_is_reported_not_deleted() {
    let (data, workdir, ib_dir, ib_root) = sibling_layout("escape");
    seed_official_packages(&ib_root, &ib_dir);

    // 一个躺在 workdir（builder）里的文件，假装“本次上传名单”把它带了进来
    let evil = format!("{workdir}/secret.ipk");
    std::fs::write(&evil, "must survive").unwrap();

    let runner = LocalRunner::new();
    // 名单只有这一条：借 `from_ref` 直接借用，不复制出第二个 String
    let uploaded = std::slice::from_ref(&evil);
    let p = toolchain::purge_shared_ib_state(&runner, &ib_dir, &ib_root, uploaded)
        .await
        .expect("越界名单不该让整次清理失败");

    assert!(Path::new(&evil).exists(), "前缀外的文件必须没被删：{:?}", p.failed);
    assert_eq!(p.failed.len(), 1, "{:?}", p.failed);
    assert!(
        p.failed[0].contains("secret.ipk") && p.failed[0].contains("不在允许的前缀"),
        "failed 文案要说明原因：{}",
        p.failed[0]
    );

    let _ = std::fs::remove_dir_all(&data);
}
