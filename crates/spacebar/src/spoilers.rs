//! Covers files sent as spoilers.
//!
//! Spacebar takes a file's name from its upload and ignores what the message
//! says about it, so the `SPOILER_` that covers a file has to be in the name it
//! was uploaded under. Phoenix uploads files before it knows. So what each
//! upload sent is kept until its message goes out, and a file sent as a spoiler
//! goes up again under the name that covers it first.
//!
//! A favorite GIF someone once uploaded goes out as a link that soon stops
//! working for everyone, so that is uploaded first too.

use std::{
   panic::{
      self,
      AssertUnwindSafe,
   },
   sync::{
      Arc,
      Mutex,
      PoisonError,
   },
   task::Waker,
   thread,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::fetch::{
   FetchError,
   Request,
   Response,
};
use serde::Deserialize;
use serde_json::Value;

/// What Discord names files with that show covered.
pub const PREFIX: &str = "SPOILER_";
/// How long a file waits for its message.
const LIFETIME: Duration = Duration::from_mins(30);
/// The most the kept files take in memory together.
pub const MOST: usize = 256 << 20;
/// Why a message wasn't sent.
const FAILED: &str = "Couldn't hide the spoiler, so your message wasn't sent. Attach the file again, or send it \
                      without the spoiler.";

/// Uploads the same file to another address.
pub type Again = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
type Fetch<'a> = dyn Fn(&Request) -> Result<Response, FetchError> + 'a;

struct Upload {
   /// Where Phoenix sends the file.
   url:     String,
   /// What messages call it.
   name:    String,
   /// The request that opened it, and what that said about the file.
   opened:  String,
   file:    Value,
   content: Option<(Again, usize)>,
   /// What it is called since it went up again.
   covered: Option<String>,
   at:      Instant,
}

static UPLOADS: Mutex<Vec<Upload>> = Mutex::new(Vec::new());

fn with<T>(run: impl FnOnce(&mut Vec<Upload>) -> T) -> T {
   run(&mut UPLOADS.lock().unwrap_or_else(PoisonError::into_inner))
}

#[derive(Deserialize)]
struct Answer {
   attachments: Vec<Slot>,
}

#[derive(Deserialize)]
struct Slot {
   #[serde(default)]
   id:              Value,
   upload_url:      String,
   upload_filename: String,
}

/// An id, which some write as a number and some as text.
fn id(value: &Value) -> String {
   value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}

/// The files a request to open uploads names.
#[must_use]
pub fn files(body: &[u8]) -> Option<Vec<Value>> {
   #[derive(Deserialize)]
   struct Files {
      files: Vec<Value>,
   }
   serde_json::from_slice::<Files>(body).ok().map(|body| body.files)
}

/// Notes the uploads a server opened for `files`, asked at `opened`.
pub fn note(opened: &str, files: &[Value], answer: &[u8]) {
   let Ok(answer) = serde_json::from_slice::<Answer>(answer) else {
      return;
   };
   with(|uploads| {
      uploads.retain(|upload| upload.at.elapsed() < LIFETIME);
      for (at, slot) in answer.attachments.into_iter().enumerate() {
         let file = files
            .iter()
            .find(|file| file.get("id").is_some_and(|own| id(own) == id(&slot.id)))
            .or_else(|| files.get(at));
         uploads.push(Upload {
            url:     slot.upload_url,
            name:    slot.upload_filename,
            opened:  opened.to_owned(),
            file:    file.cloned().unwrap_or_default(),
            content: None,
            covered: None,
            at:      Instant::now(),
         });
      }
   });
}

/// The open uploads whose file hasn't come by yet.
#[must_use]
pub fn awaited() -> Vec<String> {
   with(|uploads| {
      uploads
         .iter()
         .filter(|upload| upload.content.is_none() && upload.covered.is_none())
         .map(|upload| upload.url.clone())
         .collect()
   })
}

/// Keeps the file of `size` bytes that goes to `url`, unless it is too large.
pub fn keep(url: &str, size: usize, again: Again) {
   if size > MOST {
      return;
   }
   with(|uploads| {
      let kept = |uploads: &[Upload]| {
         uploads.iter().filter_map(|upload| Some(upload.content.as_ref()?.1)).sum::<usize>()
      };
      while kept(uploads) + size > MOST {
         let Some(oldest) = uploads.iter_mut().find(|upload| upload.content.is_some()) else {
            return;
         };
         oldest.content = None;
      }
      if let Some(upload) = uploads.iter_mut().find(|upload| upload.url == url) {
         upload.content = Some((again, size));
      }
   });
}

/// The link a message is when it is only a file to upload instead.
fn lone(body: &[u8]) -> Option<String> {
   #[derive(Deserialize)]
   struct Message {
      content: String,
   }
   memchr::memmem::find(body, b"/attachments/")?;
   let Message { content } = serde_json::from_slice(body).ok()?;
   crate::links::is_lone(content.trim()).then(|| content.trim().to_owned())
}

/// The attachments of a message, or of a post's first one.
fn attachments(body: &mut Value) -> Option<&mut Vec<Value>> {
   let path = if body.get("attachments").is_some() {
      "/attachments"
   } else {
      "/message/attachments"
   };
   body.pointer_mut(path)?.as_array_mut()
}

/// The upload of an attachment that has to be covered first.
fn uncovered(attachment: &Value) -> Option<&str> {
   let name = attachment.get("uploaded_filename")?.as_str()?;
   let covered = name.rsplit('/').next().is_some_and(|name| name.starts_with(PREFIX));
   let spoiler = attachment.get("is_spoiler").and_then(Value::as_bool) == Some(true);
   (spoiler && !covered).then_some(name)
}

/// Whether a request to a Spacebar server is a message with a file to cover
/// first, which [`Covering`] does. Files of any other message are let go.
#[must_use]
pub fn needs(method: &str, url: &str, body: &[u8]) -> bool {
   let path = url.split('?').next().unwrap_or(url);
   if method == "POST" && path.ends_with("/messages") && lone(body).is_some() {
      return true;
   }
   if method != "POST"
      || !(path.ends_with("/messages") || path.ends_with("/threads"))
      || memchr::memmem::find(body, b"\"uploaded_filename\"").is_none()
   {
      return false;
   }
   let Ok(mut body) = serde_json::from_slice::<Value>(body) else {
      return false;
   };
   let Some(attachments) = attachments(&mut body) else {
      return false;
   };
   if attachments.iter().any(|attachment| uncovered(attachment).is_some()) {
      return true;
   }
   with(|uploads| {
      uploads.retain(|upload| {
         !attachments.iter().any(|attachment| {
            attachment.get("uploaded_filename").and_then(Value::as_str) == Some(&upload.name)
         })
      });
   });
   false
}

/// The message `body` with its spoilers uploaded again under names that cover
/// them. Takes as long as the uploads do.
pub fn cover(fetch: &Fetch<'_>, url: &str, authorization: &str, body: &[u8]) -> Result<Vec<u8>, String> {
   let mut message = serde_json::from_slice::<Value>(body).map_err(|err| err.to_string())?;
   if let Some(link) = lone(body) {
      match upload(fetch, url, authorization, &link) {
         Ok(attachment) => {
            message["content"] = Value::from("");
            message["attachments"] = Value::Array(vec![attachment]);
         },
         // The link is better than nothing.
         Err(err) => log::warn!("spoilers: a GIF goes out as a link: {err}"),
      }
   }
   for attachment in attachments(&mut message).into_iter().flatten() {
      let Some(name) = uncovered(attachment).map(str::to_owned) else {
         continue;
      };
      let covered = again(fetch, authorization, &name)?;
      if let Some(fields) = attachment.as_object_mut() {
         if let Some(Value::String(shown)) = fields.get_mut("filename")
            && !shown.starts_with(PREFIX)
         {
            shown.insert_str(0, PREFIX);
         }
         fields.insert("uploaded_filename".to_owned(), Value::String(covered));
         fields.remove("is_spoiler");
      }
   }
   serde_json::to_vec(&message).map_err(|err| err.to_string())
}

/// Says why a message can't go.
fn held_back(why: &str) {
   log::warn!("spoilers: a message was held back: {why}");
   phoenix_runtime::toast(FAILED);
}

/// Like [`Covering`], for a thread that can wait.
#[must_use]
pub fn covered(url: &str, authorization: &str, body: &[u8]) -> Covered {
   start(url, authorization, body).inspect_err(|err| held_back(err)).ok()
}

fn start(url: &str, authorization: &str, body: &[u8]) -> Result<Vec<u8>, String> {
   cover(&crate::host().ok_or("not started")?.fetch, url, authorization, body)
}

/// Opens an upload for `file` at `opened`.
fn open(fetch: &Fetch<'_>, opened: String, authorization: &str, file: &Value) -> Result<Slot, String> {
   let request = Request {
      url:              opened,
      method:           "POST".to_owned(),
      headers:          vec![
         ("Authorization".to_owned(), authorization.to_owned()),
         ("Content-Type".to_owned(), "application/json".to_owned()),
      ],
      body:             serde_json::to_vec(&serde_json::json!({ "files": [file] })).ok(),
      follow_redirects: false,
   };
   let answer = fetch(&request).map_err(|err| err.to_string())?;
   if !(200..300).contains(&answer.status) {
      return Err(format!("the server answered {}", answer.status));
   }
   serde_json::from_slice::<Answer>(&answer.body)
      .ok()
      .and_then(|answer| answer.attachments.into_iter().next())
      .ok_or_else(|| "the server opened no upload".to_owned())
}

/// Uploads the file at `link` for a message to `url`, and gives the attachment.
fn upload(fetch: &Fetch<'_>, url: &str, authorization: &str, link: &str) -> Result<Value, String> {
   let channel = url.split('?').next().and_then(|url| url.strip_suffix("/messages")).ok_or("not a message")?;
   let link = crate::links::working(link).ok_or("its link stopped working")?;
   let request = |url: String, method: &str, body| Request {
      url,
      method: method.to_owned(),
      headers: Vec::new(),
      body,
      follow_redirects: false,
   };
   let name = link.split('?').next().and_then(|file| file.rsplit('/').next()).unwrap_or("image.gif").to_owned();
   let found = fetch(&request(link, "GET", None)).map_err(|err| err.to_string())?;
   if found.status != 200 {
      return Err(format!("the file was answered with {}", found.status));
   }
   let file = serde_json::json!({ "id": "0", "filename": name, "file_size": found.body.len() });
   let slot = open(fetch, format!("{channel}/attachments"), authorization, &file)?;
   let sent = fetch(&request(slot.upload_url, "PUT", Some(found.body))).map_err(|err| err.to_string())?;
   if !(200..300).contains(&sent.status) {
      return Err(format!("the upload was answered with {}", sent.status));
   }
   Ok(serde_json::json!({ "id": "0", "filename": name, "uploaded_filename": slot.upload_filename }))
}

/// Uploads the file messages call `name` again, and gives its new name.
fn again(fetch: &Fetch<'_>, authorization: &str, name: &str) -> Result<String, String> {
   let found = with(|uploads| {
      let upload = uploads.iter().find(|upload| upload.name == name)?;
      Some((
         upload.covered.clone(),
         upload.content.clone(),
         upload.opened.clone(),
         upload.file.clone(),
      ))
   });
   let (covered, content, opened, mut file) = found.ok_or("its upload isn't known")?;
   if let Some(covered) = covered {
      return Ok(covered);
   }
   let (content, _) = content.ok_or("its file wasn't kept")?;
   let shown = name.rsplit('/').next().unwrap_or(name);
   if !file.is_object() {
      return Err("its upload was opened without a file".to_owned());
   }
   file["filename"] = Value::String(format!("{PREFIX}{shown}"));
   let slot = open(fetch, opened, authorization, &file)?;
   content(&slot.upload_url)?;
   with(|uploads| {
      if let Some(upload) = uploads.iter_mut().find(|upload| upload.name == name) {
         // A failed message goes out again with the old name.
         upload.covered = Some(slot.upload_filename.clone());
         upload.content = None;
      }
   });
   Ok(slot.upload_filename)
}

/// A message to send, or `None` when it can't go.
type Covered = Option<Vec<u8>>;

#[derive(Default)]
struct State {
   covered: Option<Covered>,
   waker:   Option<Waker>,
}

/// A message on its way once its spoilers are covered.
#[derive(Default)]
pub struct Covering(Mutex<State>);

impl Covering {
   /// Covers the spoilers of `body` on a thread of its own.
   #[must_use]
   pub fn start(url: &str, authorization: &str, body: &[u8]) -> Arc<Self> {
      let covering = Arc::new(Self::default());
      let (url, authorization, body) = (url.to_owned(), authorization.to_owned(), body.to_vec());
      let settles = covering.clone();
      let started = thread::Builder::new().name("sunbird-spoilers".to_owned()).spawn(move || {
         // The message waits until this settles, so a panic must not skip it.
         let covered =
            panic::catch_unwind(AssertUnwindSafe(|| start(&url, &authorization, &body)))
               .unwrap_or_else(|_| Err("it panicked".to_owned()));
         settles.settle(covered);
      });
      if let Err(err) = started {
         covering.settle(Err(err.to_string()));
      }
      covering
   }

   fn settle(&self, covered: Result<Vec<u8>, String>) {
      let covered = covered.inspect_err(|err| held_back(err)).ok();
      let waker = {
         let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
         state.covered = Some(covered);
         state.waker.take()
      };
      if let Some(waker) = waker {
         waker.wake();
      }
   }

   /// The message once it is ready. `waker` is woken by then.
   #[must_use]
   pub fn poll(&self, waker: &Waker) -> Option<Covered> {
      let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
      if state.covered.is_none() {
         state.waker = Some(waker.clone());
      }
      state.covered.take()
   }
}

#[cfg(test)]
mod tests {
   use std::sync::{
      Arc,
      Mutex,
   };

   use phoenix_runtime::fetch::{
      Request,
      Response,
   };
   use serde_json::{
      Value,
      json,
   };

   use super::{
      awaited,
      cover,
      files,
      keep,
      needs,
      note,
   };

   const ASKED: &str = "https://api.example.test/api/v9/channels/7/attachments";
   const SEND: &str = "https://api.example.test/api/v9/channels/7/messages";

   fn open(id: &str, name: &str) -> String {
      let url = format!("https://cdn.example.test/attachments/7/{id}/0/{name}");
      let asked = json!({ "files": [{ "id": "0", "filename": name, "file_size": 3 }] });
      let answer = json!({ "attachments": [{
         "id": 0, "upload_url": url, "upload_filename": format!("7/{id}/0/{name}"),
      }] });
      note(ASKED, &files(asked.to_string().as_bytes()).unwrap(), answer.to_string().as_bytes());
      url
   }

   fn message(name: &str, spoiler: bool) -> Vec<u8> {
      json!({ "content": "", "attachments": [{
         "id": "0", "filename": "a.png", "uploaded_filename": name, "is_spoiler": spoiler,
      }] })
      .to_string()
      .into_bytes()
   }

   #[test]
   fn covers_only_marked_files() {
      let url = open("plain", "a.png");
      assert!(awaited().contains(&url));
      keep(&url, 3, Arc::new(|_| Ok(())));
      assert!(!awaited().contains(&url));
      assert!(needs("POST", SEND, &message("7/plain/0/a.png", true)));
      assert!(!needs("PATCH", SEND, &message("7/plain/0/a.png", true)));
      assert!(!needs("POST", SEND, &message("7/x/0/SPOILER_a.png", true)));
      let post = json!({ "name": "x", "message": {
         "attachments": [{ "uploaded_filename": "7/plain/0/a.png", "is_spoiler": true }],
      } });
      assert!(needs("POST", &SEND.replace("messages", "threads"), post.to_string().as_bytes()));
      // sent as it is, so nothing has to be kept.
      assert!(!needs("POST", SEND, &message("7/plain/0/a.png", false)));
      let fetch = |_: &Request| unreachable!("it isn't known anymore");
      assert!(needs("POST", SEND, &message("7/plain/0/a.png", true)));
      assert!(cover(&fetch, SEND, "", &message("7/plain/0/a.png", true)).is_err());
   }

   #[test]
   fn uploads_a_lone_gif() {
      let far = "1ffffffffff";
      let link = format!("https://cdn.rory.server.spacebar.chat/attachments/1/2/Cat.gif?ex={far}&is=1&hm=ab");
      let body = |text: &str| json!({ "content": text, "nonce": "1" }).to_string().into_bytes();
      assert!(needs("POST", SEND, &body(&link)));
      assert!(!needs("POST", SEND, &body(&format!("look {link}"))));
      assert!(!needs("POST", SEND, &body(&link.replace(".gif", ".zip"))));
      assert!(!needs("POST", SEND, &body("https://example.test/attachments/1/2/a.gif?ex=1&is=1&hm=ab")));
      let asked = Mutex::new(Vec::new());
      let fetch = |request: &Request| {
         asked.lock().unwrap().push(format!("{} {}", request.method, request.url));
         let body = match request.method.as_str() {
            "GET" => b"gif".to_vec(),
            "POST" => {
               json!({ "attachments": [{ "id": "0", "upload_url": "https://cdn.example.test/up", "upload_filename": "7/new/0/Cat.gif" }] })
                  .to_string()
                  .into_bytes()
            },
            _ => {
               assert_eq!(request.body.as_deref(), Some(b"gif".as_slice()));
               Vec::new()
            },
         };
         Ok(Response { status: 200, headers: Vec::new(), body })
      };
      let sent = cover(&fetch, SEND, "token", &body(&format!("{link}&width=5"))).unwrap();
      let sent = serde_json::from_slice::<Value>(&sent).unwrap();
      assert_eq!(sent, json!({ "content": "", "nonce": "1", "attachments": [
         { "id": "0", "filename": "Cat.gif", "uploaded_filename": "7/new/0/Cat.gif" },
      ] }));
      assert_eq!(*asked.lock().unwrap(), [
         format!("GET {link}"),
         format!("POST {ASKED}"),
         "PUT https://cdn.example.test/up".to_owned(),
      ]);
      // without the file, the link still goes.
      let gone = |_: &Request| Ok(Response { status: 404, headers: Vec::new(), body: Vec::new() });
      let sent = cover(&gone, SEND, "token", &body(&link)).unwrap();
      assert_eq!(serde_json::from_slice::<Value>(&sent).unwrap()["content"], link);
   }

   #[test]
   fn sends_a_file_again() {
      let fetch = |request: &Request| {
         assert_eq!(request.url, ASKED);
         let asked = serde_json::from_slice::<Value>(request.body.as_deref().unwrap()).unwrap();
         assert_eq!(asked, json!({ "files": [
            { "id": "0", "filename": "SPOILER_b.png", "file_size": 3 },
         ] }));
         let answer = json!({ "attachments": [{
            "id": "0", "upload_url": "https://cdn.example.test/again", "upload_filename": "7/new/0/SPOILER_b.png",
         }] });
         Ok(Response {
            status: 200,
            headers: Vec::new(),
            body: answer.to_string().into_bytes(),
         })
      };
      let url = open("marked", "b.png");
      let went = Arc::new(Mutex::new(Vec::new()));
      keep(&url, 3, {
         let went = went.clone();
         Arc::new(move |url| {
            went.lock().unwrap().push(url.to_owned());
            Ok(())
         })
      });
      // a message that failed goes out again, and the file doesn't.
      for _ in 0..2 {
         let sent = cover(&fetch, SEND, "token", &message("7/marked/0/b.png", true)).unwrap();
         let sent = serde_json::from_slice::<Value>(&sent).unwrap();
         assert_eq!(sent["attachments"][0]["uploaded_filename"], "7/new/0/SPOILER_b.png");
         assert_eq!(sent["attachments"][0]["filename"], "SPOILER_a.png");
         assert_eq!(sent["attachments"][0].get("is_spoiler"), None);
      }
      assert_eq!(*went.lock().unwrap(), ["https://cdn.example.test/again"]);
   }
}
