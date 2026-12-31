use std::time::Duration;

use aurestream_kernel::{KernelError, PreparedKernel};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, RequestBuilder};
use serde::Deserialize;
use serde_json::json;

use crate::traffic::ConnectionsResponse;

const CLASH_API_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
struct VersionResponse {
    version: String,
}

/// Percent-encodes a UTF-8 string using RFC 3986 unreserved characters only.
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push(nibble_to_upper_hex(byte >> 4));
                out.push(nibble_to_upper_hex(byte & 0x0f));
            }
        }
    }
    out
}

fn nibble_to_upper_hex(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => unreachable!(),
    }
}

/// HTTP client for sing-box's local `experimental.clash_api` controller.
///
/// Always bypasses system proxies (`no_proxy`) and authenticates with
/// `Authorization: Bearer <secret>` when a secret is configured.
pub struct ClashApiClient {
    client: Client,
}

impl ClashApiClient {
    pub fn new() -> Result<Self, KernelError> {
        let client = Client::builder()
            .no_proxy()
            .timeout(CLASH_API_TIMEOUT)
            .build()
            .map_err(|err| KernelError::io(format!("failed to build clash_api HTTP client: {err}")))?;
        Ok(Self { client })
    }

    pub async fn check_version(&self, prepared: &PreparedKernel) -> Result<String, KernelError> {
        let url = format!("{}/version", base_url(prepared));
        let req = apply_auth(self.client.get(&url), &prepared.api_secret)?;
        let resp = req
            .send()
            .await
            .map_err(|err| KernelError::not_ready(format!("clash_api GET /version failed: {err}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(KernelError::not_ready(format!(
                "clash_api GET /version returned {status}: {body}"
            )));
        }

        let parsed: VersionResponse = resp
            .json()
            .await
            .map_err(|err| KernelError::not_ready(format!("invalid /version JSON: {err}")))?;

        if parsed.version.contains("sing-box") {
            Ok(parsed.version)
        } else {
            Ok(format!("sing-box {}", parsed.version))
        }
    }

    pub async fn switch_selector(
        &self,
        prepared: &PreparedKernel,
        selector: &str,
        node_id: &str,
    ) -> Result<(), KernelError> {
        let url = format!("{}/proxies/{}", base_url(prepared), percent_encode(selector));
        let req = apply_auth(self.client.put(&url), &prepared.api_secret)?.json(&json!({
            "name": node_id,
        }));

        let resp = req
            .send()
            .await
            .map_err(|err| KernelError::io(format!("clash_api PUT /proxies failed: {err}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(KernelError::config(format!(
                "clash_api PUT /proxies/{selector} returned {status}: {body}"
            )));
        }

        Ok(())
    }

    pub async fn fetch_connections(
        &self,
        prepared: &PreparedKernel,
    ) -> Result<ConnectionsResponse, KernelError> {
        let url = format!("{}/connections", base_url(prepared));
        let req = apply_auth(self.client.get(&url), &prepared.api_secret)?;

        let resp = req
            .send()
            .await
            .map_err(|err| KernelError::io(format!("clash_api GET /connections failed: {err}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(KernelError::io(format!(
                "clash_api GET /connections returned {status}: {body}"
            )));
        }

        resp.json::<ConnectionsResponse>()
            .await
            .map_err(|err| KernelError::io(format!("invalid /connections JSON: {err}")))
    }
}

fn base_url(prepared: &PreparedKernel) -> String {
    format!("http://127.0.0.1:{}", prepared.api_port)
}

fn apply_auth(req: RequestBuilder, secret: &str) -> Result<RequestBuilder, KernelError> {
    if secret.is_empty() {
        return Ok(req);
    }
    let header_value = HeaderValue::from_str(&format!("Bearer {secret}"))
        .map_err(|err| KernelError::config(format!("invalid clash_api secret header: {err}")))?;
    Ok(req.header(AUTHORIZATION, header_value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encode_preserves_unreserved_and_encodes_utf8_and_specials() {
        assert_eq!(
            percent_encode("ABCabc0123-_.~"),
            "ABCabc0123-_.~"
        );
        assert_eq!(percent_encode("proxy group/1?a=b"), "proxy%20group%2F1%3Fa%3Db");
        assert_eq!(percent_encode("香港 01"), "%E9%A6%99%E6%B8%AF%2001");
        assert_eq!(percent_encode("100%+"), "100%25%2B");
    }
}
