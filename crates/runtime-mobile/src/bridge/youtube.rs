//! Android installs WebFrame.open's frameScript before loading the HTML shell.
//! The player runs inside its cross-origin iframe, not in the shell itself.

use phoenix_runtime::YOUTUBE_EMBED_ADS as FILTER;
use phoenix_wire::{
   HostCall,
   Key,
   Value,
};

use crate::{
   host::{
      self,
      Field,
      Method,
   },
   patches::tweak::Holds,
};

pub static HOLDS: Holds = Holds::new();

const ORIGINS: [&str; 2] = [
   "https://www.youtube.com",
   "https://www.youtube-nocookie.com",
];

pub fn wants(head: &[u8]) -> bool {
   host::table()
      .and_then(|table| table.call(Method::WebFrameOpen))
      .is_some_and(|target| HostCall::target(head) == Some(target))
      && HOLDS.any()
}

pub fn filter(frame: &[u8]) -> Option<Vec<u8>> {
   let host = host::table()?;
   inject(
      frame,
      host.key(Field::FrameScript)?,
      host.key(Field::FrameScriptOrigins)?,
   )
}

fn inject(frame: &[u8], script: Key, origins: Key) -> Option<Vec<u8>> {
   let mut call = HostCall::decode(frame).ok()?;
   let html = std::str::from_utf8(&call.body).ok()?;
   if !html.contains("https://www.youtube.com/iframe_api")
      && !html.contains("https://www.youtube.com/embed/")
      && !html.contains("https://www.youtube-nocookie.com/embed/")
   {
      return None;
   }

   // Never expand the set of origins allowed to run Discord's own script.
   let existing = match call.args.field(script) {
      None | Some(Value::Null) => "",
      Some(Value::Str(source)) => source.as_str(),
      _ => return None,
   };
   let install_origins = match call.args.field(origins) {
      None | Some(Value::Null) if existing.is_empty() => true,
      Some(Value::Arr(allowed))
         if allowed
            .iter()
            .any(|item| item.as_str().is_some_and(|s| ORIGINS.contains(&s))) =>
      {
         false
      },
      _ => return None,
   };
   let source = if existing.is_empty() {
      FILTER.to_owned()
   } else {
      format!("{existing}\n{FILTER}")
   };
   let Value::Obj(args) = &mut call.args else {
      return None;
   };
   args.retain(|(key, _)| *key != script && !(install_origins && *key == origins));
   if install_origins {
      args.push((
         origins,
         Value::Arr(ORIGINS.map(|s| Value::Str(s.to_owned())).into()),
      ));
   }
   args.push((script, Value::Str(source)));
   let mut out = call.encode();
   // HostCall::encode zeros the call id and flags for new calls.
   out[..12].copy_from_slice(&frame[..12]);
   Some(out)
}

#[cfg(test)]
mod tests {
   use super::{
      FILTER,
      HostCall,
      Key,
      ORIGINS,
      Value,
      inject,
   };

   const SCRIPT: Key = Key::new(1);
   const ORIGIN_LIST: Key = Key::new(2);

   fn open(args: Vec<(Key, Value)>) -> HostCall {
      HostCall {
         module: 10,
         method: 11,
         args:   Value::Obj(args),
         body:   b"<iframe src='https://www.youtube.com/embed/a1234567890'></iframe>".to_vec(),
      }
   }

   #[test]
   fn keeps_shell_and_call_id() {
      let shell = open(vec![(SCRIPT, Value::Null), (ORIGIN_LIST, Value::Null)]);
      let mut frame = shell.encode();
      frame[8] = 42;
      let out = inject(&frame, SCRIPT, ORIGIN_LIST).unwrap();
      assert_eq!(out[..12], frame[..12]);
      let call = HostCall::decode(&out).unwrap();
      assert_eq!(call.body, shell.body);
      assert_eq!(
         call.args.field(SCRIPT).and_then(Value::as_str),
         Some(FILTER)
      );
      assert_eq!(
         call.args.field(ORIGIN_LIST),
         Some(&Value::Arr(
            ORIGINS.map(|s| Value::Str(s.to_owned())).into()
         ))
      );
   }

   #[test]
   fn never_expands_an_existing_scripts_origins() {
      let with_script = |origin: &str| {
         open(vec![
            (SCRIPT, Value::Str("controls();".to_owned())),
            (ORIGIN_LIST, Value::Arr(vec![Value::Str(origin.to_owned())])),
         ])
      };
      let restricted = open(vec![(
         ORIGIN_LIST,
         Value::Arr(vec![Value::Str("https://example.org".to_owned())]),
      )]);
      assert!(inject(&restricted.encode(), SCRIPT, ORIGIN_LIST).is_none());
      let unrelated = with_script("https://example.org");
      assert!(inject(&unrelated.encode(), SCRIPT, ORIGIN_LIST).is_none());
      let shell = with_script(ORIGINS[0]);
      let out = inject(&shell.encode(), SCRIPT, ORIGIN_LIST).unwrap();
      let call = HostCall::decode(&out).unwrap();
      assert_eq!(call.args.field(ORIGIN_LIST), shell.args.field(ORIGIN_LIST));
      assert_eq!(
         call.args.field(SCRIPT).and_then(Value::as_str),
         Some(format!("controls();\n{FILTER}").as_str())
      );
   }

   #[test]
   fn passes_other_shells_and_bad_frames() {
      let mut call = open(vec![]);
      call.body = b"<iframe src='https://player.vimeo.com/video/123'></iframe>".to_vec();
      assert!(inject(&call.encode(), SCRIPT, ORIGIN_LIST).is_none());
      assert!(inject(&[0, 1], SCRIPT, ORIGIN_LIST).is_none());
   }
}
