#[cfg(not(unix))]
use anyhow::bail;
use anyhow::Result;
use async_deflate_zip::CompressionLevel;
use clap::builder::PossibleValue;
use clap::ValueEnum;
use serde::Deserialize;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::utils::is_ipv6_available;

use super::{
    DEFAULT_DIGEST_AUTH_TIMEOUT, DEFAULT_RESUMABLE_UPLOAD_MIN_SIZE, DEFAULT_TOKEN_EXPIRATION,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum BindAddr {
    IpAddr(IpAddr),
    #[cfg(unix)]
    SocketPath(String),
}

impl BindAddr {
    pub(super) fn parse_addrs(addrs: &[&str]) -> Result<Vec<Self>> {
        let mut bind_addrs = vec![];
        #[cfg(not(unix))]
        let mut invalid_addrs = vec![];
        for addr in addrs {
            match addr.parse::<IpAddr>() {
                Ok(v) => {
                    bind_addrs.push(BindAddr::IpAddr(v));
                }
                Err(_) => {
                    #[cfg(unix)]
                    bind_addrs.push(BindAddr::SocketPath(addr.to_string()));
                    #[cfg(not(unix))]
                    invalid_addrs.push(*addr);
                }
            }
        }
        #[cfg(not(unix))]
        if !invalid_addrs.is_empty() {
            bail!("Invalid bind address `{}`", invalid_addrs.join(","));
        }
        Ok(bind_addrs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Compress {
    None,
    #[default]
    Low,
    Medium,
    High,
}

impl ValueEnum for Compress {
    fn value_variants<'a>() -> &'a [Self] {
        &[Self::None, Self::Low, Self::Medium, Self::High]
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(match self {
            Compress::None => PossibleValue::new("none"),
            Compress::Low => PossibleValue::new("low"),
            Compress::Medium => PossibleValue::new("medium"),
            Compress::High => PossibleValue::new("high"),
        })
    }
}

impl Compress {
    pub fn to_compression(self) -> CompressionLevel {
        match self {
            Compress::None => CompressionLevel::none(),
            Compress::Low => CompressionLevel::fast(),
            Compress::Medium => CompressionLevel::default(),
            Compress::High => CompressionLevel::best(),
        }
    }
}

pub(super) fn default_token_expiration() -> Duration {
    DEFAULT_TOKEN_EXPIRATION
}

pub(super) fn default_digest_auth_timeout() -> Duration {
    DEFAULT_DIGEST_AUTH_TIMEOUT
}

pub(super) fn default_resumable_upload_min_size() -> u64 {
    DEFAULT_RESUMABLE_UPLOAD_MIN_SIZE
}

pub(super) fn default_serve_path() -> PathBuf {
    PathBuf::from(".")
}

pub(super) fn default_addrs() -> Vec<BindAddr> {
    let addrs = if is_ipv6_available() {
        ["0.0.0.0", "::"].as_slice()
    } else {
        ["0.0.0.0"].as_slice()
    };
    BindAddr::parse_addrs(addrs).unwrap()
}

pub(super) fn default_port() -> u16 {
    5000
}
