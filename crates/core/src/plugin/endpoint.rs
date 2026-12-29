use super::{check_domain_allowed, template::interpolate};
use crate::util::{validate_https_or_loopback_url, validate_wss_or_loopback_url};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use url::Url;

pub(super) fn http(raw: &str, domains: &[String]) -> Result<Url> {
    authorized_url(
        validate_https_or_loopback_url(raw, "语音转写接口")?,
        domains,
    )
}

pub(super) fn websocket(raw: &str, domains: &[String]) -> Result<Url> {
    authorized_url(validate_wss_or_loopback_url(raw)?, domains)
}

fn authorized_url(url: Url, domains: &[String]) -> Result<Url> {
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        bail!("请移除接口地址中的用户凭据或片段，使用插件认证字段");
    }
    check_domain_allowed(url.host_str().unwrap_or_default(), domains)?;
    Ok(url)
}

pub(super) fn wyoming(
    host: &str,
    port: &str,
    config: &BTreeMap<String, String>,
    request_id: &str,
    domains: &[String],
) -> Result<(String, u16)> {
    let host = interpolate(host, config, request_id);
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    check_domain_allowed(host, domains)?;
    let port = interpolate(port, config, request_id)
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|&port| port != 0)
        .context("Wyoming 端口应为 1–65535")?;
    Ok((host.to_owned(), port))
}
