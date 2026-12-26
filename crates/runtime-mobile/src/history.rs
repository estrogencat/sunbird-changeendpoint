//! Messages Discord fetched while the user scrolled up.
//!
//! Phoenix keeps only a channel's newest messages in its cache on a phone.
//! Older ones come from `GET /channels/{channel}/messages` and are drawn
//! without being stored, so a plugin asking for one found nothing. The replies
//! pass here anyway, and the messages in them are kept for a while.

use std::{
   collections::{
      HashMap,
      VecDeque,
   },
   path::PathBuf,
   sync::{
      Arc,
      LazyLock,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
      mpsc::{
         self,
         SyncSender,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::{
   account,
   discord::{
      api_path,
      matching_request_hooks,
   },
   store,
};
use serde_json::Value;

/// Messages kept, about twenty pages of history.
const MOST: usize = 1000;
/// Pages waited for at most. One Discord gave up on never answers.
const MOST_WAITING: usize = 32;
/// How long an unanswered request keeps the dispatch filter decoding.
const WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// The signed-in user, as the cache holds each account's messages apart.
type Account = u64;

/// Who asked for a page of history, and the cache of theirs that knows its
/// channel, as another account can be in front once the reply is read.
pub struct Asker {
   account:  Account,
   database: Option<PathBuf>,
}

/// A request for a page of history in flight.
struct Asked {
   id:       i32,
   asker:    Asker,
   sent:     Instant,
   /// When its reply came, by [`ARRIVALS`], once it did.
   arrived:  Option<u64>,
}

#[derive(Default)]
struct Kept {
   /// Each with when the page it is from arrived.
   messages: HashMap<(Account, u64), (u64, Arc<str>)>,
   /// The keys in `messages`, the least recently fetched first.
   order:    VecDeque<(Account, u64)>,
}

impl Kept {
   /// Keeps `message` from the page that arrived `at`, unless a later page had
   /// it, as hooks can hold an earlier one back.
   fn keep(&mut self, key: (Account, u64), at: u64, message: Arc<str>) {
      if self.messages.get(&key).is_some_and(|(kept, _)| *kept > at) {
         return;
      }
      if self.messages.insert(key, (at, message)).is_some() {
         self.order.retain(|known| *known != key);
      }
      self.order.push_back(key);
      while self.order.len() > MOST {
         if let Some(oldest) = self.order.pop_front() {
            self.messages.remove(&oldest);
         }
      }
   }
}

/// A reply with a page of history, and who asked for it.
struct Page {
   asker:   Asker,
   arrived: u64,
   body:    Vec<u8>,
}

static KEPT: LazyLock<Mutex<Kept>> = LazyLock::new(Mutex::default);
/// The requests for a page of history in flight.
static WAITING: Mutex<VecDeque<Asked>> = Mutex::new(VecDeque::new());
/// Counts the pages that arrived.
static ARRIVALS: AtomicU64 = AtomicU64::new(0);
/// Reads pages one after another.
/// `None` until its thread starts, which each page tries.
static READER: Mutex<Option<SyncSender<Page>>> = Mutex::new(None);

fn start_reader() -> Option<SyncSender<Page>> {
   let (sender, pages) = mpsc::sync_channel::<Page>(MOST_WAITING);
   std::thread::Builder::new()
      .name("sunbird-history".to_owned())
      .spawn(move || {
         for page in pages {
            let Page {
               asker,
               arrived,
               body,
            } = page;
            let messages = read(&body, |channel| {
               store::channel_guild_in(asker.database.as_deref()?, channel)
            });
            let mut kept = lock(&KEPT);
            for (id, message) in messages {
               kept.keep((asker.account, id), arrived, message);
            }
         }
      })
      .inspect_err(|err| log::warn!("history: {err}, a page stays unknown to plugins"))
      .ok()
      .map(|_| sender)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `method url` asks for a page of a channel's messages.
fn is_page(method: &str, url: &str) -> bool {
   method == "GET"
      && api_path(url.split('?').next().unwrap_or(url))
         .and_then(|path| path.strip_prefix("/channels/"))
         .and_then(|path| path.strip_suffix("/messages"))
         .is_some_and(|channel| channel.parse::<u64>().is_ok())
}

/// Whether `method url` can leave as a request for a page: it is one, or a
/// request hook that sees it may send it to one. Hooks keep the method.
fn may_be_page(method: &str, url: &str) -> bool {
   is_page(method, url)
      || method == "GET"
         && api_path(url).is_some_and(|path| !matching_request_hooks(method, path).is_empty())
}

/// Who asks for what may leave as a page of history with `method url`, taken
/// before the request hooks, which can hold it past a switch to another
/// account. `None` for any other request, which spares it reading who is in
/// front, and while the account is not known, since another account could be
/// told its messages.
pub fn asker(method: &str, url: &str) -> Option<Asker> {
   if !may_be_page(method, url) {
      return None;
   }
   let account = account::current_user()?;
   let database =
      phoenix_runtime::state().and_then(|state| store::database(&state.files_dir()).ok());
   Some(Asker { account, database })
}

/// Notes the request of `asker` as it goes out to `url`, if it still asks for
/// a page of history.
pub fn asked(id: i32, asker: Asker, method: &str, url: &str) {
   if !is_page(method, url) {
      return;
   }
   let mut waiting = lock(&WAITING);
   prune_expired(&mut waiting);
   if waiting.len() >= MOST_WAITING {
      waiting.pop_front();
   }
   waiting.push_back(Asked {
      id,
      asker,
      sent: Instant::now(),
      arrived: None,
   });
}

fn prune_expired(waiting: &mut VecDeque<Asked>) {
   while waiting
      .front()
      .is_some_and(|asked| asked.sent.elapsed() >= WAIT_TIMEOUT)
   {
      waiting.pop_front();
   }
}

pub fn waiting() -> bool {
   let mut waiting = lock(&WAITING);
   prune_expired(&mut waiting);
   !waiting.is_empty()
}

/// Notes that the reply to call `id` came, before hooks can hold it back.
pub fn arrived(id: i32) {
   if let Some(asked) = lock(&WAITING).iter_mut().find(|asked| asked.id == id) {
      asked.arrived = Some(ARRIVALS.fetch_add(1, Ordering::Relaxed));
   }
}

/// Keeps the messages in `body`, the reply to call `id` as Phoenix gets it.
pub fn answered(id: i32, body: &[u8]) {
   let mut waiting = lock(&WAITING);
   let found = waiting
      .iter()
      .position(|asked| asked.id == id)
      .and_then(|at| waiting.remove(at));
   drop(waiting);
   let Some(Asked { asker, arrived, .. }) = found else {
      return;
   };
   let arrived = arrived.unwrap_or_else(|| ARRIVALS.fetch_add(1, Ordering::Relaxed));
   let mut reader = lock(&READER);
   if reader.is_none() {
      *reader = start_reader();
   }
   if let Some(reader) = reader.as_ref() {
      let _ = reader.try_send(Page {
         asker,
         arrived,
         body: body.to_vec(),
      });
   }
}

/// The messages in a page `body`, with the guild of their channel, which the
/// API leaves out. An error is no list and has none.
fn read(body: &[u8], guild_of: impl Fn(u64) -> Option<u64>) -> Vec<(u64, Arc<str>)> {
   let Ok(Value::Array(page)) = serde_json::from_slice(body) else {
      return Vec::new();
   };
   let mut guilds = HashMap::new();
   page
      .into_iter()
      .filter_map(|mut message| {
         let fields = message.as_object_mut()?;
         let id = fields.get("id")?.as_str()?.parse().ok()?;
         let channel = fields.get("channel_id")?.as_str()?.parse().ok()?;
         if let Some(guild) = *guilds.entry(channel).or_insert_with(|| guild_of(channel)) {
            fields
               .entry("guild_id")
               .or_insert_with(|| Value::String(guild.to_string()));
         }
         Some((id, message.to_string().into()))
      })
      .collect()
}

/// Message `id` as the signed-in account fetched it, `None` when no page of
/// its had it.
pub fn message(id: u64) -> Option<Arc<str>> {
   let account = account::current_user()?;
   lock(&KEPT)
      .messages
      .get(&(account, id))
      .map(|(_, message)| Arc::clone(message))
}

#[cfg(test)]
mod tests {
   use phoenix_runtime::{
      discord::{
         RequestFilter,
         add_request_hook,
         remove_request_hook,
      },
      permissions::{
         Permission,
         Permissions,
      },
   };

   use super::{
      Kept,
      MOST,
      is_page,
      may_be_page,
      read,
   };

   #[test]
   fn only_pages_of_messages_are_kept() {
      let api = "https://discord.com/api/v9/channels/12/messages";
      assert!(is_page("GET", &format!("{api}?limit=50&before=9")));
      assert!(is_page("GET", api));
      for (method, url) in [
         ("POST", api.to_owned()),
         ("GET", format!("{api}/34")),
         ("GET", format!("{api}/pins")),
         ("GET", "https://discord.com/api/v9/channels/12".to_owned()),
         ("GET", "https://discord.com/api/v9/other/channels/12/messages".to_owned()),
         ("GET", "https://example.com/channels/12/messages".to_owned()),
      ] {
         assert!(!is_page(method, &url), "{method} {url}");
      }
   }

   #[test]
   fn only_expired_requests_leave_the_queue() {
      let now = super::Instant::now();
      let request = |id, sent| super::Asked {
         id,
         asker: super::Asker { account: 1, database: None },
         sent,
         arrived: None,
      };
      let mut queue = super::VecDeque::from([
         request(1, now - super::WAIT_TIMEOUT),
         request(2, now),
      ]);
      super::prune_expired(&mut queue);
      assert_eq!(queue.len(), 1);
      assert_eq!(queue[0].id, 2);
   }

   #[test]
   fn a_request_a_hook_can_send_to_a_page_may_be_one() {
      let api = "https://discord.com/api/v9";
      let hooked = format!("{api}/history-test/12");
      assert!(may_be_page("GET", &format!("{api}/channels/12/messages")));
      assert!(!may_be_page("GET", &hooked), "no hook sees it");
      let id = u64::MAX - 9;
      add_request_hook(
         id,
         "rewriter".to_owned(),
         RequestFilter {
            path_prefix: Some("/history-test/".to_owned()),
            ..RequestFilter::default()
         },
         Permissions::Declared([Permission::DiscordWrite].into()).into(),
      );
      let seen = may_be_page("GET", &hooked);
      let others = [
         may_be_page("POST", &hooked),
         may_be_page("GET", &format!("{api}/channels/12")),
         may_be_page("GET", "https://example.com/history-test/12"),
      ];
      remove_request_hook(id);
      assert!(seen);
      assert_eq!(others, [false; 3], "nothing makes these a page");
   }

   #[test]
   fn fetched_messages_get_the_guild_of_their_own_channel() {
      let page = br#"[{"id":"5","channel_id":"1","content":"hola"},
         {"id":"6","channel_id":"1","guild_id":"8"},{"id":"9","channel_id":"2"},{"id":"3"}]"#;
      let messages = read(page, |channel| (channel == 1).then_some(7));
      assert_eq!(messages.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [5, 6, 9]);
      let guild = |at: usize| {
         serde_json::from_str::<serde_json::Value>(&messages[at].1).unwrap()["guild_id"].clone()
      };
      assert_eq!([guild(0), guild(1), guild(2)], ["7".into(), "8".into(), serde_json::Value::Null]);
      assert_eq!(read(br#"{"message":"Missing Access"}"#, |_| None).len(), 0);
   }

   #[test]
   fn accounts_are_apart_and_the_oldest_messages_make_room() {
      let (me, other) = (40, 41);
      let mut kept = Kept::default();
      for id in 0..=MOST as u64 {
         kept.keep((me, id), 0, "{}".into());
      }
      kept.keep((me, 1), 2, "again".into());
      kept.keep((me, 1), 1, "a page hooks held back".into());
      assert_eq!(kept.messages.len(), MOST);
      assert_eq!(kept.messages.get(&(me, 0)), None);
      assert_eq!(kept.messages[&(me, 1)].1.as_ref(), "again");
      assert_eq!(kept.messages.get(&(other, 1)), None);
      // Fetched again, it is the newest and outlives the ones after it.
      kept.keep((other, 1), 3, "other".into());
      assert!(kept.messages.contains_key(&(me, 1)));
      assert_eq!(kept.messages[&(me, 1)].1.as_ref(), "again");
      assert_eq!(kept.messages[&(other, 1)].1.as_ref(), "other");
      assert_eq!(kept.messages.get(&(me, 2)), None);
   }
}
