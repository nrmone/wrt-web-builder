//! 前端静态资源：编译期内嵌 + SPA fallback（P4）。
//!
//! 为什么内嵌：交付物只有一个二进制。`frontend/dist` 在编译期就进了可执行文件，
//! 部署机上不需要 node/npm，也不用把 dist 目录拷来拷去 —— 少一个"文件没带过去"的故障点。
//!
//! 用 `rust-embed` 之前要知道的三件事（都在 8.14 源码里核对过，不是印象）：
//! 1. **release 构建**：文件字节真的进二进制。
//! 2. **debug 构建（`cargo run`）**：默认不嵌，运行时按编译期记下的绝对/相对路径读磁盘上的 dist。
//!    开发期改前端只需刷新浏览器，不用重编 Rust —— 这是白捡的好处，不是配置出来的。
//! 3. **目录不存在时它不报错**，只嵌进去 0 个文件：编译成功、页面全 404。
//!    这一条由 [`build.rs`](../../../../build.rs) 在编译前拦掉。
//!
//! 路由顺序的前提（P2 踩过一次）：salvo 是**先匹配先赢**，不做最长前缀优先。
//! 所以这条兜底只能挂在所有 `/api/*` 节点之后，见 [`api::router`]。

use rust_embed::Embed;
use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use salvo::http::{HeaderValue, ResBody, StatusCode};
use salvo::prelude::*;

/// 内嵌的前端目录 = 仓库根的 `frontend/dist`。
///
/// 这里写成 `$CARGO_MANIFEST_DIR/...`（要开 rust-embed 的 `interpolate-folder-path` 特性，
/// 由它在**编译期**展开成绝对路径），而不是直接写 `../../frontend/dist`。差别只在 debug 构建：
/// debug 是运行时读磁盘上的 dist，而那个 `../..` 是相对于**进程当前的工作目录**，不是相对源码目录 ——
/// 于是"从仓库根 `cargo run`"会因为 CWD 不同而读错目录，页面全 404 且没有任何报错指向原因。
/// 展开成绝对路径后，debug 从哪个目录启动都一致。
///
/// 改这里必须同步改 `build.rs` 里的 `DIST_REL`（两处注释互相指着对方）。
#[derive(Embed)]
#[folder = "$CARGO_MANIFEST_DIR/../../frontend/dist"]
struct Asset;

/// 缓存策略：Vite 产出的 `assets/index-<内容hash>.js` 文件名里带 hash，内容变了名字就变，
/// 可以放心钉一年；反过来 `index.html` 必须每次回头问服务器，
/// 否则升级后浏览器还拿着旧的 index.html 去引用已经被删掉的旧 hash 文件，页面直接白屏。
fn cache_control(path: &str) -> &'static str {
    if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

/// `mime-guess` 猜出来的类型补上 charset。
/// 只给 `text/*` 补：界面是中文，编码猜错就是满屏乱码；`image/svg+xml`、字体这些有自己的规则，不动。
fn content_type(guessed: &str) -> String {
    if guessed.starts_with("text/") && !guessed.contains("charset") {
        format!("{guessed}; charset=utf-8")
    } else {
        guessed.to_string()
    }
}

/// 看起来就是"要一个文件"的请求（带扩展名或在 assets/ 下）。
/// 这类请求未命中要回 404，不能回 index.html ——
/// 否则浏览器会把一段 HTML 当 JS 执行，控制台里是一句莫名其妙的语法错误，
/// 真正的原因（文件不存在 / dist 是旧的）被埋掉。
fn looks_like_file(path: &str) -> bool {
    path.starts_with("assets/") || path.rsplit('/').next().is_some_and(|seg| seg.contains('.'))
}

/// 内嵌资源总数，启动日志里打一条，用来确认"这个二进制里确实有前端"。
/// 注意 debug 构建是按磁盘上的 dist 数的，不是二进制里的。
pub fn asset_count() -> usize {
    Asset::iter().count()
}

/// `[u8; 32]` 没有 `LowerHex` 实现（Rust 不给数组泛型 impl），所以自己拼 64 位十六进制。
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[handler]
pub async fn spa(req: &Request, res: &mut Response) {
    let raw = req.uri().path().trim_start_matches('/');

    // 请求里带 .. 一律不当文件用。release 分支其实不可能命中（内嵌表是精确匹配的字典），
    // 但 debug 分支是 rust-embed 在运行时读磁盘，那里靠它自己那道 canonicalize 检查；
    // 与其依赖库的防御，不如在这层就写明白，省得以后换库时防线跟着消失。
    let wants_file = looks_like_file(raw);
    let (asset_path, file) = if raw.contains("..") {
        return not_found(res, raw, wants_file);
    } else if let Some(f) = Asset::get(raw) {
        (raw, f)
    } else if wants_file {
        return not_found(res, raw, true);
    } else {
        // 没命中又不是文件：交给 index.html，让前端自己处理路由 / 深链接（?build=…）
        match Asset::get("index.html") {
            Some(f) => ("index.html", f),
            None => return not_embedded(res, raw),
        }
    };

    // ETag 用文件内容的 sha256（rust-embed 编译期就算好了，不额外读盘），
    // 于是"页面没变"就是一条 304，不用重传 490 KB 的 JS。
    let etag = format!("\"{}\"", hex_lower(&file.metadata.sha256_hash()));
    if req.headers().get(IF_NONE_MATCH).map(|v| v.as_bytes()) == Some(etag.as_bytes()) {
        res.status_code(StatusCode::NOT_MODIFIED);
        res.headers_mut().insert(ETAG, HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"\"")));
        res.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static(cache_control(asset_path)));
        return;
    }

    res.status_code(StatusCode::OK);
    res.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_str(&content_type(file.metadata.mimetype())).unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    res.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static(cache_control(asset_path)));
    res.headers_mut().insert(ETAG, HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"\"")));
    res.headers_mut().insert("X-Content-Type-Options", HeaderValue::from_static("nosniff"));
    // 内嵌出来的字节是 &'static [u8]，别为了塞进 Bytes 再拷一份 490 KB
    let bytes = match file.data {
        std::borrow::Cow::Borrowed(b) => bytes::Bytes::from_static(b),
        std::borrow::Cow::Owned(v) => bytes::Bytes::from(v),
    };
    res.body(ResBody::Once(bytes));
}

fn not_found(res: &mut Response, path: &str, is_file: bool) {
    let hint = if is_file {
        "这个文件确实没有（前端 build 之后的 dist 里不存在）"
    } else {
        "没有这个页面"
    };
    res.status_code(StatusCode::NOT_FOUND);
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    res.body(ResBody::Once(bytes::Bytes::from(format!("404 未找到：/{path}\n{hint}\n"))));
}

/// 兜底的兜底：连 index.html 都取不到。正常不会走到（build.rs 已经把过关），
/// 但 debug 构建是运行时读磁盘，手工把 dist 删掉就会到这里 —— 给一句人话，别回空白页。
fn not_embedded(res: &mut Response, path: &str) {
    res.status_code(StatusCode::NOT_FOUND);
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    // 中文文案不能写字节字面量（`b"…"` 只允许 ASCII），所以走 `&str → as_bytes()`
    const HINT: &str = "前端没有内嵌进来。\n\
         这个二进制编译时 frontend/dist 不存在，或者（debug 构建）磁盘上的 dist 被删了。\n\
         补法：cd frontend && npm ci && npm run build，然后重新编译后端。\n";
    res.body(ResBody::Once(bytes::Bytes::from_static(HINT.as_bytes())));
    tracing::warn!(path = %path, "内嵌前端里没有 index.html，静态请求无法响应");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashed_assets_are_cached_forever_index_is_not() {
        assert!(cache_control("assets/index-CElZHsh6.js").contains("immutable"));
        assert!(cache_control("index.html").contains("no-cache"));
        assert!(cache_control("favicon.svg").contains("no-cache"));
    }

    #[test]
    fn text_types_get_charset_binary_does_not() {
        assert_eq!(content_type("text/html"), "text/html; charset=utf-8");
        assert_eq!(content_type("text/css"), "text/css; charset=utf-8");
        assert_eq!(content_type("image/svg+xml"), "image/svg+xml");
        assert_eq!(content_type("application/wasm"), "application/wasm");
        // 已经带 charset 的不要再补一个
        assert_eq!(content_type("text/plain; charset=utf-8"), "text/plain; charset=utf-8");
    }

    #[test]
    fn file_looking_paths_must_not_fall_back_to_index_html() {
        assert!(looks_like_file("assets/x.js"));
        assert!(looks_like_file("favicon.svg"));
        assert!(!looks_like_file(""));
        assert!(!looks_like_file("builds"));
        assert!(!looks_like_file("some/dir/page"));
    }

    /// 这条是 P4 的真正验收点：release 编译期嵌进来的东西必须能在二进制里查到。
    /// debug 构建走的是磁盘，所以断言写成"能查到"，两种模式都必须成立。
    #[test]
    fn entry_html_and_bundle_are_available() {
        let index = Asset::get("index.html").expect("index.html 没内嵌进来（先跑 npm run build）");
        let html = String::from_utf8_lossy(&index.data);
        assert!(html.contains("<div id=\"root\""), "index.html 里没有找到挂载点");
        assert!(Asset::iter().any(|p| p.starts_with("assets/") && p.ends_with(".js")), "没有 JS bundle");
    }
}
