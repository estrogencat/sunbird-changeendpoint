//! `phoenix.secrets`, small values in the system's own secret store.

use std::sync::Arc;

use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
};

use crate::{
   js::background::{
      Settlement,
      in_background,
   },
   permissions::Permissions,
   repos::plugin_name,
   secrets::{
      Call,
      MAX,
      Operation,
      holds,
   },
   update::Format,
};

/// `phoenix.secrets`, where each plugin reaches only its own.
pub fn secrets_object<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   permissions: &Arc<Permissions>,
) -> rquickjs::Result<Object<'js>> {
   let secrets = Object::new(ctx.clone())?;
   let owner = crate::secrets::owner(Format::Js, plugin);
   let plugin = plugin.to_owned();
   let permissions = Arc::clone(permissions);
   let run = move |ctx: Ctx<'js>, name: String, op: Operation| {
      if !plugin_name(&name) {
         return Err(Exception::throw_type(
            &ctx,
            "a secret's name is up to 64 letters, digits, - and _",
         ));
      }
      // A late promise job can still hold an old API. Each evaluation gets
      // a fresh grant, even when restoring the same source.
      if !super::granted(&ctx, &plugin).is_some_and(|now| Arc::ptr_eq(&now, &permissions)) {
         return Err(Exception::throw_message(&ctx, "the plugin was unloaded"));
      }
      let reading = matches!(op, Operation::Get);
      let call = Call::start(Arc::clone(&owner), name, op)
         .ok_or_else(|| Exception::throw_message(&ctx, "too many secrets calls at once"))?;
      in_background(&ctx, &plugin, move || {
         // The engine stays locked through evaluation and publication. On
         // rollback, unload removes this slot before the worker can claim it.
         match call.run(|| crate::engine().is_some()) {
            Ok(_) if !reading => Settlement::Unit(Ok(())),
            result => Settlement::Secret(result),
         }
      })
   };
   let get = run.clone();
   secrets.set(
      "get",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, name: String| {
         get(ctx, name, Operation::Get)
      })?,
   )?;
   let set = run.clone();
   secrets.set(
      "set",
      Function::new(
         ctx.clone(),
         move |ctx: Ctx<'js>, name: String, value: String| {
            if !holds(&value) {
               return Err(Exception::throw_range(
                  &ctx,
                  &format!("a secret is 1 to {MAX} bytes of text without NUL"),
               ));
            }
            set(ctx, name, Operation::Set(value))
         },
      )?,
   )?;
   secrets.set(
      "delete",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, name: String| {
         run(ctx, name, Operation::Delete)
      })?,
   )?;
   Ok(secrets)
}

#[cfg(test)]
mod tests {
   use phoenix_sigs::registry::GatewayRegistry;
   use rquickjs::Function;

   use super::*;
   use crate::js::{
      Engine,
      Registry,
   };

   #[test]
   fn takes_only_names_and_values_every_store_holds() {
      let engine = Engine::new(&GatewayRegistry::default()).unwrap();
      engine.with(|ctx| {
         let permissions = Arc::new(Permissions::Console);
         let registry = ctx.userdata::<Registry<'_>>().unwrap();
         registry
            .granted
            .borrow_mut()
            .insert("a.plugin".into(), Arc::clone(&permissions));
         let secrets = secrets_object(&ctx, "a.plugin", &permissions).unwrap();
         let throws = |code: &str| {
            let check =
               format!("(s) => {{ try {{ {code}; return false }} catch {{ return true }} }}");
            let check = ctx.eval::<Function<'_>, _>(check).unwrap();
            check.call::<_, bool>((secrets.clone(),)).unwrap()
         };
         assert!(!throws("s.set('code', 'x'.repeat(1024))"));
         for code in [
            "s.set('code', 'x'.repeat(1025))",
            "s.set('code', '')",
            "s.set('code', 'a\\0b')",
            "s.set('a \"b', 'x')",
            "s.get('../code')",
            "s.delete('')",
         ] {
            assert!(throws(code), "{code}");
         }
         registry
            .granted
            .borrow_mut()
            .insert("a.plugin".into(), Arc::new(Permissions::Console));
         assert!(throws("s.get('code')"));
      });
   }
}
