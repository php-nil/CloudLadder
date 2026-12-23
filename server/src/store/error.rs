//! Store 业务错误分类。
//!
//! Store 方法仍返回 `anyhow::Result`，但业务语义错误以 `StoreError` 作为根因类型
//! （`anyhow::Error::downcast_ref::<StoreError>()`），HTTP 层按变体映射状态码，
//! 不再依赖中文错误文案的子串匹配。

use std::fmt;

#[derive(Debug)]
pub enum StoreError {
    /// 目标不存在（HTTP 404）。
    NotFound(String),
    /// 重名/唯一约束冲突（HTTP 409）。
    Conflict(String),
    /// 参数或业务规则校验失败（HTTP 400）。
    Invalid(String),
    /// 存储层内部错误（HTTP 500）。
    Internal(String),
}

impl StoreError {
    pub fn not_found(msg: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self::NotFound(msg.into()))
    }

    pub fn conflict(msg: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self::Conflict(msg.into()))
    }

    pub fn invalid(msg: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self::Invalid(msg.into()))
    }

    pub fn internal(msg: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self::Internal(msg.into()))
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg)
            | Self::Conflict(msg)
            | Self::Invalid(msg)
            | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for StoreError {}
