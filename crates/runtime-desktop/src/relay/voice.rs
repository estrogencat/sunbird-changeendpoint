//! The relay's side of voice on Spacebar and Fluxer servers
//! ([`phoenix_spacebar::voice`]): Phoenix's voice websocket comes in here, and
//! the server's goes out.

use std::{
   io::{self, BufReader},
   net::TcpStream,
   sync::Arc,
   thread,
};

use phoenix_spacebar::{
   fluxer,
   voice::{self, Call, Sockets, livekit::{self, Leg, Way}},
};

use super::{Writer, upstream::Socket, wire, wire::Message};

/// The voice address Phoenix gets for `endpoint` when voice goes through the
/// relay at `relay`.
pub fn bridged(relay: &str, endpoint: &str) -> Option<String> {
   let base = relay.strip_suffix("/g")?;
   if endpoint.starts_with(base) {
      return None;
   }
   voice::host_of(endpoint).map(|host| format!("{base}/r/{host}"))
}

struct Pair {
   phoenix: Writer,
   server: Option<Arc<Socket>>,
   /// How the server wants its messages.
   frame: fn(Vec<u8>) -> Message,
}

impl Sockets for Pair {
   fn to_phoenix(&self, text: Vec<u8>) {
      let _ = wire::write_message(&self.phoenix, &Message::Text(text));
   }

   fn close_phoenix(&self, code: u16, reason: &str) {
      wire::close(&self.phoenix, code, reason.as_bytes());
   }

   fn to_server(&self, text: Vec<u8>) {
      if let Some(server) = &self.server
         && let Err(err) = server.send(&(self.frame)(text))
      {
         log::warn!("voice: send to server: {err}");
      }
   }

   fn close_server(&self) {
      if let Some(server) = &self.server {
         server.shutdown(1000, b"");
      }
   }
}

/// Runs one voice connection for the server at `host`, after Phoenix's
/// websocket upgrade.
pub fn bridge(
   reader: &mut BufReader<TcpStream>,
   phoenix: &Writer,
   host: &str,
   headers: &[(String, String)],
) -> io::Result<()> {
   let Some(host) = voice::host_of(host) else {
      wire::close(phoenix, 4000, b"bad voice address");
      return Ok(());
   };
   log::info!("voice: connecting to {host}");
   let server = match Socket::connect(&voice::voice_url(host), headers) {
      Ok(socket) => Arc::new(socket),
      Err(err) => {
         wire::close(phoenix, 4015, b"voice server unreachable");
         return Err(err);
      },
   };
   let call = Call::start(host, Box::new(Pair {
      phoenix: phoenix.clone(),
      server: Some(server.clone()),
      frame: Message::Text,
   }))?;
   thread::Builder::new().name("sunbird-voice-server".to_owned()).spawn({
      let call = call.clone();
      move || from_server(&call, &server)
   })?;
   while !call.ended() {
      match wire::read_message(reader, phoenix) {
         Ok(Message::Text(bytes)) => call.phoenix_sent(&bytes),
         Ok(Message::Binary(_)) => {},
         Ok(Message::Close(code, _)) => call.phoenix_left(&format!("Phoenix closed {code}")),
         Err(_) => call.phoenix_left("Phoenix went away"),
      }
   }
   Ok(())
}

fn from_server(call: &Call, server: &Socket) {
   loop {
      match server.receive() {
         Ok(Message::Text(bytes)) => call.server_sent(&bytes),
         Ok(Message::Binary(_)) => {},
         Ok(Message::Close(code, _)) => {
            log::info!("voice: server closed {code}");
            call.server_left("voice server closed");
            return;
         },
         Err(err) => {
            log::info!("voice: server connection ended: {err}");
            call.server_left("voice server lost");
            return;
         },
      }
   }
}

/// Runs one voice connection of a Fluxer account, after Phoenix's websocket
/// upgrade. `key` is what its gateway named the call.
pub fn livekit(reader: &mut BufReader<TcpStream>, phoenix: &Writer, key: &str) -> io::Result<()> {
   // Phoenix adds a slash and its own version
   let key = key.split(['/', '?']).next().unwrap_or(key);
   let server = match livekit::way(key) {
      Some(Way::Call(address)) => {
         let agent = [("user-agent".to_owned(), fluxer::agent())];
         match Socket::connect(&address, &agent) {
            Ok(socket) => Some(Arc::new(socket)),
            Err(err) => {
               wire::close(phoenix, 4015, b"voice server unreachable");
               return Err(err);
            },
         }
      },
      Some(Way::Screen) => None,
      None => {
         wire::close(phoenix, 4006, b"this call is over");
         return Ok(());
      },
   };
   let leg = Leg::start(key, Box::new(Pair {
      phoenix: phoenix.clone(),
      server: server.clone(),
      frame: Message::Binary,
   }))?;
   if let Some(server) = server {
      let leg = leg.clone();
      thread::Builder::new().name("sunbird-voice-server".to_owned()).spawn(move || loop {
         match server.receive() {
            Ok(Message::Binary(bytes)) => leg.server_sent(&bytes),
            Ok(Message::Text(_)) => {},
            Ok(Message::Close(code, _)) => return leg.server_left(&format!("the voice server closed {code}")),
            Err(err) => return leg.server_left(&format!("the voice server is gone: {err}")),
         }
      })?;
   }
   while !leg.ended() {
      match wire::read_message(reader, phoenix) {
         Ok(Message::Text(bytes)) => leg.phoenix_sent(&bytes),
         Ok(Message::Binary(_)) => {},
         Ok(Message::Close(code, _)) => leg.phoenix_left(&format!("Phoenix closed {code}")),
         Err(_) => leg.phoenix_left("Phoenix went away"),
      }
   }
   Ok(())
}

#[cfg(test)]
mod tests {
   use phoenix_spacebar::voice::voice_url;

   use super::bridged;

   #[test]
   fn bridges_voice_endpoints() {
      let relay = "ws://127.0.0.1:5000/g";
      assert_eq!(
         bridged(relay, "wss://voice.example.org:443").as_deref(),
         Some("ws://127.0.0.1:5000/r/voice.example.org")
      );
      assert_eq!(
         bridged(relay, "voice.example.org:8443").as_deref(),
         Some("ws://127.0.0.1:5000/r/voice.example.org:8443")
      );
      assert_eq!(bridged(relay, "ws://127.0.0.1:5000/r/voice.example.org"), None);
      assert_eq!(bridged(relay, "wss://bad host"), None);
      assert_eq!(voice_url("192.168.0.4:3004"), "ws://192.168.0.4:3004/?v=9");
      assert_eq!(voice_url("voice.example.org"), "wss://voice.example.org/?v=9");
      assert_eq!(voice_url("8.8.8.8:443"), "wss://8.8.8.8:443/?v=9");
   }
}
