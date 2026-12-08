use std::time::Duration;

use bytes::Bytes;
use thiserror::Error;

use crate::error::{ApiError, Code};

/// 上游抓取错误。区分 404 / 非 2xx / 连不上 / 解析不了，因为这四种现象在页面上
/// 需要的处置完全不同（404=名字或路径变了；连不上=网络/镜像站挂了；解析不了=官方结构改了）。
#[derive(Debug, Error)]
pub enum FetchError {
    #[error("官方站没有这个文件：{url}")]
    NotFound { url: String },

    #[error("官方站返回 HTTP {status}：{url}")]
    HttpStatus { url: String, status: u16 },

    #[error("无法访问官方站（{url}）：{reason}")]
    Unreachable { url: String, reason: String },

    #[error("内容读不出来（{url}）：{reason}")]
    Parse { url: String, reason: String },
}

impl From<FetchError> for ApiError {
    fn from(e: FetchError) -> Self {
        let url = match &e {
            FetchError::NotFound { url }
            | FetchError::HttpStatus { url, .. }
            | FetchError::Unreachable { url, .. }
            | FetchError::Parse { url, .. } => url.clone(),
        };
        let detail = serde_json::json!({ "url": url });
        match &e {
            FetchError::NotFound { .. } => ApiError::upstream(Code::UpstreamNotFound, e.to_string(), Some(detail)),
            FetchError::HttpStatus { .. } => ApiError::upstream(Code::UpstreamNotFound, e.to_string(), Some(detail)),
            FetchError::Unreachable { .. } => {
                ApiError::upstream(Code::UpstreamUnreachable, e.to_string(), Some(detail))
            }
            FetchError::Parse { .. } => ApiError::upstream(Code::UpstreamParse, e.to_string(), Some(detail)),
        }
    }
}

const USER_AGENT: &str = "wrt-web-builder/0.1 (+self-hosted imagebuilder UI; 同时访问 ImmortalWrt 与 OpenWrt 官方站)";

/// 官方下载站访问器：固定 UA、超时、重试，错误统一成 [`FetchError`]。
///
/// `base` 是**每个源一个**，`client` 是全局共享的：
/// 以前 [`Http::new`] 每次调用都重新 build 一个 Client（连接池、TLS 配置、UA、超时全部重来），
/// 而一次刷新要抓几百 KB～3.5 MB 的包索引 —— 不共享就等于每次抓取都重新握手一遍。
/// 现在按源现造一个 `Http` 只是复制一个字符串，成本可以忽略。
#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::Client,
    pub base: String,
}

impl Http {
    /// 共享的底层 Client（只建一次）。
    fn shared_client() -> &'static reqwest::Client {
        static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(Duration::from_secs(15))
                // 包索引最大约 3.5 MB，给足但别无限等
                .timeout(Duration::from_secs(120))
                .build()
                .expect("reqwest client 构造失败")
        })
    }

    /// 给某个基址造一个访问器（底层 Client 共享）。这是现在的入口。
    pub fn for_base(base: impl AsRef<str>) -> Self {
        Self {
            client: Self::shared_client().clone(),
            base: base.as_ref().trim_end_matches('/').to_string(),
        }
    }

    /// 兼容写法：等价于 [`Http::for_base`]。
    pub fn new(base: &str) -> Self {
        Self::for_base(base)
    }

    /// path 不带前导斜杠，例如 `releases/24.10.7/targets/`
    pub fn url(&self, path: &str) -> String {
        let p = path.trim_start_matches('/');
        format!("{}/{}", self.base, p)
    }

    async fn get_once(&self, url: &str) -> Result<reqwest::Response, FetchError> {
        self.client
            .get(url)
            .send()
            .await
            .map_err(|e| FetchError::Unreachable { url: url.to_string(), reason: e.to_string() })
    }

    /// GET 后检查状态码；404 → NotFound，其它非 2xx → HttpStatus。
    async fn get_checked(&self, url: &str) -> Result<reqwest::Response, FetchError> {
        // 只对"连不上"重试一次：官方站抖动很常见，但 404 重试没有意义
        let mut last_err: Option<FetchError> = None;
        for attempt in 0..2u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(600 * attempt as u64)).await;
            }
            match self.get_once(url).await {
                Ok(resp) => {
                    let status = resp.status();
                    if status == reqwest::StatusCode::NOT_FOUND {
                        return Err(FetchError::NotFound { url: url.to_string() });
                    }
                    if !status.is_success() {
                        return Err(FetchError::HttpStatus { url: url.to_string(), status: status.as_u16() });
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    tracing::warn!(url, attempt, error = %e, "抓取失败，准备重试");
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| FetchError::Unreachable { url: url.to_string(), reason: "未知错误".into() }))
    }

    /// 读响应体，读坏了重试一次。
    ///
    /// 为什么单独重试：`get_checked` 只管"连不上/状态码不对"，而真机实测会撞到
    /// **连接建立、状态码 200、但响应体读到一半断掉**（`error decoding response body`，
    /// 官方站走代理时出现过）。这种错重试一次基本就好；不重试的话，一次构建里
    /// 抓 sha256sums 抖一下就整条失败，用户看到的是一条跟配置无关的错误。
    async fn read_with_retry<T, F, Fut>(&self, path: &str, read: F) -> Result<T, FetchError>
    where
        F: Fn(reqwest::Response) -> Fut,
        Fut: std::future::Future<Output = Result<T, reqwest::Error>>,
    {
        let url = self.url(path);
        let mut last: Option<FetchError> = None;
        for attempt in 0..2u32 {
            let resp = match self.get_checked(&url).await {
                Ok(r) => r,
                Err(e) => {
                    last = Some(e);
                    continue;
                }
            };
            match read(resp).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    tracing::warn!(url, attempt, error = %e, "响应体读取失败，准备重试");
                    last = Some(FetchError::Parse { url: url.clone(), reason: e.to_string() });
                }
            }
        }
        Err(last.expect("至少尝试过一次，必有错误"))
    }

    pub async fn text(&self, path: &str) -> Result<String, FetchError> {
        self.read_with_retry(path, |r| async move { r.text().await }).await
    }

    pub async fn bytes(&self, path: &str) -> Result<Bytes, FetchError> {
        self.read_with_retry(path, |r| async move { r.bytes().await }).await
    }

    pub async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, FetchError> {
        let url = self.url(path);
        let resp = self.get_checked(&url).await?;
        let body = resp.bytes().await.map_err(|e| FetchError::Parse { url: url.clone(), reason: e.to_string() })?;
        serde_json::from_slice(&body).map_err(|e| FetchError::Parse { url, reason: e.to_string() })
    }

    /// 探一个文件在不在（给"先试 Packages.manifest，404 再试 index.json"用）
    pub async fn head_len(&self, path: &str) -> Option<u64> {
        let (len, _) = self.head_meta(path).await;
        len
    }

    /// HEAD 同时拿 `Content-Length` 与 `Last-Modified`。
    /// 后者对官方下载站（静态目录）就是那份文件的**构建时间**，用来判断
    /// target 索引与 arch 索引是不是同一次构建出来的（见 [`crate::build::index_fresh`]）。
    pub async fn head_meta(&self, path: &str) -> (Option<u64>, Option<chrono::DateTime<chrono::Utc>>) {
        let url = self.url(path);
        let resp = match self.client.head(&url).send().await {
            Ok(r) if r.status().is_success() => r,
            _ => return (None, None),
        };
        let len = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let mtime = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_http_date);
        (len, mtime)
    }

    /// 探一个索引文件的 `Last-Modified`（拿不到返回 None，镜像站不给这个头时就只能跳过）。
    pub async fn head_modified(&self, path: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        self.head_meta(path).await.1
    }

    /// 探存在性（不区分原因，只回答"能不能拿到"）
    pub async fn exists(&self, path: &str) -> bool {
        let url = self.url(path);
        matches!(self.client.head(&url).send().await, Ok(r) if r.status().is_success())
    }

    /// jsDelivr 版本解析：HEAD 一个路径，返回（状态码，`x-jsd-version`，`x-jsd-version-type`）。
    ///
    /// 给 [`crate::i18n`] 判「这个版本号可不可信」用：`x-jsd-version-type: version` 才可信，
    /// `branch` 表示 `@latest` 的解析结果被 CDN 边缘缓存过、拿到的不是真实 tag。
    /// 外层 Err = 连不上；状态码非 2xx 也原样返回，由调用方决定怎么处置。
    pub async fn head_jsd_version(&self, path: &str) -> Result<(u16, Option<String>, Option<String>), FetchError> {
        let url = self.url(path);
        let resp = self
            .client
            .head(&url)
            .send()
            .await
            .map_err(|e| FetchError::Unreachable { url: url.clone(), reason: e.to_string() })?;
        let status = resp.status().as_u16();
        let headers = resp.headers();
        let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(|s| s.to_string());
        Ok((status, get("x-jsd-version"), get("x-jsd-version-type")))
    }
}

/// HTTP 日期（RFC 7231 IMF-fixdate）→ `DateTime<Utc>`。
/// 先试 `rfc2822`（nginx 默认就是这种），再兜几种少前导零 / 时区写法。
/// 解析不了就返回 None —— 宁可跳过这项判断，也不要拿一个猜的日期去警告用户。
pub fn parse_http_date(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::{DateTime, Utc};
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc2822(s) {
        return Some(d.with_timezone(&Utc));
    }
    for fmt in ["%a, %d %b %Y %H:%M:%S %Z", "%a, %d %b %Y %H:%M:%S GMT", "%A, %d-%b-%Y %H:%M:%S %Z"] {
        if let Ok(d) = DateTime::parse_from_str(s, fmt) {
            return Some(d.with_timezone(&Utc));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_dates_parse_the_headers_servers_actually_send() {
        // nginx（downloads.immortalwrt.org 实测原样）
        let a = parse_http_date("Tue, 17 Nov 2026 14:36:39 GMT").expect("nginx 日期解析不了");
        assert_eq!(a.format("%Y-%m-%d").to_string(), "2026-11-17");
        // 没有前导零 + 数字时区
        let b = parse_http_date("Mon, 26 Oct 2026 17:11:39 +0800").expect("带时区的日期解析不了");
        assert_eq!(b.format("%Y-%m-%d").to_string(), "2026-10-26");
        // 认不出的写法只能返回 None，不能猜
        assert!(parse_http_date("昨天").is_none());
    }

    #[test]
    fn url_join_never_double_slash() {
        let h = Http::new("https://example.invalid/base/");
        assert_eq!(h.url("releases/"), "https://example.invalid/base/releases/");
        assert_eq!(h.url("/releases/"), "https://example.invalid/base/releases/");
        assert_eq!(h.base, "https://example.invalid/base");
    }

    /// 第 1 次连接只回半截 body（ Content-Length 说 20 字节、实际发 5 字节就断），
    /// 第 2 次回完整。真机撞到过这种抖（官方站走代理），不重试就会把整条构建判失败。
    #[tokio::test]
    async fn truncated_body_is_retried() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let hits = Arc::new(AtomicUsize::new(0));
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let counter = hits.clone();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let n = counter.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\nabc");
                } else {
                    let body = "完整的校验清单内容";
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(body.as_bytes());
                }
                let _ = s.flush();
            }
        });

        let h = Http::new(&format!("http://{addr}"));
        let got = h.text("releases/24.10.7/sha256sums").await.expect("半截 body 应该重试而不是报错");
        assert_eq!(got, "完整的校验清单内容");
        assert_eq!(hits.load(Ordering::SeqCst), 2, "第一次读坏、第二次读好");
    }
}
