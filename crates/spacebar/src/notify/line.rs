//! A websocket to a gateway over a platform's own TLS stream, RFC 6455 with
//! the gateway's `zlib-stream` compression.

use std::{
   collections::hash_map::RandomState,
   hash::{
      BuildHasher,
      Hasher,
   },
   io::{
      self,
      ErrorKind,
   },
   time::{
      Duration,
      Instant,
   },
};

use flate2::{
   Decompress,
   FlushDecompress,
   Status,
};

/// Spacebar servers refuse a connection that doesn't say what it is.
const AGENT: &str = "Sunbird";
const LIMIT: usize = 64 << 20;
const CHUNK: usize = 16 << 10;
/// How long the server may take to answer the handshake.
const GREETING: Duration = Duration::from_secs(20);
/// What each message of a `zlib-stream` ends with.
const FLUSHED: [u8; 4] = [0, 0, 0xFF, 0xFF];

const CONTINUATION: u8 = 0;
const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

/// An open TLS connection.
pub trait Stream: Send {
   /// Reads what there is, waiting at most `wait` for the first of it, which
   /// is [`ErrorKind::TimedOut`] then. 0 is the end.
   fn read(&mut self, into: &mut [u8], wait: Duration) -> io::Result<usize>;
   fn write(&mut self, all: &[u8]) -> io::Result<()>;
}

pub enum Heard {
   Text(Vec<u8>),
   /// The code and what the server wrote with it.
   Closed(u16, Vec<u8>),
   /// Nothing in the time given.
   Silence,
}

pub struct Line {
   stream:   Box<dyn Stream>,
   /// Read and not yet taken.
   waiting:  Vec<u8>,
   /// A message whose last part is still to come, with its opcode.
   partial:  Option<(u8, Vec<u8>)>,
   packed:   Vec<u8>,
   inflate:  Decompress,
}

fn random() -> u64 {
   RandomState::new().build_hasher().finish()
}

fn invalid(what: &str) -> io::Error {
   io::Error::new(ErrorKind::InvalidData, what.to_owned())
}

impl Line {
   /// Upgrades `stream` to a websocket at `host`'s `path`.
   pub fn open(stream: Box<dyn Stream>, host: &str, path: &str) -> io::Result<Self> {
      const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      // Base64 of 16 bytes, whose last letter holds only two bits.
      let mut key = (0..21)
         .map(|_| char::from(LETTERS[usize::try_from(random() % 64).unwrap_or(0)]))
         .collect::<String>();
      key.push_str("A==");
      let mut line = Self {
         stream,
         waiting: Vec::new(),
         partial: None,
         packed: Vec::new(),
         inflate: Decompress::new(true),
      };
      line.stream.write(
         format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {AGENT}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: \
             {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
         )
         .as_bytes(),
      )?;
      let until = Instant::now() + GREETING;
      let end = loop {
         if let Some(at) = line.waiting.windows(4).position(|four| four == b"\r\n\r\n") {
            break at;
         }
         if line.waiting.len() > CHUNK {
            return Err(invalid("the server's answer has no end"));
         }
         if !line.fill(until.saturating_duration_since(Instant::now()))? {
            return Err(ErrorKind::TimedOut.into());
         }
      };
      let head = line.waiting.drain(..end + 4).collect::<Vec<_>>();
      let status = head.split(|&byte| byte == b' ').nth(1).unwrap_or_default();
      if status != b"101" {
         return Err(invalid(&format!(
            "the server answered {}",
            String::from_utf8_lossy(&status[..status.len().min(3)])
         )));
      }
      Ok(line)
   }

   /// Reads more, `false` when nothing came within `wait`.
   fn fill(&mut self, wait: Duration) -> io::Result<bool> {
      if wait.is_zero() {
         return Ok(false);
      }
      let mut chunk = vec![0; CHUNK];
      match self.stream.read(&mut chunk, wait) {
         Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
         Ok(len) => {
            self.waiting.extend_from_slice(&chunk[..len]);
            Ok(true)
         },
         Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => Ok(false),
         Err(err) => Err(err),
      }
   }

   /// The next whole frame that is here already.
   fn frame(&mut self) -> io::Result<Option<(bool, u8, Vec<u8>)>> {
      let have = &self.waiting;
      let [first, second, ..] = have[..] else {
         return Ok(None);
      };
      let (len, start) = match second & 0x7F {
         126 => {
            let Some(len) = have.get(2..4) else {
               return Ok(None);
            };
            (usize::from(u16::from_be_bytes([len[0], len[1]])), 4)
         },
         127 => {
            let Some(len) = have.get(2..10).and_then(|len| <[u8; 8]>::try_from(len).ok()) else {
               return Ok(None);
            };
            (usize::try_from(u64::from_be_bytes(len)).unwrap_or(usize::MAX), 10)
         },
         len => (usize::from(len), 2),
      };
      if len > LIMIT || second & 0x80 != 0 {
         return Err(invalid("a frame no server sends"));
      }
      if have.len() < start + len {
         return Ok(None);
      }
      let body = self.waiting[start..start + len].to_vec();
      self.waiting.drain(..start + len);
      Ok(Some((first & 0x80 != 0, first & 0x0F, body)))
   }

   /// The next message, waiting at most `wait` for it.
   pub fn hear(&mut self, wait: Duration) -> io::Result<Heard> {
      let until = Instant::now() + wait;
      loop {
         while let Some((last, opcode, body)) = self.frame()? {
            match opcode {
               PING => self.send(PONG, &body)?,
               PONG => {},
               CLOSE => {
                  let code = body.get(..2).map_or(1005, |code| u16::from_be_bytes([code[0], code[1]]));
                  return Ok(Heard::Closed(code, body.get(2..).unwrap_or_default().to_vec()));
               },
               TEXT | BINARY | CONTINUATION => {
                  let (kind, mut all) = match self.partial.take() {
                     Some(begun) if opcode == CONTINUATION => begun,
                     _ => (opcode, Vec::new()),
                  };
                  all.extend_from_slice(&body);
                  if !last {
                     if all.len() > LIMIT {
                        return Err(invalid("a message too long"));
                     }
                     self.partial = Some((kind, all));
                  } else if kind == BINARY {
                     if let Some(text) = self.unpack(&all)? {
                        return Ok(Heard::Text(text));
                     }
                  } else {
                     return Ok(Heard::Text(all));
                  }
               },
               _ => return Err(invalid("an unknown frame")),
            }
         }
         if !self.fill(until.saturating_duration_since(Instant::now()))? {
            return Ok(Heard::Silence);
         }
      }
   }

   /// What a compressed message says, once it is whole.
   fn unpack(&mut self, part: &[u8]) -> io::Result<Option<Vec<u8>>> {
      self.packed.extend_from_slice(part);
      if !self.packed.ends_with(&FLUSHED) {
         return Ok(None);
      }
      let packed = std::mem::take(&mut self.packed);
      let mut out = Vec::with_capacity(packed.len() * 6);
      let begun = self.inflate.total_in();
      loop {
         let done = usize::try_from(self.inflate.total_in() - begun).unwrap_or(usize::MAX);
         let before = self.inflate.total_out();
         out.reserve(CHUNK);
         let status = self
            .inflate
            .decompress_vec(&packed[done.min(packed.len())..], &mut out, FlushDecompress::Sync)
            .map_err(|err| invalid(&err.to_string()))?;
         let done = usize::try_from(self.inflate.total_in() - begun).unwrap_or(usize::MAX);
         let stuck = self.inflate.total_out() == before;
         if status == Status::StreamEnd || (done >= packed.len() && (stuck || out.len() < out.capacity())) {
            return Ok(Some(out));
         }
         if out.len() > LIMIT || stuck {
            return Err(invalid("a compressed message that doesn't unpack"));
         }
      }
   }

   pub fn say(&mut self, text: &str) -> io::Result<()> {
      self.send(TEXT, text.as_bytes())
   }

   /// Tells the server this ends here.
   pub fn close(&mut self) {
      let _ = self.send(CLOSE, &1000_u16.to_be_bytes());
   }

   fn send(&mut self, opcode: u8, body: &[u8]) -> io::Result<()> {
      let mut frame = vec![0x80 | opcode];
      if let Ok(len @ ..126) = u8::try_from(body.len()) {
         frame.push(0x80 | len);
      } else if let Ok(len) = u16::try_from(body.len()) {
         frame.push(0x80 | 0x7E);
         frame.extend_from_slice(&len.to_be_bytes());
      } else {
         frame.push(0x80 | 0x7F);
         frame.extend_from_slice(&(body.len() as u64).to_be_bytes());
      }
      let mask = &random().to_ne_bytes()[..4];
      frame.extend_from_slice(mask);
      frame.extend(body.iter().zip(mask.iter().cycle()).map(|(byte, key)| byte ^ key));
      self.stream.write(&frame)
   }
}

#[cfg(test)]
pub mod tests {
   use std::{
      collections::VecDeque,
      io,
      sync::{
         Arc,
         Mutex,
      },
      time::Duration,
   };

   use flate2::{
      Compress,
      Compression,
      FlushCompress,
   };

   use super::{
      Heard,
      Line,
      Stream,
   };

   /// A server that says what it was given, one read at a time.
   #[derive(Clone, Default)]
   pub struct Script {
      pub says:  Arc<Mutex<VecDeque<Vec<u8>>>>,
      pub heard: Arc<Mutex<Vec<u8>>>,
   }

   impl Stream for Script {
      fn read(&mut self, into: &mut [u8], _wait: Duration) -> io::Result<usize> {
         let mut says = self.says.lock().unwrap();
         let Some(mut next) = says.pop_front() else {
            return Err(io::ErrorKind::TimedOut.into());
         };
         let len = next.len().min(into.len());
         into[..len].copy_from_slice(&next[..len]);
         if len < next.len() {
            says.push_front(next.split_off(len));
         }
         Ok(len)
      }

      fn write(&mut self, all: &[u8]) -> io::Result<()> {
         self.heard.lock().unwrap().extend_from_slice(all);
         Ok(())
      }
   }

   pub const WELCOME: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";

   pub fn frame(first: u8, body: &[u8]) -> Vec<u8> {
      let mut out = vec![first, 126];
      out.extend_from_slice(&u16::try_from(body.len()).unwrap().to_be_bytes());
      out.extend_from_slice(body);
      out
   }

   fn text(heard: Heard) -> String {
      match heard {
         Heard::Text(text) => String::from_utf8(text).unwrap(),
         Heard::Closed(code, _) => format!("closed {code}"),
         Heard::Silence => "silence".to_owned(),
      }
   }

   fn line(says: Vec<Vec<u8>>) -> (Line, Script) {
      let script = Script {
         says: Arc::new(Mutex::new(says.into())),
         ..Script::default()
      };
      (Line::open(Box::new(script.clone()), "a.b", "/?v=9").unwrap(), script)
   }

   const WAIT: Duration = Duration::from_millis(5);

   #[test]
   fn reads_messages_however_they_are_cut() {
      let mut first = WELCOME.to_vec();
      let hello = frame(0x81, b"hello");
      first.extend_from_slice(&hello[..3]);
      let (mut line, script) = line(vec![
         first,
         hello[3..].to_vec(),
         frame(0x01, b"in "),
         frame(0x89, b"hey"),
         frame(0x80, b"parts"),
         frame(0x88, &4004_u16.to_be_bytes()),
      ]);
      assert_eq!(text(line.hear(WAIT).unwrap()), "hello");
      assert_eq!(text(line.hear(WAIT).unwrap()), "in parts");
      assert_eq!(text(line.hear(WAIT).unwrap()), "closed 4004");
      assert_eq!(text(line.hear(WAIT).unwrap()), "silence");
      let heard = script.heard.lock().unwrap();
      assert!(heard.starts_with(b"GET /?v=9 HTTP/1.1\r\nHost: a.b\r\nUser-Agent: Sunbird\r\n"));
      assert!(heard.windows(2).any(|two| two == [0x8A, 0x83]), "the ping is answered");
   }

   #[test]
   fn unpacks_a_compressed_stream() {
      let mut deflate = Compress::new(Compression::default(), true);
      let mut pack = |text: &str| {
         let mut out = Vec::with_capacity(text.len() + 1024);
         deflate.compress_vec(text.as_bytes(), &mut out, FlushCompress::Sync).unwrap();
         out
      };
      let long = "a long one, ".repeat(9000);
      let (one, two) = (pack(&long), pack("short"));
      let (half, rest) = one.split_at(one.len() / 2);
      let (mut line, _) = line(vec![
         WELCOME.to_vec(),
         frame(0x82, half),
         frame(0x82, rest),
         frame(0x82, &two),
      ]);
      assert_eq!(text(line.hear(WAIT).unwrap()), long);
      assert_eq!(text(line.hear(WAIT).unwrap()), "short");
   }

   #[test]
   fn refuses_a_server_that_does_not_upgrade() {
      let script = Script {
         says: Arc::new(Mutex::new([b"HTTP/1.1 502 Bad Gateway\r\n\r\n".to_vec()].into())),
         ..Script::default()
      };
      let err = Line::open(Box::new(script), "a.b", "/").err().unwrap();
      assert_eq!(err.to_string(), "the server answered 502");
   }
}
