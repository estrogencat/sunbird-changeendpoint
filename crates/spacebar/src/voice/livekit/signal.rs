//! `LiveKit`'s signalling, as far as a call needs it. The numbers are those of
//! its `livekit_rtc.proto` and `livekit_models.proto`.

use std::collections::HashMap;

use phoenix_fluxer::settings::proto::{Field, Message};

/// Which of the two WebRTC connections something is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
   /// Ours to the server, for what we send.
   Up,
   /// The server's to us, for what others send.
   Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
   Microphone,
   Camera,
   Screen,
   ScreenAudio,
   Other,
}

impl Source {
   const fn of(number: u64) -> Self {
      match number {
         1 => Self::Camera,
         2 => Self::Microphone,
         3 => Self::Screen,
         4 => Self::ScreenAudio,
         _ => Self::Other,
      }
   }

   const fn number(self) -> u64 {
      match self {
         Self::Other => 0,
         Self::Camera => 1,
         Self::Microphone => 2,
         Self::Screen => 3,
         Self::ScreenAudio => 4,
      }
   }

   pub const fn is_video(self) -> bool {
      matches!(self, Self::Camera | Self::Screen)
   }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
   pub sid:    String,
   pub source: Source,
   pub muted:  bool,
   pub size:   (u64, u64),
   /// `video/H264` and so on.
   pub codec:  String,
}

/// Someone in the call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
   pub sid:    String,
   pub user:   u64,
   /// Their voice connection, which a user may have more than one of.
   pub line:   String,
   pub gone:   bool,
   pub tracks: Vec<Track>,
   /// What they may send. Only told of ourselves.
   pub sends:  Vec<Source>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Said {
   Joined {
      me:     Person,
      others: Vec<Person>,
      /// Seconds between two pings.
      ping:   u64,
   },
   Offer(String),
   Answer(String),
   Candidate(Side, String),
   People(Vec<Person>),
   Published {
      cid: String,
      sid: String,
   },
   /// The call is over for us, or has to start again.
   Leave {
      again:  bool,
      reason: u64,
   },
   /// The server turned something of ours off, or on again.
   Muted {
      sid:   String,
      muted: bool,
   },
   Token(String),
   Pong(u64),
   Refused(String),
   Nothing,
}

fn list(message: &Message, number: u32) -> Vec<Message> {
   message
      .all(number)
      .filter_map(|field| match field {
         Field::Bytes(bytes) => Message::read(bytes),
         _ => None,
      })
      .collect()
}

/// A list of numbers, packed or not.
fn numbers(message: &Message, number: u32) -> Vec<u64> {
   let mut out = Vec::new();
   for field in message.all(number) {
      match field {
         Field::Varint(value) => out.push(*value),
         // each is below 128, so it takes one byte
         Field::Bytes(packed) => out.extend(packed.iter().map(|&value| u64::from(value))),
         _ => {},
      }
   }
   out
}

fn string(message: &Message, number: u32) -> String {
   message.text(number).unwrap_or_default().to_owned()
}

fn flag(message: &Message, number: u32) -> bool {
   message.number(number).unwrap_or(0) != 0
}

/// Whose connection an `identity` is: `user_{user}_{connection}`, or `m:{user}`
/// for a speaker who is copied to the listeners of a stage.
fn owner(identity: &str) -> Option<(u64, String)> {
   if let Some(copied) = identity.strip_prefix("m:") {
      let (user, line) = copied.split_once(':').unwrap_or((copied, ""));
      return Some((user.parse().ok()?, line.to_owned()));
   }
   let (user, line) = identity.strip_prefix("user_")?.split_once('_')?;
   Some((user.parse().ok()?, line.to_owned()))
}

fn track(message: &Message) -> Track {
   let size = |number| message.number(number).unwrap_or(0);
   Track {
      sid:    string(message, 1),
      source: Source::of(message.number(9).unwrap_or(0)),
      muted:  flag(message, 4),
      size:   (size(5), size(6)),
      codec:  string(message, 11),
   }
}

fn person(message: &Message) -> Option<Person> {
   const DISCONNECTED: u64 = 3;
   let (user, line) = owner(message.text(2)?)?;
   let allowed = message.message(11).unwrap_or_default();
   let sends = if flag(&allowed, 2) {
      let named: Vec<_> = numbers(&allowed, 9).into_iter().map(Source::of).collect();
      if named.is_empty() {
         vec![Source::Microphone, Source::Camera, Source::Screen, Source::ScreenAudio]
      } else {
         named
      }
   } else {
      Vec::new()
   };
   Some(Person {
      sid: string(message, 1),
      user,
      line,
      gone: message.number(3) == Some(DISCONNECTED),
      tracks: list(message, 4).iter().map(track).collect(),
      sends,
   })
}

/// The `candidate` of a browser's candidate object.
fn candidate(object: &str) -> Option<String> {
   let object: HashMap<String, serde_json::Value> = serde_json::from_str(object).ok()?;
   object.get("candidate")?.as_str().filter(|line| !line.is_empty()).map(str::to_owned)
}

/// Reads one message of the server.
#[must_use]
pub fn read(frame: &[u8]) -> Said {
   let Some(message) = Message::read(frame) else {
      return Said::Nothing;
   };
   // one of these is all it holds
   let Some((number, field)) = message.0.first() else {
      return Said::Nothing;
   };
   if let (16, Field::Bytes(token)) = (number, field) {
      return Said::Token(String::from_utf8_lossy(token).into_owned());
   }
   let Some(inner) = message.message(*number) else {
      return Said::Nothing;
   };
   match number {
      1 => inner.message(2).as_ref().and_then(person).map_or(Said::Nothing, |me| Said::Joined {
         me,
         others: list(&inner, 3).iter().filter_map(person).collect(),
         ping: inner.number(11).filter(|seconds| (1..=60).contains(seconds)).unwrap_or(5),
      }),
      2 => Said::Answer(string(&inner, 2)),
      3 => Said::Offer(string(&inner, 2)),
      4 => {
         let side = if inner.number(2) == Some(1) { Side::Down } else { Side::Up };
         inner.text(1).and_then(candidate).map_or(Said::Nothing, |line| Said::Candidate(side, line))
      },
      5 => Said::People(list(&inner, 1).iter().filter_map(person).collect()),
      6 => Said::Published {
         cid: string(&inner, 1),
         sid: inner.message(2).map_or_default(|track| string(&track, 1)),
      },
      8 => Said::Leave {
         again:  flag(&inner, 1) || inner.number(3).unwrap_or(0) != 0,
         reason: inner.number(2).unwrap_or(0),
      },
      9 => Said::Muted {
         sid:   string(&inner, 1),
         muted: flag(&inner, 2),
      },
      20 => Said::Pong(inner.number(1).unwrap_or(0)),
      22 if inner.number(2).unwrap_or(0) != 0 => {
         Said::Refused(format!("{} {}", inner.number(2).unwrap_or(0), string(&inner, 3)))
      },
      _ => Said::Nothing,
   }
}

fn text(value: &str) -> Field {
   Field::Bytes(value.as_bytes().to_vec())
}

fn request(number: u32, fields: Vec<(u32, Field)>) -> Vec<u8> {
   Message(vec![(number, Field::Bytes(Message(fields).write()))]).write()
}

#[must_use]
pub fn offer(sdp: &str) -> Vec<u8> {
   request(1, vec![(1, text("offer")), (2, text(sdp))])
}

#[must_use]
pub fn answer(sdp: &str) -> Vec<u8> {
   request(2, vec![(1, text("answer")), (2, text(sdp))])
}

/// Our own address for `side`, as `line` of an SDP says it.
#[must_use]
pub fn trickle(side: Side, line: &str) -> Vec<u8> {
   let object = serde_json::json!({ "candidate": line, "sdpMid": "0", "sdpMLineIndex": 0 });
   let mut fields = vec![(1, text(&object.to_string()))];
   if side == Side::Down {
      fields.push((2, Field::Varint(1)));
   }
   request(3, fields)
}

/// Something new of ours, which `cid` names in the next offer.
#[must_use]
pub fn add_track(cid: &str, source: Source, size: Option<(u32, u32)>) -> Vec<u8> {
   let mut fields = vec![
      (1, text(cid)),
      (3, Field::Varint(u64::from(source.is_video()))),
      (8, Field::Varint(source.number())),
   ];
   if let Some((width, height)) = size {
      let layer = Message(vec![
         (1, Field::Varint(HIGH)),
         (2, Field::Varint(width.into())),
         (3, Field::Varint(height.into())),
      ]);
      let codec = Message(vec![(1, text("h264")), (2, text(cid)), (4, Field::Bytes(layer.write()))]);
      fields.extend([(9, Field::Bytes(layer.write())), (10, Field::Bytes(codec.write()))]);
   }
   if !source.is_video() {
      // Phoenix's Opus comes as it is, without copies of earlier packets
      fields.push((13, Field::Varint(1)));
   }
   request(4, fields)
}

#[must_use]
pub fn mute(sid: &str, muted: bool) -> Vec<u8> {
   request(5, vec![(1, text(sid)), (2, Field::Varint(muted.into()))])
}

/// Starts or stops getting `tracks`.
#[must_use]
pub fn subscribe<'a>(tracks: impl IntoIterator<Item = &'a str>, wanted: bool) -> Vec<u8> {
   let mut fields: Vec<_> = tracks.into_iter().map(|sid| (1, text(sid))).collect();
   fields.push((2, Field::Varint(wanted.into())));
   request(6, fields)
}

pub const LOW: u64 = 0;
pub const MEDIUM: u64 = 1;
pub const HIGH: u64 = 2;

/// How well the video `sid` is wanted. It pauses with `None`.
#[must_use]
pub fn track_quality(sid: &str, quality: Option<u64>) -> Vec<u8> {
   let how = quality.map_or((3, Field::Varint(1)), |quality| (4, Field::Varint(quality)));
   request(7, vec![(1, text(sid)), how])
}

/// Says that we leave on our own account.
#[must_use]
pub fn leave() -> Vec<u8> {
   request(8, vec![(2, Field::Varint(1))])
}

#[must_use]
pub fn ping(now: u64, rtt: u64) -> Vec<u8> {
   request(16, vec![(1, Field::Varint(now)), (2, Field::Varint(rtt))])
}

/// What the server at `endpoint` is asked for.
#[must_use]
pub fn address(endpoint: &str, token: &str) -> String {
   // 15 is the last that needs nothing more than what is here
   format!(
      "{}/rtc?access_token={token}&auto_subscribe=0&protocol=15",
      endpoint.trim_end_matches('/'),
   )
}

/// Something for everyone in the call, over a data channel.
#[must_use]
pub fn data(topic: &str, payload: &[u8]) -> Vec<u8> {
   let user = Message(vec![(2, Field::Bytes(payload.to_vec())), (4, text(topic))]);
   Message(vec![(2, Field::Bytes(user.write()))]).write()
}

#[cfg(test)]
mod tests {
   use super::*;

   fn sub(fields: Vec<(u32, Field)>) -> Field {
      Field::Bytes(Message(fields).write())
   }

   fn bob(state: u64) -> Field {
      let track = sub(vec![(1, text("TR_a")), (4, Field::Varint(1)), (9, Field::Varint(2)), (11, text("audio/red"))]);
      let allowed = sub(vec![(2, Field::Varint(1)), (9, Field::Bytes(vec![2, 1]))]);
      sub(vec![
         (1, text("PA_b")),
         (2, text("user_7_some-line")),
         (3, Field::Varint(state)),
         (4, track),
         (11, allowed),
      ])
   }

   #[test]
   fn reads_who_is_there() {
      let joined = Message(vec![(1, sub(vec![(2, bob(1)), (3, bob(2)), (11, Field::Varint(10))]))]).write();
      let Said::Joined { me, others, ping } = read(&joined) else {
         panic!("not joined");
      };
      assert_eq!((me.user, me.line.as_str(), ping), (7, "some-line", 10));
      assert_eq!(me.sends, [Source::Microphone, Source::Camera]);
      let track = &others[0].tracks[0];
      assert_eq!((track.sid.as_str(), track.source, track.muted), ("TR_a", Source::Microphone, true));
      let left = Message(vec![(5, sub(vec![(1, bob(3))]))]).write();
      assert!(matches!(read(&left), Said::People(people) if people[0].gone));
   }

   #[test]
   fn knows_whose_connection_it_is() {
      assert_eq!(owner("user_12_miku-rooster-man4"), Some((12, "miku-rooster-man4".to_owned())));
      assert_eq!(owner("m:12"), Some((12, String::new())));
      assert_eq!(owner("someone"), None);
   }

   #[test]
   fn reads_the_rest() {
      let candidate = r#"{"candidate":"candidate:1 1 udp 1 192.0.2.1 7882 typ host","sdpMid":""}"#;
      let trickled = |side: Vec<(u32, Field)>| {
         let fields = std::iter::once((1, text(candidate))).chain(side).collect();
         read(&Message(vec![(4, sub(fields))]).write())
      };
      assert!(matches!(trickled(vec![]), Said::Candidate(Side::Up, line) if line.starts_with("candidate:1 ")));
      assert!(matches!(trickled(vec![(2, Field::Varint(1))]), Said::Candidate(Side::Down, _)));
      assert_eq!(read(&Message(vec![(16, text("new"))]).write()), Said::Token("new".to_owned()));
      let leave = Message(vec![(8, sub(vec![(2, Field::Varint(4))]))]).write();
      assert_eq!(read(&leave), Said::Leave { again: false, reason: 4 });
      assert_eq!((read(b""), read(&[0xFF])), (Said::Nothing, Said::Nothing));
   }

   #[test]
   fn asks_in_its_words() {
      let asked = Message::read(&subscribe(["TR_a", "TR_b"], true)).and_then(|message| message.message(6)).unwrap();
      assert_eq!((asked.all(1).count(), asked.number(2)), (2, Some(1)));
      let track = Message::read(&add_track("cid", Source::Camera, Some((640, 360)))).and_then(|message| message.message(4)).unwrap();
      assert_eq!((track.text(1), track.number(3), track.number(8)), (Some("cid"), Some(1), Some(1)));
      let layer = track.message(9).unwrap();
      assert_eq!((layer.number(1), layer.number(2), layer.number(3)), (Some(HIGH), Some(640), Some(360)));
      let paused = Message::read(&track_quality("TR_a", None)).and_then(|message| message.message(7)).unwrap();
      assert_eq!(paused.number(3), Some(1));
      assert!(address("wss://a.example/livekit/", "abc").starts_with("wss://a.example/livekit/rtc?access_token=abc&"));
   }
}
