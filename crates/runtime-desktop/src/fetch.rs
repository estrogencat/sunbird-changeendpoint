//! `send` for the platform's HTTP stack, with the OS's TLS certificates
//! instead of a bundled TLS library. `WinHTTP` follows the system proxy,
//! libcurl (the system's own on macOS) the `*_proxy` environment variables.

#[cfg(unix)] pub mod curl;
#[cfg(windows)] mod winhttp;

use phoenix_runtime::fetch::{
   FetchError,
   Request,
   Response,
};

/// Gets the next piece of an answer's body, with the answer so far, which has
/// none. `false` ends the request.
pub type Each<'a> = &'a mut dyn FnMut(&Response, &[u8]) -> bool;

pub fn send(request: &Request) -> Result<Response, FetchError> {
   run(request, None)
}

/// [`send`] for a body too long to hold, which `each` gets as it comes. The
/// answer returned has none.
#[cfg(any(windows, target_os = "linux"))]
pub fn stream(request: &Request, each: Each<'_>) -> Result<Response, FetchError> {
   run(request, Some(each))
}

fn run(request: &Request, each: Option<Each<'_>>) -> Result<Response, FetchError> {
   // A line break would smuggle extra headers in. The value is never echoed,
   // it may be a token.
   if let Some((name, _)) = request.headers.iter().find(|(name, value)| {
      [name, value]
         .iter()
         .any(|part| part.contains(['\r', '\n', '\0']))
   }) {
      return Err(FetchError::Platform {
         url:     request.url.clone(),
         message: format!("header {name} has a line break or NUL"),
      });
   }
   #[cfg(unix)]
   return curl::run(request, each);
   #[cfg(windows)]
   return winhttp::run(request, each);
}
