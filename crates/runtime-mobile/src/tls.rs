//! TLS connections through Java's `SSLSocket`, so they follow the system's
//! certificates and VPN like every other request.

use std::{
   io::{
      self,
      ErrorKind,
   },
   sync::Arc,
   time::Duration,
};

use jni_sys::{
   JNI_TRUE,
   jint,
   jvalue,
};
use phoenix_spacebar::notify::Stream;

use crate::{
   java::{
      self,
      Kept,
      framed,
      get,
      get_static,
      int,
      make,
      run,
   },
   jvm::{
      Class,
      STRING,
      class,
      jni,
      new_bytes,
      read_bytes,
      signature,
   },
};

const SOCKET: Class = class!(java::net::Socket);
const SOCKET_ADDRESS: Class = class!(java::net::SocketAddress);
const INET_SOCKET_ADDRESS: Class = class!(java::net::InetSocketAddress);
const SOCKET_FACTORY: Class = class!(javax::net::SocketFactory);
const SSL_SOCKET_FACTORY: Class = class!(javax::net::ssl::SSLSocketFactory);
const SSL_PARAMETERS: Class = class!(javax::net::ssl::SSLParameters);
const INPUT_STREAM: Class = class!(java::io::InputStream);
const OUTPUT_STREAM: Class = class!(java::io::OutputStream);

/// How long the connection and each step of its handshake may take.
const CONNECT_MS: jint = 15_000;

/// An open connection, which any thread may [`Tls::close`].
#[derive(Clone)]
pub struct Tls(Arc<Parts>);

struct Parts {
   socket: Kept,
   input:  Kept,
   output: Kept,
}

fn failed(err: String) -> io::Error {
   if err.contains("SocketTimeoutException") {
      ErrorKind::TimedOut.into()
   } else {
      io::Error::other(err)
   }
}

impl Tls {
   pub fn connect(host: &str, port: u16) -> io::Result<Self> {
      framed(|env| {
         // SAFETY: `env` is this thread's in a local frame, and each call gets
         // the arguments its signature names.
         unsafe {
            let name = java::string(env, host)?;
            let port = jint::from(port);
            let address = make(env, INET_SOCKET_ADDRESS, signature!((STRING, int) -> void), &[
               jvalue { l: name },
               jvalue { i: port },
            ])?;
            let plain = make(env, SOCKET, signature!(() -> void), &[])?;
            run(env, plain, c"connect", signature!((SOCKET_ADDRESS, int) -> void), &[
               jvalue { l: address },
               jvalue { i: CONNECT_MS },
            ])?;
            let secured = (|| {
               let factory = get_static(
                  env,
                  SSL_SOCKET_FACTORY,
                  c"getDefault",
                  signature!(() -> SOCKET_FACTORY),
                  &[],
               )?;
               let socket = get(
                  env,
                  factory,
                  c"createSocket",
                  signature!((SOCKET, STRING, int, boolean) -> SOCKET),
                  &[
                     jvalue { l: plain },
                     jvalue { l: name },
                     jvalue { i: port },
                     jvalue { z: JNI_TRUE },
                  ],
               )?;
               // A bare SSLSocket takes a certificate for any host otherwise.
               let parameters =
                  get(env, socket, c"getSSLParameters", signature!(() -> SSL_PARAMETERS), &[])?;
               let https = java::string(env, "HTTPS")?;
               run(
                  env,
                  parameters,
                  c"setEndpointIdentificationAlgorithm",
                  signature!((STRING) -> void),
                  &[jvalue { l: https }],
               )?;
               run(env, socket, c"setSSLParameters", signature!((SSL_PARAMETERS) -> void), &[
                  jvalue { l: parameters },
               ])?;
               run(env, socket, c"setSoTimeout", signature!((int) -> void), &[jvalue {
                  i: CONNECT_MS,
               }])?;
               run(env, socket, c"startHandshake", signature!(() -> void), &[])?;
               let input = get(env, socket, c"getInputStream", signature!(() -> INPUT_STREAM), &[])?;
               let output =
                  get(env, socket, c"getOutputStream", signature!(() -> OUTPUT_STREAM), &[])?;
               Ok(Parts {
                  socket: Kept::new(env, socket)?,
                  input:  Kept::new(env, input)?,
                  output: Kept::new(env, output)?,
               })
            })();
            if secured.is_err() {
               let _ = run(env, plain, c"close", signature!(() -> void), &[]);
            }
            secured
         }
      })
      .map(|parts| Self(Arc::new(parts)))
      .map_err(failed)
   }

   /// Ends the connection, and any read that waits on it.
   pub fn close(&self) {
      let parts = &self.0;
      let _ = framed(|env| {
         // SAFETY: the socket is a live global reference.
         unsafe { run(env, parts.socket.object(), c"close", signature!(() -> void), &[]) }
      });
   }
}

impl Drop for Parts {
   fn drop(&mut self) {
      let socket = &self.socket;
      let _ = framed(|env| {
         // SAFETY: the socket is a live global reference.
         unsafe { run(env, socket.object(), c"close", signature!(() -> void), &[]) }
      });
   }
}

impl Stream for Tls {
   fn read(&mut self, into: &mut [u8], wait: Duration) -> io::Result<usize> {
      let parts = &self.0;
      // 0 would wait forever.
      let wait = jint::try_from(wait.as_millis()).unwrap_or(jint::MAX).max(1);
      let most = jint::try_from(into.len()).unwrap_or(jint::MAX);
      let read = framed(|env| {
         // SAFETY: the socket and its stream are live global references, and
         // the array holds as many bytes as the stream may write.
         unsafe {
            run(env, parts.socket.object(), c"setSoTimeout", signature!((int) -> void), &[jvalue {
               i: wait,
            }])?;
            let array = jni!(env, NewByteArray, most);
            if array.is_null() {
               return Err("no byte array".to_owned());
            }
            let len = int(env, parts.input.object(), c"read", signature!(([byte]) -> int), &[jvalue {
               l: array,
            }])?;
            Ok(read_bytes(env, array, Some(len.max(0))))
         }
      })
      .map_err(failed)?;
      into[..read.len()].copy_from_slice(&read);
      Ok(read.len())
   }

   fn write(&mut self, all: &[u8]) -> io::Result<()> {
      let parts = &self.0;
      framed(|env| {
         // SAFETY: the stream is a live global reference.
         unsafe {
            let (array, _) = new_bytes(env, all).ok_or("no byte array")?;
            run(env, parts.output.object(), c"write", signature!(([byte]) -> void), &[jvalue {
               l: array,
            }])?;
            run(env, parts.output.object(), c"flush", signature!(() -> void), &[])
         }
      })
      .map_err(failed)
   }
}
