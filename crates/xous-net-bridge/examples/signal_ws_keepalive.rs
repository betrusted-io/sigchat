use std::time::Duration;

use tungstenite::Message;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use xous_net_bridge::{signal_production_roots, ws_connect};

fn main() -> std::io::Result<()> {
    let (mut ws, resp) =
        ws_connect("chat.signal.org", 443, "/v1/websocket/provisioning/", signal_production_roots())?;
    println!("handshake: {}", resp.status());

    ws.get_mut().get_ref().set_read_timeout(Some(Duration::from_secs(5))).ok();

    match ws.read() {
        Ok(Message::Ping(_)) => println!("got: server ping"),
        Ok(Message::Pong(_)) => println!("got: server pong"),
        Ok(Message::Binary(b)) => println!("got: binary frame ({} bytes)", b.len()),
        Ok(Message::Text(t)) => println!("got: text frame ({} chars)", t.chars().count()),
        Ok(Message::Close(_)) => println!("got: server close"),
        Ok(Message::Frame(_)) => println!("got: raw frame"),
        Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
            println!("idle: server didn't push within 5s (expected for unauth)");
        }
        Err(e) => println!("read error: {e}"),
    }

    let _ = ws.close(Some(CloseFrame { code: CloseCode::Normal, reason: "stage 3 smoke test done".into() }));
    println!("closed");
    Ok(())
}
