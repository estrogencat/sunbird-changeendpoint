//! Small values in the system's own secret store, the ones `phoenix.secrets`
//! gives JS plugins.

use std::sync::Arc;

use wasmtime::component::{
   Accessor,
   HasSelf,
};

use super::{
   Guest,
   bindings::sunbird::plugin::secrets::{
      self,
      SecretError as Error,
   },
   session::off_thread,
};
use crate::{
   platform::SecretError,
   repos::plugin_name,
   secrets::{
      Call,
      Operation,
      holds,
   },
};

impl secrets::Host for Guest {}

impl<T: Send> secrets::HostWithStore<T> for HasSelf<Guest> {
   async fn get(accessor: &Accessor<T, Self>, name: String) -> Result<Option<String>, Error> {
      ask(accessor, name, Operation::Get).await
   }

   async fn set(accessor: &Accessor<T, Self>, name: String, value: String) -> Result<(), Error> {
      if !holds(&value) {
         return Err(Error::BadValue);
      }
      ask(accessor, name, Operation::Set(value)).await.map(drop)
   }

   async fn delete(accessor: &Accessor<T, Self>, name: String) -> Result<(), Error> {
      ask(accessor, name, Operation::Delete).await.map(drop)
   }
}

// `init` can await a read, but waiting for it to finish before writing
// would deadlock. A blocking hook cannot wait for the user at all.
const fn allowed(op: &Operation, blocking: bool, init: Option<&Result<(), String>>) -> bool {
   !blocking
      && match init {
         None => matches!(op, Operation::Get),
         Some(result) => result.is_ok(),
      }
}

async fn ask<T: Send>(
   accessor: &Accessor<T, HasSelf<Guest>>,
   name: String,
   op: Operation,
) -> Result<Option<String>, Error> {
   if !plugin_name(&name) {
      return Err(Error::BadName);
   }
   let (plugin, session, call) = accessor.with(|mut access| {
      let guest = access.get();
      if !allowed(&op, guest.blocking, guest.init.as_ref()) {
         return Err(Error::Refused);
      }
      let owner = guest.secret_owner.clone().ok_or(Error::Refused)?;
      let call = Call::start(owner, name, op).ok_or(Error::Busy)?;
      Ok((Arc::clone(&guest.plugin), guest.session.clone(), call))
   })?;
   let done = off_thread(&plugin, move || {
      call.run(|| {
         let Some(session) = session.upgrade() else {
            return false;
         };
         session
            .plugin
            .upgrade()
            .and_then(|plugin| plugin.session())
            .is_some_and(|now| Arc::ptr_eq(&now, &session))
      })
   })
   .await
   .ok_or(Error::Refused)?;
   done.map_err(|err| {
      match err {
         SecretError::NotOnThisPlatform => Error::NotOnThisPlatform,
         SecretError::Failed(_) => Error::Refused,
      }
   })
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn init_can_read_but_only_started_plugins_can_write() {
      assert!(allowed(&Operation::Get, false, None));
      assert!(!allowed(&Operation::Get, true, Some(&Ok(()))));
      for change in [Operation::Set("new".into()), Operation::Delete] {
         assert!(!allowed(&change, false, None));
         assert!(!allowed(&change, false, Some(&Err("failed".into()))));
         assert!(allowed(&change, false, Some(&Ok(()))));
      }
   }
}
