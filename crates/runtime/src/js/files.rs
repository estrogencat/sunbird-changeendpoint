//! Plugin file dialogs, with separate grants for picking and saving.

use std::sync::Arc;

use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
   Value,
};

use crate::{
   js::{
      background::{
         Settlement,
         in_background,
      },
      http::bytes_of,
   },
   permissions::{
      Permission,
      Permissions,
   },
   wasm::files::{
      Asking,
      MOBILE_LIMIT,
      download,
      pick,
      save_bytes,
   },
};

fn reserve(ctx: &Ctx<'_>) -> rquickjs::Result<Asking> {
   Asking::start().ok_or_else(|| Exception::throw_message(ctx, "a file dialog is open already"))
}

fn dialog<'js>(
   asking: Asking,
   ctx: &Ctx<'js>,
   owner: &str,
   grant: &Arc<Permissions>,
   run: impl FnOnce(&str, &dyn Fn() -> bool) -> Settlement + Send + 'static,
) -> rquickjs::Result<rquickjs::Promise<'js>> {
   let plugin = owner.to_owned();
   let grant = Arc::clone(grant);
   in_background(ctx, owner, move || {
      let _asking = asking;
      // Each evaluation has a fresh grant, including a reload of the same plugin.
      run(&plugin, &|| {
         crate::engine().is_some_and(|engine| {
            engine.context.with(|ctx| {
               super::granted(&ctx, &plugin).is_some_and(|now| Arc::ptr_eq(&now, &grant))
            })
         })
      })
   })
}

pub fn add_file_api<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   api: &Object<'js>,
   permissions: &Arc<Permissions>,
) -> rquickjs::Result<()> {
   if permissions.allows(Permission::FilePicker) {
      let owner = plugin.to_owned();
      let grant = Arc::clone(permissions);
      api.set("pickFile", Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
         dialog(reserve(&ctx)?, &ctx, &owner, &grant, |name, active| {
            Settlement::Picked(pick(name, active)
               .map_err(|_| "could not read the selected file (16 MiB limit)"))
         })
      })?)?;
   }
   if !permissions.allows(Permission::Files) {
      return Ok(());
   }
   let files = Object::new(ctx.clone())?;
   let owner = plugin.to_owned();
   let grant = Arc::clone(permissions);
   files.set(
      "saveToDownloads",
      Function::new(
         ctx.clone(),
         move |ctx: Ctx<'js>, suggested: String, data: rquickjs::TypedArray<'js, u8>| {
            let asking = reserve(&ctx)?;
            // SAFETY: copied before any JS can write to or detach the buffer.
            let bytes = unsafe { data.as_bytes() }
               .filter(|bytes| bytes.len() <= MOBILE_LIMIT)
               .ok_or_else(|| Exception::throw_range(&ctx, "expected up to 16 MiB"))?
               .to_vec();
            dialog(asking, &ctx, &owner, &grant, move |name, active| {
               let saved = download(name, &suggested, &bytes, active);
               Settlement::Saved(saved.map_err(|_| "could not save to Downloads"))
            })
         },
      )?,
   )?;
   let owner = plugin.to_owned();
   files.set(
      "saveAs",
      Function::new(
         ctx.clone(),
         move |ctx: Ctx<'js>, suggested: String, data: Value<'js>| {
            let asking = reserve(&ctx)?;
            let text = data.as_string().map(rquickjs::String::to_string);
            let bytes = match text.transpose()? {
               Some(text) => text.into_bytes(),
               None => {
                  bytes_of(&data).ok_or_else(|| {
                     Exception::throw_type(&ctx, "saveAs takes a string or a Uint8Array")
                  })?
               },
            };
            if bytes.len() > crate::fetch::LIMIT {
               return Err(Exception::throw_message(
                  &ctx,
                  "saveAs data exceeds the 64 MiB limit",
               ));
            }
            in_background(&ctx, &owner, move || {
               let _asking = asking;
               Settlement::Saved(save_bytes(&suggested, &bytes))
            })
         },
      )?,
   )?;
   api.set("files", files)
}
