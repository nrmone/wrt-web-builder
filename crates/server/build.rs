//! 编译期闸门（P4）：确认前端产物存在，并把"前端重新 build → 后端要重编"这条依赖写出来。
//!
//! 为什么必须在编译期拦：`rust-embed` 碰到**不存在的目录不会报错**，它只会"嵌进去 0 个文件"。
//! 后果是 `cargo build --release` 照样成功、镜像照样做出来，但浏览器打开 8080 是一片空白
//! （`/` 找不到 `index.html`）—— 构建全绿、部署上去白屏，是最难往回查的失败。
//! 所以这里主动检查，缺了就带上"怎么补"的说明直接让编译失败。

use std::path::PathBuf;

/// 必须与 `src/web.rs` 里 `#[folder = "$CARGO_MANIFEST_DIR/../../frontend/dist"]` 指同一处
/// （`$CARGO_MANIFEST_DIR` 就是这个 crate 的目录，所以两边都落在仓库根的 `frontend/dist`）。
/// 两处注释互相指着对方，改一边就得改另一边。
const DIST_REL: &str = "../../frontend/dist";

fn main() {
    let manifest = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("cargo 编译 build.rs 时一定会设 CARGO_MANIFEST_DIR"),
    );
    let dist = manifest.join(DIST_REL);

    // 前端重新 build（dist 里任何文件变了）都要重编后端，
    // 否则二进制里嵌的还是上一次 build 的 dist：表现为"改了前端页面，重编重跑却没变化"。
    println!("cargo:rerun-if-changed={}", dist.display());

    if dist.join("index.html").is_file() {
        return;
    }

    eprintln!(
        "\nerror: 前端产物缺失：{index}\n\n\
         先构建前端再编后端：\n\
         \x20   cd frontend && npm ci && npm run build\n\n\
         Docker 里同理：做镜像前本机不需要有 dist（多阶段构建自己 build 前端），\n\
         但 Rust 编译阶段必须能看到 frontend/dist —— 见 Dockerfile 里拷贝 dist 的那一步。\n\n\
         为什么要在编译期拦而不是运行时提示：rust-embed 对不存在的目录不会报错，\n\
         只会静悄悄嵌进去 0 个文件，于是二进制构建成功、页面全 404。\n",
        index = dist.join("index.html").display(),
    );
    std::process::exit(1);
}
