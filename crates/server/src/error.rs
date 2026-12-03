use serde::Serialize;
use serde_json::{json, Value};

/// 统一 API 错误。
///
/// 为什么不用 salvo 的 StatusError 直接往外抛：前端需要**稳定**的 `code` 字段来区分
/// "参数错了 / 官方源 404 / 索引还没建" 这几种情况，而 HTTP 状态码不够用（404 既可能是
/// 路由不存在，也可能是官方目录里查不到这个机型）。所以每个错误固定一个 machine-readable code。
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{message}")]
    BadRequest { code: Code, message: String, detail: Option<Value> },

    #[error("{message}")]
    NotFound { code: Code, message: String, detail: Option<Value> },

    #[error("{message}")]
    Conflict { code: Code, message: String, detail: Option<Value> },

    /// 上游（官方下载站 / 构建机）出错
    #[error("{message}")]
    Upstream { code: Code, message: String, detail: Option<Value> },

    #[error("{message}")]
    Internal { message: String, detail: Option<Value> },
}

/// 稳定的错误码，前端按它分支，不要按 message 文案分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    InvalidRequest,
    /// 请求里的 version/target/subtarget/profile 组合不存在
    UnknownCoordinate,
    /// 上游目录/文件 404
    UpstreamNotFound,
    /// 上游连不上/超时/DNS/证书
    UpstreamUnreachable,
    /// 官方返回内容解析不了（结构变了）
    UpstreamParse,
    RecipeNotFound,
    RecipeNameConflict,
    /// 构建 id 不存在（P2：查日志 / 下载产物时最常见的一种 404）
    BuildNotFound,
    /// 有构建正在跑，此时不接受改设置（见 `api/settings.rs`：改设置会让它行为不可预期）
    BuildRunning,
    NotIndexed,
    Internal,
}

impl Code {
    pub fn as_str(&self) -> &'static str {
        match self {
            Code::InvalidRequest => "invalid_request",
            Code::UnknownCoordinate => "unknown_coordinate",
            Code::UpstreamNotFound => "upstream_not_found",
            Code::UpstreamUnreachable => "upstream_unreachable",
            Code::UpstreamParse => "upstream_parse_error",
            Code::RecipeNotFound => "recipe_not_found",
            Code::BuildNotFound => "build_not_found",
            Code::RecipeNameConflict => "recipe_name_conflict",
            Code::BuildRunning => "build_running",
            Code::NotIndexed => "not_indexed",
            Code::Internal => "internal_error",
        }
    }
}

impl ApiError {
    pub fn bad(msg: impl Into<String>) -> Self {
        ApiError::BadRequest { code: Code::InvalidRequest, message: msg.into(), detail: None }
    }
    pub fn bad_with(code: Code, msg: impl Into<String>, detail: Value) -> Self {
        ApiError::BadRequest { code, message: msg.into(), detail: Some(detail) }
    }
    pub fn not_found(code: Code, msg: impl Into<String>) -> Self {
        ApiError::NotFound { code, message: msg.into(), detail: None }
    }
    pub fn conflict(code: Code, msg: impl Into<String>, detail: Option<Value>) -> Self {
        ApiError::Conflict { code, message: msg.into(), detail }
    }
    pub fn upstream(code: Code, msg: impl Into<String>, detail: Option<Value>) -> Self {
        ApiError::Upstream { code, message: msg.into(), detail }
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        ApiError::Internal { message: msg.into(), detail: None }
    }

    pub fn code(&self) -> &'static str {
        match self {
            ApiError::BadRequest { code, .. }
            | ApiError::NotFound { code, .. }
            | ApiError::Conflict { code, .. }
            | ApiError::Upstream { code, .. } => code.as_str(),
            ApiError::Internal { .. } => Code::Internal.as_str(),
        }
    }

    pub fn message(&self) -> &str {
        match self {
            ApiError::BadRequest { message, .. }
            | ApiError::NotFound { message, .. }
            | ApiError::Conflict { message, .. }
            | ApiError::Upstream { message, .. }
            | ApiError::Internal { message, .. } => message,
        }
    }

    pub fn status(&self) -> salvo::http::StatusCode {
        use salvo::http::StatusCode as S;
        match self {
            ApiError::BadRequest { .. } => S::BAD_REQUEST,
            ApiError::NotFound { .. } => S::NOT_FOUND,
            ApiError::Conflict { .. } => S::CONFLICT,
            ApiError::Upstream { .. } => S::BAD_GATEWAY,
            ApiError::Internal { .. } => S::INTERNAL_SERVER_ERROR,
        }
    }

    /// 统一错误体：`{error:{code,message,detail}}`
    pub fn to_json(&self) -> Value {
        json!({
            "error": {
                "code": self.code(),
                "message": self.message(),
                "detail": self.detail_ref().cloned().unwrap_or(Value::Null),
            }
        })
    }

    fn detail_ref(&self) -> Option<&Value> {
        match self {
            ApiError::BadRequest { detail, .. }
            | ApiError::NotFound { detail, .. }
            | ApiError::Conflict { detail, .. }
            | ApiError::Upstream { detail, .. } => detail.as_ref(),
            ApiError::Internal { .. } => None,
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// 把rusqlite 错误转成 500，并把原始信息写进 tracing（不给前端泄漏 SQL 细节）
impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!(error = %e, "SQLite 操作失败");
        ApiError::internal("数据库操作失败")
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!(error = %e, "本地文件操作失败");
        ApiError::internal("本地文件操作失败")
    }
}

/// 给 detail 用的可序列化小工具
pub fn detail_kv<I, K, V>(pairs: I) -> Value
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Serialize,
{
    let mut m = serde_json::Map::new();
    for (k, v) in pairs {
        m.insert(k.into(), json!(v));
    }
    Value::Object(m)
}
