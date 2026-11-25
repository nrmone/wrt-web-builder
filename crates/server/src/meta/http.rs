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

const USER_AGENT: &str = "immortalwrt-web-builder/0.1 (+self-hosted imagebuilder UI)";

/// 官方下载站访问器：固定 UA、超时、重试，错误统一成 [`FetchError`]。
#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::Client,
    pub base: String,
}

impl Http {
    pub fn new(base: &str) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            // 包索引最大约 3.5 MB，给足但别无限等
            .timeout(Duration::from_secs(120))
            .build()
            .expect("reqwest client 构造失败");
        Self { client, base: base.trim_end_matches('/').to_string() }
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

    pub async fn text(&self, path: &str) -> Result<String, FetchError> {
        let url = self.url(path);
        let resp = self.get_checked(&url).await?;
        resp.text().await.map_err(|e| FetchError::Parse { url, reason: e.to_string() })
    }

    pub async fn bytes(&self, path: &str) -> Result<Bytes, FetchError> {
        let url = self.url(path);
        let resp = self.get_checked(&url).await?;
        resp.bytes().await.map_err(|e| FetchError::Parse { url, reason: e.to_string() })
    }

    pub async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, FetchError> {
        let url = self.url(path);
        let resp = self.get_checked(&url).await?;
        let body = resp.bytes().await.map_err(|e| FetchError::Parse { url: url.clone(), reason: e.to_string() })?;
        serde_json::from_slice(&body).map_err(|e| FetchError::Parse { url, reason: e.to_string() })
    }

    /// 探一个文件在不在（给"先试 Packages.manifest，404 再试 index.json"用）
    pub async fn head_len(&self, path: &str) -> Option<u64> {
        let url = self.url(path);
        match self.client.head(&url).send().await {
            Ok(r) if r.status().is_success() => r.headers().get("content-length").and_then(|v| v.to_str().ok())?.parse().ok(),
            _ => None,
        }
    }

    /// 探存在性（不区分原因，只回答"能不能拿到"）
    pub async fn exists(&self, path: &str) -> bool {
        let url = self.url(path);
        matches!(self.client.head(&url).send().await, Ok(r) if r.status().is_success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_join_never_double_slash() {
        let h = Http::new("https://example.invalid/base/");
        assert_eq!(h.url("releases/"), "https://example.invalid/base/releases/");
        assert_eq!(h.url("/releases/"), "https://example.invalid/base/releases/");
        assert_eq!(h.base, "https://example.invalid/base");
    }
}
