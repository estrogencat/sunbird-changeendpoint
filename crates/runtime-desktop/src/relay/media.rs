//! Images from hosts that refuse Phoenix's `Referer: https://discord.com/`,
//! fetched by the relay without it. Phoenix sets that header inside its media
//! fetch, so only the URL can be changed on its side.
//!
//! Also images of Spacebar servers, which send the original whatever size is
//! asked for. Phoenix keeps every frame unpacked, so one server icon can take
//! hundreds of megabytes. The relay makes them as small as they were wanted.

use std::{
   io::{self, BufReader, Read, Write},
   net::TcpStream,
};

use phoenix_runtime::fetch::Request;

use super::shrink;

pub const PREFIX: &str = "/m/";
/// Where Phoenix puts files that Fluxer wants in parts.
pub const UPLOADS: &str = "/u/";

/// The relay's own `http://` address.
pub(super) fn base() -> Option<String> {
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
pub(super) fn refuses(host: &str) -> bool {
   // Links to it come up on other servers too.
   host == "fluxerusercontent.com" || phoenix_spacebar::fluxer::has_media(host)
}

/// Whether the image at `rest`, an address without its scheme, comes as the
/// original when a smaller one is asked for.
fn oversized(rest: &str) -> bool {
   let host = rest.split(['/', '?']).next().unwrap_or_default();
   shrink::Wanted::of(rest).is_some()
      && !phoenix_spacebar::fluxer::has_media(host)
      && phoenix_spacebar::media::serves_media(host)
}

/// `url` through the relay, when its host needs it.
pub fn route(url: &str) -> Option<String> {
   let rest = url.strip_prefix("https://")?;
   let host = rest.split(['/', '?']).next()?;
   if !refuses(host) && !oversized(rest) {
      return None;
   }
   Some(format!("{}{PREFIX}{rest}", base()?))
}

/// Answers Phoenix with the image at `https://<target>`, which it asked for
/// with `sent`.
pub fn serve(stream: &mut TcpStream, target: &str, sent: Vec<(String, String)>) -> io::Result<()> {
   let host = target.split(['/', '?']).next().unwrap_or_default();
   let wanted = oversized(target).then(|| shrink::Wanted::of(target)).flatten();
   if !refuses(host) && wanted.is_none() {
      return answer(stream, 403, "text/plain", b"");
   }
   let headers = if wanted.is_some() {
      // Spacebar can tie a link to who asked for it.
      sent
   } else {
      vec![("User-Agent".to_owned(), phoenix_spacebar::fluxer::agent())]
   };
   let response = crate::fetch::send(&Request {
      url: format!("https://{target}"),
      method: "GET".to_owned(),
      headers,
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
         let smaller = wanted.filter(|_| status == 200).and_then(|wanted| wanted.shrink(&response.body));
         if let Some((kind, body)) = smaller {
            return answer(stream, status, kind, &body);
         }
         answer(stream, status, kind, &response.body)
      },
      Err(err) => {
         log::warn!("relay: image from {host}: {err}");
         answer(stream, 502, "text/plain", b"")
      },
   }
}

pub(super) fn answer(stream: &mut TcpStream, status: u16, kind: &str, body: &[u8]) -> io::Result<()> {
   let kind = kind.replace(['\r', '\n'], "");
   write!(
      stream,
      "HTTP/1.1 {status} Relayed\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
      body.len()
   )?;
   stream.write_all(body)?;
   stream.flush()
}
