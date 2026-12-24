//! What one connection to a Spacebar gateway needs besides its payloads fixed.

use std::sync::Arc;

use crate::{
   calls::Calls,
   leave::Leave,
   members::Members,
};

pub struct Session {
   leave:   Arc<Leave>,
   members: Arc<Members>,
   calls:   Calls,
}

/// What a frame from the server becomes.
#[derive(Default)]
pub struct Down {
   /// The frame to give Phoenix instead, which needs no other fix.
   pub frame: Option<Vec<u8>>,
   /// More frames for Phoenix after it.
   pub then:  Vec<Vec<u8>>,
}

impl Session {
   /// `held` sends a frame that had to wait, and `say` a payload of our own.
   pub fn new(
      held: impl Fn(Vec<u8>) + Send + Sync + 'static,
      say: impl Fn(Vec<u8>) + Send + Sync + 'static,
   ) -> Arc<Self> {
      Arc::new(Self {
         leave:   Leave::new(held),
         members: Members::new(say),
         calls:   Calls::default(),
      })
   }

   /// Phoenix to the server: whether `payload` goes now. Otherwise `update`,
   /// what it is sent as, goes later.
   #[must_use]
   pub fn up(&self, payload: &[u8], update: impl FnOnce() -> Vec<u8>) -> bool {
      self.members.up(payload);
      self.leave.up(payload, update)
   }

   /// Server to Phoenix.
   pub fn down(&self, frame: &[u8]) -> Down {
      self.leave.down(frame);
      self.members.down(frame);
      Down {
         frame: self.calls.timed(frame),
         then:  self.calls.follow(frame),
      }
   }
}
