//! `phoenix.ipc` for components.

use std::sync::Weak;

use futures::channel::oneshot;
use wasmtime::component::{
   Accessor,
   HasSelf,
   Resource,
};

use crate::{
   ipc::{
      self,
      Delivery,
      Error,
      Instance,
      Member,
      Registration,
      Subscription,
   },
   wasm::{
      Guest,
      bindings::sunbird::plugin::ipc as wit,
      session::Session,
   },
};

/// Cancels a call whose guest stopped waiting.
struct Waiting(u64);

impl Drop for Waiting {
   fn drop(&mut self) {
      ipc::cancel(self.0);
   }
}

impl From<Error> for wit::IpcError {
   fn from(err: Error) -> Self {
      match err {
         Error::Invalid(why) => Self::Invalid(why),
         Error::NotFound => Self::NotFound,
         Error::VersionMismatch => Self::VersionMismatch,
         Error::AlreadyExists => Self::AlreadyExists,
         Error::LimitReached => Self::LimitReached,
         Error::Unavailable => Self::Unavailable,
         Error::Cancelled => Self::Cancelled,
         Error::Timeout => Self::Timeout,
         Error::Rejected(message) => Self::Rejected(message),
      }
   }
}

/// Queues what the broker sends a component for its `ipc-handler`.
pub(super) fn deliver(session: &Weak<Session>, delivery: Delivery) {
   let Some(session) = session.upgrade() else {
      return;
   };
   session.run(Box::new(move |accessor, exports| {
      Box::pin(async move {
         let Some(handler) = exports.ipc.as_ref().filter(|_| delivery.due()) else {
            return Ok(());
         };
         match delivery {
            Delivery::Request {
               tag,
               caller,
               method,
               payload,
               reply,
            } => {
               let answer = handler
                  .call_on_request(accessor, tag, caller, method, payload)
                  .await?;
               reply.send(answer.map_err(Error::Rejected));
            },
            Delivery::Event {
               tag,
               event,
               payload,
               slot: _slot,
               ..
            } => {
               handler
                  .call_on_event(accessor, tag, event, payload.to_string())
                  .await?;
            },
            Delivery::ServicesChanged(pending) => {
               drop(pending);
               handler.call_on_services_changed(accessor).await?;
            },
         }
         Ok(())
      })
   }));
}

impl Guest {
   fn instance(&self) -> Result<Instance, Error> {
      self
         .ipc
         .as_ref()
         .map(Member::instance)
         .ok_or(Error::Unavailable)
   }
}

// The broker owns the entries and allocates handles for this instance.
// Wasmtime tracks ownership and borrowing of those handles in the guest.
impl wit::Host for Guest {
   fn register(
      &mut self,
      tag: u32,
      service: wit::Service,
   ) -> Result<Resource<Registration>, wit::IpcError> {
      self
         .instance()?
         .register(Some(tag), service)
         .map(Resource::new_own)
         .map_err(Into::into)
   }

   fn services(&mut self) -> Vec<wit::ServiceInfo> {
      self
         .instance()
         .map_or_else(|_| Vec::new(), Instance::services)
   }

   fn watch_services(&mut self) {
      if let Ok(instance) = self.instance() {
         instance.watch_services();
      }
   }

   fn subscribe(
      &mut self,
      tag: u32,
      target: wit::Target,
      event: String,
   ) -> Result<Resource<Subscription>, wit::IpcError> {
      self
         .instance()?
         .subscribe(Some(tag), target, event)
         .map(Resource::new_own)
         .map_err(Into::into)
   }
}

impl wit::HostRegistration for Guest {
   fn publish(
      &mut self,
      registration: Resource<Registration>,
      event: String,
      payload: String,
   ) -> Result<(), wit::IpcError> {
      Ok(self
         .instance()?
         .publish(registration.rep(), &event, payload)?)
   }

   fn drop(&mut self, registration: Resource<Registration>) -> wasmtime::Result<()> {
      if let Ok(instance) = self.instance() {
         instance.unregister(registration.rep());
      }
      Ok(())
   }
}

impl wit::HostSubscription for Guest {
   fn drop(&mut self, subscription: Resource<Subscription>) -> wasmtime::Result<()> {
      if let Ok(instance) = self.instance() {
         instance.unsubscribe(subscription.rep());
      }
      Ok(())
   }
}

impl<T: Send> wit::HostWithStore<T> for HasSelf<Guest> {
   async fn call(
      accessor: &Accessor<T, Self>,
      target: wit::Target,
      method: String,
      payload: String,
      timeout_ms: Option<u32>,
   ) -> Result<String, wit::IpcError> {
      let caller = accessor.with(|mut access| access.get().instance())?;
      let (tx, rx) = oneshot::channel();
      let _waiting = Waiting(
         caller.call(&target, method, payload, timeout_ms, move |answer| {
            let _ = tx.send(answer);
         })?,
      );
      Ok(rx.await.map_err(|_| Error::Unavailable)?.take()?)
   }
}
