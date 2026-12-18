//! Optional certificate-authenticated read transports. Never supply authority.
use super::transport;
use crate::*;
use serde::Deserialize;
use serde_json::value::RawValue;

use tungstenite::{Message, client::client_with_config, protocol::WebSocketConfig};
use ureq::http::Uri;
use xrplite::ingest::{MAX_RESPONSE_BYTES, compare_body_network};

// Resolve exactly once and use only the selected public address for HTTPS.
// Certificate and SNI checks continue to use the original hostname.
#[derive(Debug)]
struct Pinned(SocketAddr);
impl ureq::unversioned::resolver::Resolver for Pinned {
    fn resolve(
        &self,
        _: &Uri,
        _: &ureq::config::Config,
        _: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let mut addresses = self.empty();
        addresses.push(self.0);
        Ok(addresses)
    }
}
pub fn endpoint(url: &str) -> Result<Uri> {
    let uri: Uri = url.parse()?;
    require(
        url.len() <= 512
            && matches!(uri.scheme_str(), Some("https" | "wss"))
            && uri.host().is_some()
            && !url.contains(['@', '?', '#'])
            && uri.path() == "/",
        "expected https://host:port/ or wss://host:port/",
    )?;
    Ok(uri)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response<'a> {
    api_version: Option<u32>,
    id: u32,
    status: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    result: &'a RawValue,
    #[serde(rename = "warnings")]
    _warnings: Option<serde::de::IgnoredAny>,
    #[serde(rename = "warning")]
    _warning: Option<serde::de::IgnoredAny>,
}
#[cfg(test)]
pub(super) fn normalize(b: &[u8], seq: u32) -> Result<Vec<u8>> {
    normalize_response(b, seq, false)
}
fn normalize_response(b: &[u8], seq: u32, accelerated: bool) -> Result<Vec<u8>> {
    let r: Response = serde_json::from_slice(b)?;
    require(
        !accelerated || r._warning.is_none(),
        "provider load warning",
    )?;
    require(
        r.api_version.is_none_or(|v| v == 2)
            && r.id == seq
            && r.status == "success"
            && r.kind == "response",
        "wrong WS reply",
    )?;
    // Preserve duplicate keys for rejection by the strict HTTP decoder.
    let inner = r
        .result
        .get()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or("expected object")?;
    Ok(format!(r#"{{"result":{{"status":"success",{inner}}}}}"#).into_bytes())
}
pub(super) type Socket =
    tungstenite::WebSocket<rustls::StreamOwned<rustls::ClientConnection, peer::Timed>>;
pub(super) fn connect(uri: &Uri) -> Result<Socket> {
    let host = uri.host().ok_or("no host")?;
    let addr = peer::resolve(host, uri.port_u16().unwrap_or(443))?
        .into_iter()
        .next()
        .ok_or("no public address")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder_with_provider(
        rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let conn = rustls::ClientConnection::new(cfg.into(), host.to_owned().try_into()?)?;
    let tls = rustls::StreamOwned::new(
        conn,
        peer::Timed(tcp, Instant::now() + Duration::from_secs(20)),
    );
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_RESPONSE_BYTES))
        .max_frame_size(Some(MAX_RESPONSE_BYTES));
    let (socket, _) = client_with_config(uri.to_string(), tls, Some(config))
        .map_err(|_| "websocket handshake")?;
    Ok(socket)
}
fn ws(uri: &Uri, seq: u32) -> Result<Vec<u8>> {
    let mut socket = connect(uri)?;
    exchange(&mut socket, seq, false)
}
pub(super) fn exchange(socket: &mut Socket, seq: u32, accelerated: bool) -> Result<Vec<u8>> {
    socket.get_mut().sock.1 = Instant::now() + Duration::from_secs(20);
    socket.send(Message::text(format!(r#"{{"command":"ledger","id":{seq},"ledger_index":{seq},"transactions":true,"expand":true,"binary":true,"api_version":2}}"#)))?;
    for _ in 0..8 {
        match socket.read()? {
            Message::Text(t) => return normalize_response(t.as_bytes(), seq, accelerated),
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => return Err("unexpected WS frame".into()),
        }
    }
    Err("no WS reply".into())
}
pub fn https(uri: &Uri) -> Result<ureq::Agent> {
    require(uri.scheme_str() == Some("https"), "expected HTTPS")?;
    let addr = peer::resolve(uri.host().ok_or("no host")?, uri.port_u16().unwrap_or(443))?
        .into_iter()
        .next()
        .ok_or("no public address")?;
    Ok(ureq::Agent::with_parts(
        transport::agent().config().clone(),
        ureq::unversioned::transport::DefaultConnector::default(),
        Pinned(addr),
    ))
}
pub fn fetch(url: &str, seq: u32, network: Option<u32>) -> Result<acquire::Ledger> {
    let uri = endpoint(url)?;
    let raw = if uri.scheme_str() == Some("https") {
        let agent = https(&uri)?;
        transport::fetch(&agent, &uri, seq).map_err(|e| format!("HTTPS {e:?}"))?
    } else {
        ws(&uri, seq)?
    };
    let b =
        compare_body_network(&raw, seq, network).map_err(|e| format!("ledger comparison {e:?}"))?;
    Ok(acquire::Ledger {
        header: b.header,
        rows: b.rows,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use xrplite::ingest::compare_body;
    #[test]
    fn envelope() {
        let line = include_str!("../../../tests/fixtures/chain.jsonl")
            .lines()
            .next()
            .unwrap();
        let ws = line.replacen(
            r#"{"result":{"status":"success","#,
            r#"{"id":101,"api_version":2,"type":"response","status":"success","result":{"#,
            1,
        );
        let warning = ws.replacen('{', r#"{"warning":"load","#, 1);
        assert!(normalize_response(warning.as_bytes(), 101, true).is_err());
        assert!(normalize_response(warning.as_bytes(), 101, false).is_ok());
        let b = normalize(ws.as_bytes(), 101).unwrap();
        assert!(compare_body(&b, 101).is_ok());
        assert!(normalize(ws.as_bytes(), 102).is_err());
        assert!(
            normalize(
                ws.replace(r#""api_version":2"#, r#""api_version":1"#)
                    .as_bytes(),
                101
            )
            .is_err()
        );
        assert!(
            compare_body(
                &normalize(
                    line.replacen('{', r#"{"id":101,"type":"response","status":"success","#, 1)
                        .as_bytes(),
                    101
                )
                .unwrap(),
                101
            )
            .is_err()
        );
    }
}
