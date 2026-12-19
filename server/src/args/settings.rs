use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Deserializer};
use std::time::Duration;

use crate::auth::{AccessControl, AuthHandle};
use crate::http_logger::HttpLogger;

use super::{Args, BindAddr};

pub(super) fn apply_setting(args: &mut Args, setting: &str) -> Result<()> {
    let setting = setting.trim();
    let (key, value) = setting
        .split_once('=')
        .ok_or_else(|| anyhow!("Invalid --set `{setting}`, expected key=value"))?;
    let key = key.trim();
    let value = value.trim();
    if key.is_empty() || value.is_empty() {
        bail!("Invalid --set `{setting}`, expected key=value");
    }
    match key {
        "token-expiration" => args.set.token_expiration = parse_duration(value)?,
        "digest-auth-timeout" => args.set.digest_auth_timeout = parse_duration(value)?,
        "resumable-upload-min-size" => args.set.resumable_upload_min_size = parse_size(value)?,
        _ => bail!("Unknown setting `{key}`. Run `cld-server --set help` to list available settings"),
    }
    Ok(())
}

fn parse_duration(value: &str) -> Result<Duration> {
    let value = value.trim();
    if value.is_empty() {
        bail!("Invalid duration, expected e.g. 3d, 8h, 5m30s");
    }
    let bytes = value.as_bytes();
    let mut i = 0;
    let mut total = Duration::ZERO;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if start == i {
            bail!("Invalid duration `{value}`, expected e.g. 3d, 8h, 5m30s");
        }
        let num: u64 = value[start..i]
            .parse()
            .with_context(|| format!("Invalid duration `{value}`"))?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = value[unit_start..i].to_ascii_lowercase();
        let component = match unit.as_str() {
            "ms" => Duration::from_millis(num),
            "s" => Duration::from_secs(num),
            "m" => Duration::from_secs(
                num.checked_mul(60)
                    .ok_or_else(|| anyhow!("Invalid duration `{value}`, value is too large"))?,
            ),
            "h" => Duration::from_secs(
                num.checked_mul(60 * 60)
                    .ok_or_else(|| anyhow!("Invalid duration `{value}`, value is too large"))?,
            ),
            "d" => Duration::from_secs(
                num.checked_mul(60 * 60 * 24)
                    .ok_or_else(|| anyhow!("Invalid duration `{value}`, value is too large"))?,
            ),
            "" => bail!("Invalid duration `{value}`, missing unit (expected ms, s, m, h, d)"),
            _ => {
                bail!("Invalid duration `{value}`, unknown unit `{unit}` (expected ms, s, m, h, d)")
            }
        };
        total = total
            .checked_add(component)
            .ok_or_else(|| anyhow!("Invalid duration `{value}`, value is too large"))?;
    }
    if total.is_zero() {
        bail!("Invalid duration `{value}`, duration must be greater than zero");
    }
    Ok(total)
}

fn parse_size(value: &str) -> Result<u64> {
    let value = value.trim();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        bail!("Invalid size `{value}`, expected e.g. 4m, 20m, 1g");
    }
    let num: u64 = value[..i]
        .parse()
        .with_context(|| format!("Invalid size `{value}`"))?;
    let unit = value[i..].to_ascii_lowercase();
    let factor = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => bail!("Invalid size `{value}`, unknown unit `{unit}` (expected b, k, m, g, t)"),
    };
    num.checked_mul(factor)
        .ok_or_else(|| anyhow!("Invalid size `{value}`, value is too large"))
}

pub(super) fn deserialize_duration<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: Deserializer<'de>,
{
    let value: String = Deserialize::deserialize(deserializer)?;
    parse_duration(&value).map_err(serde::de::Error::custom)
}

pub(super) fn deserialize_size<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    struct SizeVisitor;

    impl serde::de::Visitor<'_> for SizeVisitor {
        type Value = u64;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a size string (e.g. 4m) or byte count")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            parse_size(value).map_err(serde::de::Error::custom)
        }

        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(value)
        }

        fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            if value < 0 {
                Err(serde::de::Error::custom("size must not be negative"))
            } else {
                Ok(value as u64)
            }
        }
    }

    deserializer.deserialize_any(SizeVisitor)
}

pub(super) fn deserialize_bind_addrs<'de, D>(deserializer: D) -> Result<Vec<BindAddr>, D::Error>
where
    D: Deserializer<'de>,
{
    struct StringOrVec;

    impl<'de> serde::de::Visitor<'de> for StringOrVec {
        type Value = Vec<BindAddr>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("string or list of strings")
        }

        fn visit_str<E>(self, s: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            BindAddr::parse_addrs(&[s]).map_err(serde::de::Error::custom)
        }

        fn visit_seq<S>(self, seq: S) -> Result<Self::Value, S::Error>
        where
            S: serde::de::SeqAccess<'de>,
        {
            let addrs: Vec<&'de str> =
                Deserialize::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))?;
            BindAddr::parse_addrs(&addrs).map_err(serde::de::Error::custom)
        }
    }

    deserializer.deserialize_any(StringOrVec)
}

pub(super) fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct StringOrVec;

    impl<'de> serde::de::Visitor<'de> for StringOrVec {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("string or list of strings")
        }

        fn visit_str<E>(self, s: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(vec![s.to_owned()])
        }

        fn visit_seq<S>(self, seq: S) -> Result<Self::Value, S::Error>
        where
            S: serde::de::SeqAccess<'de>,
        {
            Deserialize::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))
        }
    }

    deserializer.deserialize_any(StringOrVec)
}

pub(super) fn deserialize_access_control<'de, D>(deserializer: D) -> Result<AuthHandle, D::Error>
where
    D: Deserializer<'de>,
{
    let rules: Vec<&str> = Vec::deserialize(deserializer)?;
    AccessControl::new(&rules)
        .map(AuthHandle::new)
        .map_err(serde::de::Error::custom)
}

pub(super) fn deserialize_log_http<'de, D>(deserializer: D) -> Result<HttpLogger, D::Error>
where
    D: Deserializer<'de>,
{
    let value: String = Deserialize::deserialize(deserializer)?;
    value.parse().map_err(serde::de::Error::custom)
}
