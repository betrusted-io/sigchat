use std::io;

use rustls::RootCertStore;
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::client::Response;
use tungstenite::protocol::WebSocket;

use crate::tls::{RustlsStream, tls_connect};

pub fn ws_connect(
    host: &str,
    port: u16,
    path: &str,
    roots: RootCertStore,
) -> io::Result<(WebSocket<RustlsStream>, Response)> {
    let url = format!("wss://{host}:{port}{path}");
    let request = url.into_client_request().map_err(io::Error::other)?;

    let stream = tls_connect(host, port, roots, &[b"http/1.1"])?;

    let (ws, resp) = tungstenite::client(request, stream).map_err(|e| io::Error::other(e.to_string()))?;
    Ok((ws, resp))
}
