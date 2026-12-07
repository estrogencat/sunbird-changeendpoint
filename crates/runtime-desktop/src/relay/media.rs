//! Images from hosts that refuse Phoenix's `Referer: https://discord.com/`,
//! fetched by the relay without it. Phoenix sets that header inside its media
//! fetch, so only the URL can be changed on its side.

use std::{
   io::{self, Write},
   net::TcpStream,
};

use phoenix_runtime::fetch::Request;

pub const PREFIX: &str = "/m/";

/// Fluxer answers 401 to Discord's referer.
const HOSTS: [&str; 1] = ["fluxerusercontent.com"];

/// `url` through the relay, when its host needs it.
pub fn route(url: &str) -> Option<String> {
   let rest = url.strip_prefix("https://")?;
   let host = rest.split(['/', '?']).next()?;
   if !HOSTS.contains(&host) {
      return None;
   }
   let relay = super::gateway()?;
   let base = relay.strip_prefix("ws://")?.strip_suffix("/g")?;
   Some(format!("http://{base}{PREFIX}{rest}"))
}

/// Answers Phoenix with the image at `https://<target>`.
pub fn serve(stream: &mut TcpStream, target: &str) -> io::Result<()> {
   let host = target.split(['/', '?']).next().unwrap_or_default();
   if !HOSTS.contains(&host) {
      return answer(stream, 403, "text/plain", b"");
   }
   let response = crate::fetch::send(&Request {
      url: format!("https://{target}"),
      method: "GET".to_owned(),
      headers: vec![("User-Agent".to_owned(), super::FALLBACK_AGENT.to_owned())],
      body: None,
      follow_redirects: true,
   });
   match response {
      Ok(response) => {
         let kind = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map_or("application/octet-stream", |(_, value)| value.as_str());
         let status = u16::try_from(response.status).unwrap_or(502);
         answer(stream, status, kind, &response.body)
      },
      Err(err) => {
         log::warn!("relay: image from {host}: {err}");
         answer(stream, 502, "text/plain", b"")
      },
   }
}

fn answer(stream: &mut TcpStream, status: u16, kind: &str, body: &[u8]) -> io::Result<()> {
   let kind = kind.replace(['\r', '\n'], "");
   write!(
      stream,
      "HTTP/1.1 {status} Relayed\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
      body.len()
   )?;
   stream.write_all(body)?;
   stream.flush()
}
