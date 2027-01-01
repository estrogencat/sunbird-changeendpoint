//! Services plugins offer each other, whichever runtime they run on.
//!
//! The broker decides who reaches what and hands each [`Delivery`] to the
//! receiving plugin's runtime once its own lock is free. A plugin takes part
//! through a [`Member`], and dropping that ends all it offered, listened to or
//! waited for.

use std::{
   collections::BTreeMap,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
      Weak,
   },
   time::Duration,
};

use semver::{
   Version,
   VersionReq,
};
use serde::de::IgnoredAny;

pub use crate::wasm::ipc_types::{
   Access,
   Service,
   Target,
};
use crate::wasm::{
   ipc_types::ServiceInfo,
   session::{
      TimerKey,
      exec,
   },
};

const PAYLOAD: usize = 256 << 10;
const NAME: usize = 128;
/// Services or subscriptions a plugin holds, and names in each of a service's
/// lists.
pub const ENTRIES: usize = 64;
/// Calls one plugin may leave unfinished at another.
const CALLS: usize = 32;
/// Events waiting on one plugin. Half of what the wasm executor queues for it,
/// so they never push out its other callbacks.
const EVENTS: usize = 128;
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TIMEOUT: Duration = Duration::from_mins(1);

#[derive(Clone, Debug, PartialEq, Eq, flub::Error)]
pub enum Error {
   #[error("invalid: {0}")]
   Invalid(String),
   #[error("not-found")]
   NotFound,
   #[error("version-mismatch")]
   VersionMismatch,
   #[error("already-exists")]
   AlreadyExists,
   #[error("limit-reached")]
   LimitReached,
   /// The provider stopped or dropped the call.
   #[error("unavailable")]
   Unavailable,
   #[error("cancelled")]
   Cancelled,
   #[error("timeout")]
   Timeout,
   /// The provider's own error.
   #[error("{0}")]
   Rejected(String),
}

/// The JSON a call came back with.
pub type Outcome = Result<String, Error>;
type Deliver = Arc<dyn Fn(Instance, Delivery) + Send + Sync>;

/// How a call ended, on its way to the caller.
#[derive(Debug)]
pub struct Answer {
   outcome:  Outcome,
   switches: u64,
   _slot:    Arc<Slot>,
}

/// One run of a plugin. Once its [`Member`] is gone it reaches nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instance(u64);

pub struct Member(Instance);

pub struct Registration {
   tag:     u32,
   service: Service,
   version: Version,
}

pub enum Delivery {
   Request {
      tag:     u32,
      caller:  String,
      method:  String,
      payload: String,
      reply:   Reply,
   },
   Event {
      tag:          u32,
      event:        String,
      payload:      Arc<str>,
      subscription: Weak<Subscription>,
      switches:     u64,
      /// Counts against [`EVENTS`] until the handler is done.
      slot:         Arc<()>,
   },
   /// Dropped before the handler runs, so a later change is told again.
   ServicesChanged(Arc<()>),
}

/// The provider's end of a call, which fails once dropped unanswered.
pub struct Reply {
   slot: Arc<Slot>,
}

/// Keeps a call counted against [`CALLS`]. Never dropped under the broker's
/// lock, which it takes.
#[derive(Debug)]
struct Slot(u64);

struct Plugin {
   name:          String,
   id:            String,
   deliver:       Deliver,
   services:      BTreeMap<u32, Registration>,
   subscriptions: BTreeMap<u32, Arc<Subscription>>,
   last_handle:   u32,
   watching:      bool,
   events:        Arc<()>,
   changed:       Arc<()>,
}

pub struct Subscription {
   tag:     u32,
   target:  Target,
   version: VersionReq,
   event:   String,
}

/// Kept until its [`Reply`] and [`Answer`] are gone. A call the caller gave up
/// on still counts while the provider works on it, and so does an answer the
/// caller has yet to get to.
struct Call {
   caller:       Instance,
   provider:     Instance,
   registration: u32,
   waiting:      Option<Waiting>,
}

struct Waiting {
   answer:   Box<dyn FnOnce(Answer) + Send>,
   switches: u64,
   timer:    TimerKey,
   slot:     Arc<Slot>,
}

struct Broker {
   last:     u64,
   plugins:  BTreeMap<Instance, Plugin>,
   calls:    BTreeMap<u64, Call>,
   /// Account switches so far, which outdate the events and answers queued
   /// before.
   switches: u64,
}

static BROKER: Mutex<Broker> = Mutex::new(Broker {
   last:     0,
   plugins:  BTreeMap::new(),
   calls:    BTreeMap::new(),
   switches: 0,
});

fn broker() -> MutexGuard<'static, Broker> {
   BROKER.lock().unwrap_or_else(PoisonError::into_inner)
}

type Outgoing = Vec<(Instance, Deliver, Delivery)>;

fn send(outgoing: Outgoing) {
   for (to, deliver, delivery) in outgoing {
      deliver(to, delivery);
   }
}

fn check_name(name: &str) -> Result<(), Error> {
   if name.len() > NAME {
      return Err(Error::LimitReached);
   }
   let valid = !name.is_empty()
      && name
         .bytes()
         .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
   valid
      .then_some(())
      .ok_or_else(|| Error::Invalid(format!("{name:?} is not a name of letters, digits and ._-")))
}

fn check_payload(json: &str) -> Result<(), Error> {
   if json.len() > PAYLOAD {
      return Err(Error::LimitReached);
   }
   serde_json::from_str::<IgnoredAny>(json)
      .map(|_| ())
      .map_err(|err| Error::Invalid(err.to_string()))
}

fn parse_version<T: std::str::FromStr<Err = semver::Error>>(version: &str) -> Result<T, Error> {
   if version.len() > NAME {
      return Err(Error::LimitReached);
   }
   version
      .parse()
      .map_err(|err: semver::Error| Error::Invalid(err.to_string()))
}

impl Service {
   fn allows(&self, id: &str) -> bool {
      match &self.access {
         Access::Public => true,
         Access::Restricted(ids) => ids.iter().any(|allowed| allowed == id),
      }
   }

   fn validate(&self) -> Result<Version, Error> {
      check_name(&self.name)?;
      let allowed = match &self.access {
         Access::Public => &[][..],
         Access::Restricted(ids) => ids.as_slice(),
      };
      for list in [self.methods.as_slice(), &self.events, allowed] {
         if list.len() > ENTRIES {
            return Err(Error::LimitReached);
         }
         list.iter().try_for_each(|name| check_name(name))?;
      }
      parse_version(&self.version)
   }
}

impl Target {
   fn requirement(&self) -> Result<VersionReq, Error> {
      check_name(&self.plugin)?;
      check_name(&self.service)?;
      parse_version(&self.version)
   }
}

impl Plugin {
   fn handle(&mut self) -> Result<u32, Error> {
      self.last_handle = self.last_handle.checked_add(1).ok_or(Error::LimitReached)?;
      Ok(self.last_handle)
   }
}

impl Broker {
   const fn next(&mut self) -> u64 {
      self.last += 1;
      self.last
   }

   /// Takes what waits on the calls that `ends` picks, so nothing else can
   /// answer them.
   fn end(&mut self, ends: impl Fn(&Call) -> bool) -> Vec<Waiting> {
      self
         .calls
         .values_mut()
         .filter(|call| ends(call))
         .filter_map(|call| call.waiting.take())
         .collect()
   }

   /// What tells every plugin watching that `service` came or went.
   fn changed(&self, service: &Service) -> Outgoing {
      self
         .plugins
         .iter()
         .filter(|(_, plugin)| {
            plugin.watching && service.allows(&plugin.id) && Arc::strong_count(&plugin.changed) == 1
         })
         .map(|(&to, plugin)| {
            let told = Delivery::ServicesChanged(Arc::clone(&plugin.changed));
            (to, Arc::clone(&plugin.deliver), told)
         })
         .collect()
   }
}

impl Member {
   /// `name` is what Sunbird calls the plugin. A plugin's next copy may join
   /// before its last one left, and another plugin may not take its `id`.
   pub fn join(
      name: &str,
      id: Option<&str>,
      deliver: impl Fn(Instance, Delivery) + Send + Sync + 'static,
   ) -> Result<Self, Error> {
      let id =
         id.ok_or_else(|| Error::Invalid("the ipc permission needs a plugin id".to_owned()))?;
      check_name(id)?;
      let mut broker = broker();
      if let Some(other) = broker
         .plugins
         .values()
         .find(|other| other.id == id && other.name != name)
      {
         return Err(Error::Invalid(format!(
            "{} already has the id {id}",
            other.name
         )));
      }
      let instance = Instance(broker.next());
      broker.plugins.insert(instance, Plugin {
         name:          name.to_owned(),
         id:            id.to_owned(),
         deliver:       Arc::new(deliver),
         services:      BTreeMap::new(),
         subscriptions: BTreeMap::new(),
         last_handle:   0,
         watching:      false,
         events:        Arc::default(),
         changed:       Arc::default(),
      });
      drop(broker);
      Ok(Self(instance))
   }

   pub const fn instance(&self) -> Instance {
      self.0
   }
}

impl Drop for Member {
   fn drop(&mut self) {
      let mut broker = broker();
      let gone = broker.plugins.remove(&self.0);
      let outgoing = gone
         .iter()
         .flat_map(|plugin| plugin.services.values())
         .flat_map(|offer| broker.changed(&offer.service))
         .collect();
      let ended = broker.end(|call| call.caller == self.0 || call.provider == self.0);
      drop(broker);
      for waiting in ended {
         waiting.end(Err(Error::Unavailable));
      }
      send(outgoing);
   }
}

impl Instance {
   /// Every service the plugin may use, with its provider's id.
   pub fn services(self) -> Vec<ServiceInfo> {
      let broker = broker();
      let Some(me) = broker.plugins.get(&self) else {
         return vec![];
      };
      let mut visible = Vec::new();
      for plugin in broker.plugins.values() {
         for Registration { service, .. } in plugin.services.values() {
            if service.allows(&me.id) {
               visible.push(ServiceInfo {
                  plugin:  plugin.id.clone(),
                  name:    service.name.clone(),
                  version: service.version.clone(),
                  methods: service.methods.clone(),
                  events:  service.events.clone(),
               });
            }
         }
      }
      drop(broker);
      visible
   }

   pub fn watch_services(self) {
      if let Some(plugin) = broker().plugins.get_mut(&self) {
         plugin.watching = true;
      }
   }

   pub fn register(self, tag: Option<u32>, service: Service) -> Result<u32, Error> {
      let version = service.validate()?;
      let mut broker = broker();
      let outgoing = broker.changed(&service);
      let plugin = broker.plugins.get_mut(&self).ok_or(Error::Unavailable)?;
      if plugin
         .services
         .values()
         .any(|o| o.service.name == service.name)
      {
         return Err(Error::AlreadyExists);
      }
      if plugin.services.len() >= ENTRIES {
         return Err(Error::LimitReached);
      }
      let id = plugin.handle()?;
      plugin.services.insert(id, Registration {
         tag: tag.unwrap_or(id),
         service,
         version,
      });
      drop(broker);
      send(outgoing);
      Ok(id)
   }

   pub fn unregister(self, registration: u32) {
      let mut broker = broker();
      let Some(offer) = broker
         .plugins
         .get_mut(&self)
         .and_then(|plugin| plugin.services.remove(&registration))
      else {
         return;
      };
      let outgoing = broker.changed(&offer.service);
      let ended = broker.end(|call| call.provider == self && call.registration == registration);
      drop(broker);
      for waiting in ended {
         waiting.end(Err(Error::Unavailable));
      }
      send(outgoing);
   }

   /// Outlives the provider, so it may come before the provider starts and
   /// holds across its restarts.
   pub fn subscribe(self, tag: Option<u32>, target: Target, event: String) -> Result<u32, Error> {
      check_name(&event)?;
      let version = target.requirement()?;
      let mut broker = broker();
      let plugin = broker.plugins.get_mut(&self).ok_or(Error::Unavailable)?;
      let id = plugin.handle()?;
      let subscriptions = &mut plugin.subscriptions;
      if subscriptions.len() >= ENTRIES {
         return Err(Error::LimitReached);
      }
      subscriptions.insert(
         id,
         Arc::new(Subscription {
            tag: tag.unwrap_or(id),
            target,
            version,
            event,
         }),
      );
      drop(broker);
      Ok(id)
   }

   pub fn unsubscribe(self, subscription: u32) {
      if let Some(plugin) = broker().plugins.get_mut(&self) {
         plugin.subscriptions.remove(&subscription);
      }
   }

   pub fn publish(self, registration: u32, event: &str, payload: String) -> Result<(), Error> {
      check_payload(&payload)?;
      let payload = Arc::<str>::from(payload);
      let broker = broker();
      let me = broker.plugins.get(&self).ok_or(Error::Unavailable)?;
      let offer = me
         .services
         .get(&registration)
         .filter(|offer| offer.service.events.iter().any(|known| known == event))
         .ok_or(Error::NotFound)?;
      let mut outgoing = Vec::new();
      for (&to, plugin) in &broker.plugins {
         for subscription in plugin.subscriptions.values() {
            let target = &subscription.target;
            if subscription.event != event
               || target.plugin != me.id
               || target.service != offer.service.name
               || !subscription.version.matches(&offer.version)
               || !offer.service.allows(&plugin.id)
            {
               continue;
            }
            if Arc::strong_count(&plugin.events) > EVENTS {
               log::warn!("[{}] {EVENTS} ipc events queued, dropped one", plugin.name);
               continue;
            }
            outgoing.push((to, Arc::clone(&plugin.deliver), Delivery::Event {
               tag:          subscription.tag,
               event:        event.to_owned(),
               payload:      Arc::clone(&payload),
               subscription: Arc::downgrade(subscription),
               switches:     broker.switches,
               slot:         Arc::clone(&plugin.events),
            }));
         }
      }
      drop(broker);
      send(outgoing);
      Ok(())
   }

   /// Hands `answer` the result within `timeout_ms`. Returns what
   /// [`cancel`] takes.
   pub fn call(
      self,
      target: &Target,
      method: String,
      payload: String,
      timeout_ms: Option<u32>,
      answer: impl FnOnce(Answer) + Send + 'static,
   ) -> Result<u64, Error> {
      check_payload(&payload)?;
      let version = target.requirement()?;
      let exec = exec().ok_or(Error::Unavailable)?;
      let mut broker = broker();
      let caller = broker
         .plugins
         .get(&self)
         .ok_or(Error::Unavailable)?
         .id
         .clone();
      // The newest copy of a plugin answers for its id.
      let (&provider, plugin) = broker
         .plugins
         .iter()
         .rfind(|(_, plugin)| plugin.id == target.plugin)
         .ok_or(Error::NotFound)?;
      let (&registration, offer) = plugin
         .services
         .iter()
         .find(|(_, offer)| offer.service.name == target.service && offer.service.allows(&caller))
         .ok_or(Error::NotFound)?;
      if !version.matches(&offer.version) {
         return Err(Error::VersionMismatch);
      }
      if !offer.service.methods.contains(&method) {
         return Err(Error::NotFound);
      }
      let unfinished = broker
         .calls
         .values()
         .filter(|call| call.caller == self && call.provider == provider)
         .count();
      if unfinished >= CALLS {
         return Err(Error::LimitReached);
      }
      let tag = offer.tag;
      let deliver = Arc::clone(&plugin.deliver);
      let id = broker.next();
      let timer = exec.after(
         timeout_ms
            .map_or(TIMEOUT, |ms| Duration::from_millis(ms.into()))
            .min(MAX_TIMEOUT),
         Box::new(move || settle(id, Err(Error::Timeout))),
      );
      let switches = broker.switches;
      let slot = Arc::new(Slot(id));
      broker.calls.insert(id, Call {
         caller: self,
         provider,
         registration,
         waiting: Some(Waiting {
            answer: Box::new(answer),
            switches,
            timer,
            slot: Arc::clone(&slot),
         }),
      });
      drop(broker);
      deliver(provider, Delivery::Request {
         tag,
         caller,
         method,
         payload,
         reply: Reply { slot },
      });
      Ok(id)
   }
}

pub fn cancel(call: u64) {
   settle(call, Err(Error::Cancelled));
}

/// Answers `call` unless something already did.
fn settle(call: u64, outcome: Outcome) {
   let waiting = broker()
      .calls
      .get_mut(&call)
      .and_then(|call| call.waiting.take());
   if let Some(waiting) = waiting {
      waiting.end(outcome);
   }
}

/// Ends what is under way for the account that left the front, before plugins
/// hear of the switch.
pub fn account_switched() {
   let mut broker = broker();
   broker.switches += 1;
   let ended = broker.end(|_| true);
   drop(broker);
   for waiting in ended {
      waiting.end(Err(Error::Cancelled));
   }
}

impl Waiting {
   fn end(self, outcome: Outcome) {
      if let Some(exec) = exec() {
         exec.cancel(self.timer);
      }
      (self.answer)(Answer {
         outcome,
         switches: self.switches,
         _slot: self.slot,
      });
   }
}

impl Answer {
   /// The outcome as the caller gets to it, which is no longer the one that
   /// was queued if the account changed since the call.
   pub fn take(self) -> Outcome {
      if broker().switches == self.switches {
         self.outcome
      } else {
         Err(Error::Cancelled)
      }
   }
}

impl Delivery {
   /// Whether it still matters by the time the plugin gets to it.
   pub fn due(&self) -> bool {
      let broker = broker();
      match self {
         Self::Request { reply, .. } => {
            broker
               .calls
               .get(&reply.slot.0)
               .is_some_and(|call| call.waiting.is_some())
         },
         Self::Event {
            subscription,
            switches,
            ..
         } => broker.switches == *switches && subscription.strong_count() != 0,
         Self::ServicesChanged(_) => true,
      }
   }
}

impl Reply {
   pub fn send(&self, outcome: Outcome) {
      settle(self.slot.0, match outcome {
         Ok(json) => check_payload(&json).map(|()| json),
         Err(Error::Rejected(message)) if message.len() > PAYLOAD => Err(Error::LimitReached),
         Err(err) => Err(err),
      });
   }
}

impl Drop for Reply {
   fn drop(&mut self) {
      settle(self.slot.0, Err(Error::Unavailable));
   }
}

impl Drop for Slot {
   fn drop(&mut self) {
      broker().calls.remove(&self.0);
   }
}

#[cfg(test)]
mod tests {
   use std::sync::mpsc::{
      self,
      Receiver,
   };

   use super::*;
   use crate::wasm::session::start_exec;

   /// The broker is one for the process, so tests of it take turns.
   static TURN: Mutex<()> = Mutex::new(());

   fn turn() -> MutexGuard<'static, ()> {
      let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
      start_exec().unwrap();
      turn
   }

   #[derive(Debug)]
   struct Answers(Receiver<Answer>);

   impl Answers {
      fn recv(&self) -> Result<Outcome, mpsc::RecvTimeoutError> {
         self
            .0
            .recv_timeout(Duration::from_secs(2))
            .map(Answer::take)
      }
   }

   struct Peer {
      _member: Member,
      id:      Instance,
      inbox:   Receiver<Delivery>,
   }

   impl Peer {
      fn new(id: &str) -> Self {
         let (tx, inbox) = mpsc::channel();
         let member = Member::join(id, Some(id), move |_, delivery| {
            let _ = tx.send(delivery);
         })
         .unwrap();
         Self {
            id: member.instance(),
            _member: member,
            inbox,
         }
      }

      fn offer(&self, version: &str, allowed: Option<&[&str]>) -> Result<u32, Error> {
         let service = Service {
            name:    "echo".into(),
            version: version.into(),
            access:  allowed.map_or(Access::Public, |ids| {
               Access::Restricted(ids.iter().map(|&id| id.into()).collect())
            }),
            methods: vec!["say".into()],
            events:  vec!["said".into()],
         };
         self.id.register(Some(7), service)
      }

      /// Calls `echo.say` of the plugin `a`.
      fn call(&self, version: &str, ms: Option<u32>) -> Result<(u64, Answers), Error> {
         let (tx, answer) = mpsc::channel();
         let id = self.id.call(
            &echo(version),
            "say".to_owned(),
            "[1]".to_owned(),
            ms,
            move |answer| {
               let _ = tx.send(answer);
            },
         )?;
         Ok((id, Answers(answer)))
      }

      fn listen(&self) -> u32 {
         self
            .id
            .subscribe(Some(3), echo("^1"), "said".into())
            .unwrap()
      }

      fn request(&self) -> Reply {
         match self.inbox.try_recv() {
            Ok(Delivery::Request { reply, .. }) => reply,
            _ => panic!("no request came"),
         }
      }

      fn events(&self) -> Vec<Delivery> {
         self.inbox.try_iter().collect()
      }
   }

   fn echo(version: &str) -> Target {
      Target {
         plugin:  "a".into(),
         service: "echo".into(),
         version: version.into(),
      }
   }

   #[test]
   fn only_a_fitting_version_and_an_allowed_plugin_reach_a_service() {
      let _turn = turn();
      let (a, b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
      assert_eq!(b.call("^1", None).unwrap_err(), Error::NotFound);
      let registration = a.offer("1.2.0", Some(&["b"])).unwrap();
      assert_eq!(a.offer("2.0.0", None), Err(Error::AlreadyExists));

      assert!(b.call("^1", None).is_ok());
      assert_eq!(b.call("^2", None).unwrap_err(), Error::VersionMismatch);
      assert_eq!(b.id.services().len(), 1);

      // It looks the same as no service at all.
      assert_eq!(c.call("^1", None).unwrap_err(), Error::NotFound);
      assert!(c.id.services().is_empty());
      c.listen();
      a.id.publish(registration, "said", "1".to_owned()).unwrap();
      assert!(c.events().is_empty());
   }

   #[test]
   fn a_call_ends_when_it_times_out_or_is_cancelled_or_a_side_leaves() {
      let _turn = turn();
      let (a, b) = (Peer::new("a"), Peer::new("b"));
      a.offer("1.0.0", None).unwrap();

      let (_, answer) = b.call("^1", Some(1)).unwrap();
      assert_eq!(answer.recv(), Ok(Err(Error::Timeout)));
      // The provider doesn't start on what nobody waits for.
      assert!(!a.inbox.recv().unwrap().due());

      let (id, answer) = b.call("^1", None).unwrap();
      cancel(id);
      assert_eq!(answer.recv(), Ok(Err(Error::Cancelled)));
      a.request().send(Ok("1".to_owned()));
      assert_eq!(answer.recv(), Err(mpsc::RecvTimeoutError::Disconnected));

      let (_, answer) = b.call("^1", None).unwrap();
      drop(a.request());
      assert_eq!(answer.recv(), Ok(Err(Error::Unavailable)));

      let (_, answer) = b.call("^1", None).unwrap();
      a.request().send(Ok("not json".to_owned()));
      assert!(matches!(answer.recv(), Ok(Err(Error::Invalid(_)))));

      let (_, answer) = b.call("^1", None).unwrap();
      a.request()
         .send(Err(Error::Rejected("x".repeat(PAYLOAD + 1))));
      assert_eq!(answer.recv(), Ok(Err(Error::LimitReached)));

      let (_, answer) = b.call("^1", None).unwrap();
      drop(a);
      assert_eq!(answer.recv(), Ok(Err(Error::Unavailable)));
      assert_eq!(b.call("^1", None).unwrap_err(), Error::NotFound);
   }

   #[test]
   fn unfinished_calls_and_unread_answers_are_bounded() {
      let _turn = turn();
      let (a, b) = (Peer::new("a"), Peer::new("b"));
      a.offer("1.0.0", None).unwrap();
      for _ in 0..CALLS {
         cancel(b.call("^1", None).unwrap().0);
      }
      assert_eq!(b.call("^1", None).unwrap_err(), Error::LimitReached);
      drop(a.inbox.try_iter().collect::<Vec<_>>());

      let mut answers = Vec::new();
      for _ in 0..CALLS {
         answers.push(b.call("^1", None).unwrap().1);
         a.request().send(Ok("1".to_owned()));
      }
      assert_eq!(b.call("^1", None).unwrap_err(), Error::LimitReached);
      assert_eq!(answers[0].recv(), Ok(Ok("1".to_owned())));
      assert!(b.call("^1", None).is_ok());
   }

   #[test]
   fn a_subscription_outlives_its_provider_and_drops_what_overflows() {
      let _turn = turn();
      let b = Peer::new("b");
      let subscription = b.listen();
      for _ in 0..2 {
         let a = Peer::new("a");
         let registration = a.offer("1.0.0", None).unwrap();
         for _ in 0..=EVENTS {
            a.id.publish(registration, "said", "1".to_owned()).unwrap();
         }
         assert_eq!(b.events().len(), EVENTS);
      }

      b.id.unsubscribe(subscription);
      let a = Peer::new("a");
      let registration = a.offer("1.0.0", None).unwrap();
      let publish = |event, payload: String| a.id.publish(registration, event, payload);
      publish("said", "1".to_owned()).unwrap();
      assert!(b.events().is_empty());
      assert_eq!(publish("other", "1".to_owned()), Err(Error::NotFound));
      assert_eq!(
         publish("said", " ".repeat(PAYLOAD + 1)),
         Err(Error::LimitReached)
      );
   }

   #[test]
   fn a_watcher_is_told_once_until_it_looks() {
      let _turn = turn();
      let (b, c) = (Peer::new("b"), Peer::new("c"));
      b.id.watch_services();
      c.id.watch_services();
      let a = Peer::new("a");
      let registration = a.offer("1.0.0", Some(&["b"])).unwrap();
      a.id.unregister(registration);
      assert_eq!(b.events().len(), 1);

      a.offer("1.0.0", Some(&["b"])).unwrap();
      assert_eq!(b.events().len(), 1);
      drop(a);
      assert_eq!(b.events().len(), 1);
      assert!(c.events().is_empty());
   }

   #[test]
   fn an_account_switch_ends_calls_and_outdates_queued_events() {
      let _turn = turn();
      let (a, b) = (Peer::new("a"), Peer::new("b"));
      let registration = a.offer("1.0.0", None).unwrap();
      b.listen();
      let publish = || {
         a.id.publish(registration, "said", "1".to_owned()).unwrap();
      };
      publish();
      let (_, answer) = b.call("^1", None).unwrap();
      account_switched();
      publish();

      assert_eq!(answer.recv(), Ok(Err(Error::Cancelled)));
      assert!(!a.inbox.recv().unwrap().due());
      let due = b.events().iter().map(Delivery::due).collect::<Vec<_>>();
      assert_eq!(due, [false, true]);

      // An answer given before the switch, which the caller gets to after it.
      let (_, answer) = b.call("^1", None).unwrap();
      a.request().send(Ok("1".to_owned()));
      account_switched();
      assert_eq!(answer.recv(), Ok(Err(Error::Cancelled)));
   }

   #[test]
   fn what_is_queued_goes_with_its_registration_or_subscription() {
      let _turn = turn();
      let (a, b) = (Peer::new("a"), Peer::new("b"));
      let registration = a.offer("1.0.0", None).unwrap();
      let subscription = b.listen();
      a.id.publish(registration, "said", "1".to_owned()).unwrap();
      let (_, answer) = b.call("^1", None).unwrap();
      b.id.unsubscribe(subscription);
      a.id.unregister(registration);

      assert!(!b.inbox.recv().unwrap().due());
      let request = a.inbox.recv().unwrap();
      assert!(!request.due());
      assert_eq!(answer.0.try_recv().unwrap().take(), Err(Error::Unavailable));
   }

   #[test]
   fn the_newest_copy_of_a_plugin_answers() {
      let _turn = turn();
      let (old, b) = (Peer::new("a"), Peer::new("b"));
      old.offer("1.0.0", None).unwrap();
      let new = Peer::new("a");
      new.offer("1.0.0", None).unwrap();
      let (_, answer) = b.call("^1", None).unwrap();
      drop(old);
      new.request().send(Ok("1".to_owned()));
      assert_eq!(answer.recv(), Ok(Ok("1".to_owned())));
   }
}
