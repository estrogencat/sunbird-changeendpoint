//! `phoenix.commands` on desktop: the commands [`crate::commands`] lists in
//! Discord's `/` list, and running them when picked or typed out.

use phoenix_runtime::{
   CommandOutcome,
   arguments::{
      Input,
      Parameter,
   },
   js::{
      commands::{
         arguments_of,
         options_object,
         parameters,
      },
      restart_budget,
   },
};
use rquickjs::{
   Array,
   CatchResultExt,
   Ctx,
   Exception,
   Function,
   Object,
   Value,
};

use crate::{
   commands::{
      self,
      Entry,
   },
   discord,
   js::{
      Desktop,
      ui,
   },
};

pub fn object<'js>(ctx: &Ctx<'js>, plugin: &str) -> rquickjs::Result<Object<'js>> {
   let object = Object::new(ctx.clone())?;
   let owner = plugin.to_owned();
   object.set(
      "register",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, options: Object<'js>| {
         let name = options
            .get::<_, Option<String>>("name")?
            .map(|name| name.trim_start_matches('/').to_lowercase())
            .filter(|name| !name.is_empty() && !name.contains(char::is_whitespace));
         let execute = options.get::<_, Option<Function<'js>>>("execute")?;
         let (Some(name), Some(execute)) = (name, execute) else {
            return Err(Exception::throw_type(
               &ctx,
               "commands.register({name, execute}) expected, with a name without spaces",
            ));
         };
         let description = options
            .get::<_, Option<String>>("description")?
            .unwrap_or_default();
         let parameters = parameters(&ctx, &options)?;
         let registry = ctx
            .userdata::<Desktop<'js>>()
            .ok_or_else(|| Exception::throw_internal(&ctx, "no registry"))?;
         registry
            .commands
            .borrow_mut()
            .insert(name.clone(), Registered {
               plugin: owner.clone(),
               description,
               parameters,
               execute: execute.clone(),
            });
         sync(&registry);
         drop(registry);
         Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            let Some(registry) = ctx.userdata::<Desktop<'js>>() else {
               return;
            };
            let mut registered = registry.commands.borrow_mut();
            if registered
               .get(&name)
               .is_some_and(|current| current.execute == execute)
            {
               registered.remove(&name);
               drop(registered);
               sync(&registry);
            }
         })
      })?,
   )?;
   object.set(
      "list",
      Function::new(ctx.clone(), |ctx: Ctx<'js>| {
         let list = Array::new(ctx.clone())?;
         for (at, entry) in commands::entries().into_iter().enumerate() {
            let info = Object::new(ctx.clone())?;
            info.set("name", entry.name)?;
            info.set("description", entry.description)?;
            info.set("plugin", entry.plugin)?;
            list.set(at, info)?;
         }
         Ok::<_, rquickjs::Error>(list)
      })?,
   )?;
   Ok(object)
}

/// A `phoenix.commands.register` call still in effect.
pub struct Registered<'js> {
   pub plugin:      String,
   pub description: String,
   /// The declared `options`, or `None` for a command taking the text after
   /// its name.
   pub parameters:  Option<Vec<Parameter>>,
   pub execute:     Function<'js>,
}

fn sync(registry: &Desktop<'_>) {
   let mut entries = registry
      .commands
      .borrow()
      .iter()
      .map(|(name, registered)| {
         Entry {
            name:        name.clone(),
            description: registered.description.clone(),
            plugin:      registered.plugin.clone(),
            parameters:  registered.parameters.clone().unwrap_or_default(),
         }
      })
      .collect::<Vec<_>>();
   entries.sort_by(|left, right| left.name.cmp(&right.name));
   commands::sync(entries);
}

pub fn unload(registry: &Desktop<'_>, plugin: &str) {
   let mut registered = registry.commands.borrow_mut();
   let before = registered.len();
   registered.retain(|_, command| command.plugin != plugin);
   let changed = registered.len() != before;
   drop(registered);
   if changed {
      sync(registry);
   }
}

/// What a command's `execute` asked to send.
pub enum Outcome {
   /// No plugin registered the name.
   Unknown,
   Nothing,
   Send(String),
}

/// The command `text` types out, like `/name args`.
pub fn typed(text: &str) -> Option<(&str, &str)> {
   let rest = text.strip_prefix('/')?;
   let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
   Some((name, args.trim()))
}

/// Runs the command `name` with `input` for a message to `channel`.
pub fn run(ctx: &Ctx<'_>, name: &str, input: Input<'_>, channel: &str) -> Outcome {
   let Some(registry) = ctx.userdata::<Desktop<'_>>() else {
      return Outcome::Unknown;
   };
   let Some((plugin, execute, parameters)) = registry
      .commands
      .borrow()
      .get(&name.to_lowercase())
      .map(|command| {
         (
            command.plugin.clone(),
            command.execute.clone(),
            command.parameters.clone(),
         )
      })
   else {
      if name.eq_ignore_ascii_case(phoenix_runtime::debug::COMMAND) {
         let channel = channel.to_owned();
         std::thread::spawn(move || phoenix_runtime::debug::send(&channel));
         return Outcome::Nothing;
      }
      return Outcome::Unknown;
   };
   drop(registry);
   let (args, arguments) = match arguments_of(parameters.as_deref(), input) {
      Ok(parsed) => parsed,
      Err(why) => {
         phoenix_runtime::toast(&format!("/{name}: {why}"));
         return Outcome::Nothing;
      },
   };
   let Ok(context) = ui::send_context(ctx, channel) else {
      return Outcome::Nothing;
   };
   if let Some(arguments) = arguments {
      let options = options_object(ctx, &arguments);
      if let Err(err) = options.and_then(|options| context.set("options", options)) {
         log::error!("[{plugin}] /{name}: {err}");
         return Outcome::Nothing;
      }
   }
   restart_budget(ctx);
   let result = match execute
      .call::<_, Value<'_>>((args.as_str(), context))
      .catch(ctx)
   {
      Ok(result) => result,
      Err(err) => {
         log::error!("[{plugin}] /{name}: {err}");
         return Outcome::Nothing;
      },
   };
   if result.is_promise() {
      return Outcome::Nothing;
   }
   let outgoing = match result.as_object() {
      Some(object) if !result.is_string() => {
         object.get::<_, Option<String>>("content").ok().flatten()
      },
      _ => result.as_string().and_then(|text| text.to_string().ok()),
   };
   outgoing
      .filter(|text| !text.is_empty())
      .map_or(Outcome::Nothing, Outcome::Send)
}

/// Runs the JS or else the wasm command `name` with `input`.
pub fn run_any(ctx: Option<&Ctx<'_>>, name: &str, input: Input<'_>, channel: &str) -> Outcome {
   let js = ctx.map_or(Outcome::Unknown, |ctx| {
      run(ctx, name, input.clone(), channel)
   });
   let Outcome::Unknown = js else {
      return js;
   };
   match phoenix_runtime::wasm::commands::run(name, input, channel.parse().ok()) {
      Some(CommandOutcome::Send(text)) => Outcome::Send(text),
      Some(CommandOutcome::Nothing) => Outcome::Nothing,
      None => Outcome::Unknown,
   }
}

/// Runs a command picked from Discord's list, then sends what it returns
/// through the `onSend` hooks as the user's message.
pub fn run_and_send(name: &str, input: Input<'_>, channel: &str) {
   let outcome = match phoenix_runtime::engine() {
      Some(engine) => engine.with(|ctx| run_any(Some(&ctx), name, input, channel)),
      None => run_any(None, name, input, channel),
   };
   let Outcome::Send(text) = outcome else {
      return;
   };
   let text = match phoenix_runtime::engine() {
      Some(engine) => engine.with(|ctx| ui::intercept_text(&ctx, channel, text)),
      None => Some(text),
   };
   let Some(text) = text.and_then(|text| phoenix_runtime::wasm_on_send(text, Some(channel))) else {
      return;
   };
   let Ok(body) = serde_json::to_vec(&Message { content: &text }) else {
      return;
   };
   let headers = vec![("Content-Type".to_owned(), "application/json".to_owned())];
   if let Err(err) = discord::send(
      "POST",
      &format!("/channels/{channel}/messages"),
      headers,
      body,
   ) {
      log::error!("/{name}: {err}");
   }
}

#[derive(serde::Serialize)]
struct Message<'a> {
   content: &'a str,
}
