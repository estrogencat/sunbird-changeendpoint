//! Images from hosts that refuse Phoenix's `Referer: https://discord.com/`,
//! fetched by the relay without it. Phoenix sets that header inside its media
//! fetch, so only the URL can be changed on its side.

use std::{
   io::{self, BufReader, Read, Write},
   net::TcpStream,
};

use phoenix_runtime::fetch::Request;

pub const PREFIX: &str = "/m/";
/// Where Phoenix puts files that Fluxer wants in parts.
pub const UPLOADS: &str = "/u/";

/// The relay's own `http://` address.
fn base() -> Option<String> {
   let relay = super::gateway()?;
   Some(format!("http://{}", relay.strip_prefix("ws://")?.strip_suffix("/g")?))
}

pub fn uploads() -> Option<String> {
   Some(format!("{}{}", base()?, UPLOADS.trim_end_matches('/')))
}

/// Takes in the file `name` and sends it on.
pub fn upload(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>, name: &str, length: usize) -> io::Result<()> {
   let status = phoenix_spacebar::fluxer::upload(name, length, |wanted| {
      let mut part = vec![0; wanted];
      reader.read_exact(&mut part).ok().map(|()| part)
   });
   answer(stream, status, "text/plain", b"")
}

/// Whether `host` refuses Discord's referer, like Fluxer's do with a 401.
fn refuses(host: &str) -> bool {
   // Links to it come up on other servers too.
   host == "fluxerusercontent.com" || phoenix_spacebar::fluxer::has_media(host)
}

/// `url` through the relay, when its host needs it.
pub fn route(url: &str) -> Option<String> {
   let rest = url.strip_prefix("https://")?;
   let host = rest.split(['/', '?']).next()?;
   if !refuses(host) {
      return None;
   }
   Some(format!("{}{PREFIX}{rest}", base()?))
}

/// Answers Phoenix with the image at `https://<target>`.
pub fn serve(stream: &mut TcpStream, target: &str) -> io::Result<()> {
   let host = target.split(['/', '?']).next().unwrap_or_default();
   if !refuses(host) {
      return answer(stream, 403, "text/plain", b"");
   }
   let response = crate::fetch::send(&Request {
      url: format!("https://{target}"),
      method: "GET".to_owned(),
      headers: vec![("User-Agent".to_owned(), phoenix_spacebar::fluxer::agent())],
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
