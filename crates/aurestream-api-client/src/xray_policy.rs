use reqwest::header::{ETAG, IF_NONE_MATCH};
use serde::Deserialize;
use serde_json::Value;

use crate::error::ApiError;

// The Worker accepts policy JSON up to 16 KiB. Leave room for the response
// wrapper while bounding both success and error bodies from the network.
const MAX_POLICY_RESPONSE_BYTES: usize = 32 * 1024;

/// Result of a conditional GET /config/xray request.
#[derive(Debug, Clone, PartialEq)]
pub enum XrayPolicyFetch {
    Updated {
        version: u64,
        policy: Value,
        etag: String,
    },
    /// The caller may keep its cached policy and validator.
    NotModified,
}

#[derive(Deserialize)]
struct PolicyDocument {
    version: u64,
    policy: Value,
}

#[derive(Deserialize)]
struct ErrorBody {
    error: Option<String>,
    retry_after: Option<u32>,
}

async fn read_capped_body(mut response: reqwest::Response) -> Result<Vec<u8>, ApiError> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_POLICY_RESPONSE_BYTES as u64)
    {
        return Err(ApiError::from_code("xray_policy_body_too_large", 0, None));
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ApiError::from_code("request_failed", 0, None))?
    {
        if chunk.len() > MAX_POLICY_RESPONSE_BYTES - body.len() {
            return Err(ApiError::from_code("xray_policy_body_too_large", 0, None));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(crate) async fn fetch_xray_policy(
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
    etag: Option<&str>,
) -> Result<XrayPolicyFetch, ApiError> {
    let url = format!("{base}/config/xray");
    let mut request = http.get(&url).bearer_auth(access_token);
    if let Some(etag) = etag {
        request = request.header(IF_NONE_MATCH, etag);
    }
    let response = request
        .send()
        .await
        .map_err(|_| ApiError::from_code("request_failed", 0, None))?;

    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        let returned_tag = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok());
        if !returned_tag.is_some_and(|tag| {
            etag.is_some_and(|sent| sent.split(',').any(|candidate| candidate.trim() == tag))
        }) {
            return Err(ApiError::from_code("request_failed", 0, None));
        }
        return Ok(XrayPolicyFetch::NotModified);
    }

    let status = response.status();
    // The Worker supplies a strong validator of this exact form for every 200.
    let etag = response
        .headers()
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let raw = read_capped_body(response).await?;
    if !status.is_success() {
        let error = serde_json::from_slice::<ErrorBody>(&raw).ok();
        return Err(ApiError::from_code(
            error
                .as_ref()
                .and_then(|body| body.error.as_deref())
                .unwrap_or("request_failed"),
            status.as_u16(),
            error.as_ref().and_then(|body| body.retry_after),
        ));
    }

    let document: PolicyDocument =
        serde_json::from_slice(&raw).map_err(|_| ApiError::from_code("request_failed", 0, None))?;
    let expected_tag = format!("\"xray-policy-{}\"", document.version);
    if etag.as_deref() != Some(expected_tag.as_str()) {
        return Err(ApiError::from_code("request_failed", 0, None));
    }
    Ok(XrayPolicyFetch::Updated {
        version: document.version,
        policy: document.policy,
        etag: expected_tag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn test_server(response: String) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/api", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                assert!(read > 0, "request ended before headers");
                request.extend_from_slice(&buffer[..read]);
                assert!(request.len() < 8192, "request headers too large");
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (base, handle)
    }

    #[tokio::test]
    async fn fetches_versioned_policy_with_bearer_auth_and_etag() {
        let body = r#"{"version":7,"policy":{"schemaVersion":1,"modes":{}}}"#;
        let (base, server) = test_server(format!(
            "HTTP/1.1 200 OK\r\nETag: \"xray-policy-7\"\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let result = fetch_xray_policy(
            &reqwest::Client::new(),
            &base,
            "secret",
            Some("\"xray-policy-6\""),
        )
        .await
        .unwrap();
        assert_eq!(
            result,
            XrayPolicyFetch::Updated {
                version: 7,
                policy: serde_json::json!({"schemaVersion": 1, "modes": {}}),
                etag: "\"xray-policy-7\"".to_owned(),
            }
        );
        let request = server.join().unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /api/config/xray http/1.1\r\n"));
        assert!(request.contains("authorization: bearer secret\r\n"));
        assert!(request.contains("if-none-match: \"xray-policy-6\"\r\n"));
    }

    #[tokio::test]
    async fn handles_304_without_parsing_a_body() {
        let (base, server) = test_server(
            "HTTP/1.1 304 Not Modified\r\nETag: \"xray-policy-7\"\r\nContent-Length: 0\r\n\r\n"
                .to_owned(),
        );
        let result = fetch_xray_policy(
            &reqwest::Client::new(),
            &base,
            "secret",
            Some("\"xray-policy-7\""),
        )
        .await
        .unwrap();
        assert_eq!(result, XrayPolicyFetch::NotModified);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn rejects_304_without_matching_validator() {
        let (base, server) = test_server(
            "HTTP/1.1 304 Not Modified\r\nETag: \"xray-policy-8\"\r\nContent-Length: 0\r\n\r\n"
                .to_owned(),
        );
        let error = fetch_xray_policy(
            &reqwest::Client::new(),
            &base,
            "secret",
            Some("\"xray-policy-7\""),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "request_failed");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_chunked_body() {
        let large_chunk = "a".repeat(MAX_POLICY_RESPONSE_BYTES + 1);
        let (base, server) = test_server(format!(
            "HTTP/1.1 200 OK\r\nETag: \"xray-policy-7\"\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{large_chunk}\r\n0\r\n\r\n",
            large_chunk.len()
        ));
        let error = fetch_xray_policy(&reqwest::Client::new(), &base, "secret", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "xray_policy_body_too_large");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn keeps_worker_errors_and_rejects_mismatched_etags() {
        let body = r#"{"error":"unauthorized"}"#;
        let (base, server) = test_server(format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let error = fetch_xray_policy(&reqwest::Client::new(), &base, "invalid", None)
            .await
            .unwrap_err();
        assert_eq!(error, ApiError::from_code("unauthorized", 401, None));
        server.join().unwrap();

        let body = r#"{"version":8,"policy":{"schemaVersion":1,"modes":{}}}"#;
        let (base, server) = test_server(format!(
            "HTTP/1.1 200 OK\r\nETag: \"xray-policy-7\"\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let error = fetch_xray_policy(&reqwest::Client::new(), &base, "secret", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "request_failed");
        server.join().unwrap();
    }
}
