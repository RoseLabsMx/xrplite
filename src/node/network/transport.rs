//! Bounded HTTPS transport for public fallback requests.
use std::time::Duration;
use ureq::{Agent, http::Uri};
use xrplite::ingest::{FetchError, MAX_RESPONSE_BYTES};

pub(super) fn agent() -> Agent {
    Agent::config_builder()
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .max_idle_connections(1)
        .max_response_header_size(32 * 1024)
        .timeout_global(Some(Duration::from_secs(20)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_resolve(Some(Duration::from_secs(5)))
        .build()
        .new_agent()
}
fn classify(error: ureq::Error) -> FetchError {
    match error {
        ureq::Error::Timeout(_) => FetchError::Timeout,
        ureq::Error::StatusCode(code) => FetchError::Http(code),
        ureq::Error::BodyExceedsLimit(_) | ureq::Error::LargeResponseHeader(..) => {
            FetchError::TooLarge
        }
        ureq::Error::Io(_) | ureq::Error::ConnectionFailed | ureq::Error::HostNotFound => {
            FetchError::Disconnected
        }
        _ => FetchError::Transport,
    }
}

pub(super) fn fetch(agent: &Agent, uri: &Uri, sequence: u32) -> Result<Vec<u8>, FetchError> {
    send_ledger(agent, uri, sequence, |_, _| {})
}
pub(super) fn send_ledger(
    agent: &Agent,
    uri: &Uri,
    sequence: u32,
    mut rejection: impl FnMut(u16, Option<&str>),
) -> Result<Vec<u8>, FetchError> {
    let request = format!(
        r#"{{"method":"ledger","params":[{{"api_version":2,"ledger_index":{sequence},"binary":true,"transactions":true,"expand":true}}]}}"#
    );
    let mut response = agent
        .post(uri.clone())
        .config()
        .http_status_as_error(false)
        .build()
        .header("Content-Type", "application/json")
        .header("Accept-Encoding", "identity")
        .send(request.as_bytes())
        .map_err(classify)?;
    if response.status() != 200 {
        rejection(
            response.status().as_u16(),
            response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
        );
        return Err(FetchError::Http(response.status().as_u16()));
    }
    let headers = response.headers();
    if headers
        .get_all("content-encoding")
        .iter()
        .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(FetchError::Framing);
    }
    // Require an unambiguous end of message, independent of socket closure.
    let mut lengths = headers.get_all("content-length").iter();
    let mut transfers = headers.get_all("transfer-encoding").iter();
    match (lengths.next(), transfers.next()) {
        (Some(length), None) if lengths.next().is_none() => {
            let length = length
                .to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(FetchError::Framing)?;
            if length > MAX_RESPONSE_BYTES as u64 {
                return Err(FetchError::TooLarge);
            }
        }
        (None, Some(encoding))
            if transfers.next().is_none()
                && encoding.as_bytes().eq_ignore_ascii_case(b"chunked") => {}
        _ => return Err(FetchError::Framing),
    }
    response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES as u64)
        .read_to_vec()
        .map_err(classify)
}
