//! `commands.register`: slash commands registered by wasm plugins, dispatched
//! through `commands-handler.run`.

use std::{
   sync::{
      Mutex,
      Weak,
      mpsc,
   },
   time::Duration,
};

use wasmtime::component::Resource;

use crate::{
   CommandOutcome,
   CommandRefusal,
   IconSpec,
   WasmCommand,
   wasm::{
      Guest,
      bindings::{
         exports::sunbird::plugin::commands_handler,
         sunbird::plugin::{
            commands,
            types::{
               Icon,
               Place,
            },
         },
      },
      imports::{
         icon_uri,
         next_id,
      },
      lock,
      session::Session,
   },
};

/// How long a slash command caller waits for the plugin's async `run` export.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

struct Registered {
   command: WasmCommand,
   session: Weak<Session>,
   tag:     u32,
}

static COMMANDS: Mutex<Vec<Registered>> = Mutex::new(Vec::new());

/// A registered slash command, removed when the guest drops its handle.
pub struct Command(u64);

impl Drop for Command {
   fn drop(&mut self) {
      let removed = {
         let mut commands = lock(&COMMANDS);
         commands
            .iter()
            .position(|entry| entry.command.id == self.0)
            .map(|at| commands.remove(at))
      };
      if removed.is_some()
         && let Some(platform) = crate::platform()
      {
         platform.command_removed(self.0);
      }
   }
}

impl commands::Host for Guest {
   fn register(
      &mut self,
      tag: u32,
      name: String,
      description: String,
      icon: Option<Icon>,
   ) -> Result<Resource<Command>, commands::CommandError> {
      self.register_command(tag, &name, description, icon)
   }
}

impl commands::HostCommand for Guest {
   fn drop(&mut self, command: Resource<Command>) -> wasmtime::Result<()> {
      self.table.delete(command)?;
      Ok(())
   }
}

fn normalize_name(name: &str) -> Option<String> {
   let clean = name.trim().trim_start_matches('/').to_lowercase();
   (!clean.is_empty() && !clean.contains(char::is_whitespace)).then_some(clean)
}

impl Guest {
   pub(crate) fn register_command(
      &mut self,
      tag: u32,
      name: &str,
      description: String,
      icon: Option<Icon>,
   ) -> Result<Resource<Command>, commands::CommandError> {
      let platform = crate::platform().ok_or(commands::CommandError::NotOnThisPlatform)?;
      let name = normalize_name(name)
         .filter(|name| name != crate::debug::COMMAND)
         .ok_or(commands::CommandError::Taken)?;
      let icon = icon
         .filter(|icon| icon_uri(icon).is_none_or(|uri| self.plugin.permissions.image(uri)))
         .map(IconSpec::from);
      let id = next_id();
      let command = WasmCommand {
         id,
         name,
         description,
         icon,
         plugin: self.plugin.name.clone(),
      };
      {
         let mut commands = lock(&COMMANDS);
         if commands.iter().any(|entry| entry.command.name == command.name) {
            return Err(commands::CommandError::Taken);
         }
         platform.command_added(&command).map_err(|err| {
            match err {
               CommandRefusal::NotOnThisPlatform => commands::CommandError::NotOnThisPlatform,
               CommandRefusal::Taken => commands::CommandError::Taken,
            }
         })?;
         commands.push(Registered {
            command,
            session: self.session.clone(),
            tag,
         });
      }
      self.table.push(Command(id)).map_err(|_| {
         let mut commands = lock(&COMMANDS);
         commands.retain(|entry| entry.command.id != id);
         drop(commands);
         platform.command_removed(id);
         commands::CommandError::NotOnThisPlatform
      })
   }
}

/// Whether any wasm plugin currently holds a registered slash command.
#[must_use]
pub fn has_commands() -> bool {
   !lock(&COMMANDS).is_empty()
}

/// Runs the wasm slash command `name` with `args` in `channel`, toasting its
/// reply. Returns `None` when no wasm plugin registered `name`.
#[must_use]
pub fn run(name: &str, args: &str, channel: Option<u64>) -> Option<CommandOutcome> {
   let clean = normalize_name(name)?;
   let (session, tag) = lock(&COMMANDS)
      .iter()
      .find(|entry| entry.command.name == clean)
      .and_then(|entry| Some((entry.session.upgrade()?, entry.tag)))?;
   let args = args.to_owned();
   let guild = channel
      .and_then(|channel| crate::store::channel_guild(&crate::state()?.files_dir(), channel));
   let place = Place { channel, guild };
   let (tx, rx) = mpsc::sync_channel(1);
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         let result = match instance.commands.as_ref() {
            Some(handler) => handler.call_run(accessor, tag, args, place).await,
            None => Ok(commands_handler::Outcome::None),
         };
         let _ = tx.send(result.as_ref().ok().cloned());
         result.map(|_| ())
      })
   }));
   Some(match rx.recv_timeout(COMMAND_TIMEOUT).ok().flatten() {
      Some(commands_handler::Outcome::Send(text)) if !text.is_empty() => CommandOutcome::Send(text),
      Some(commands_handler::Outcome::Reply(reply)) => {
         if !reply.is_empty() {
            crate::toast(&reply);
         }
         CommandOutcome::Nothing
      },
      Some(commands_handler::Outcome::None | commands_handler::Outcome::Send(_)) | None => {
         CommandOutcome::Nothing
      },
   })
}
