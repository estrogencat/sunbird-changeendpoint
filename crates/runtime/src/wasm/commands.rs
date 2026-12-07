//! `commands.register` and `commands.declare`: slash commands registered by
//! wasm plugins, dispatched through `commands-handler.run` or, with declared
//! parameters, `arguments-handler.run`.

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
   arguments::{
      self,
      Input,
      Parameter,
      ParameterKind,
   },
   wasm::{
      Guest,
      bindings::sunbird::plugin::{
         commands::{
            self,
            Outcome,
         },
         types::{
            Icon,
            Place,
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
      self
         .register_command(tag, &name, description, icon, None)
         .map_err(|err| {
            match err {
               commands::DeclareError::Taken | commands::DeclareError::InvalidParameter(_) => {
                  commands::CommandError::Taken
               },
               commands::DeclareError::NotOnThisPlatform => {
                  commands::CommandError::NotOnThisPlatform
               },
            }
         })
   }

   fn declare(
      &mut self,
      tag: u32,
      name: String,
      description: String,
      icon: Option<Icon>,
      parameters: Vec<commands::Parameter>,
   ) -> Result<Resource<Command>, commands::DeclareError> {
      let parameters = parameters.into_iter().map(Parameter::from).collect();
      let parameters =
         arguments::validate(parameters).map_err(commands::DeclareError::InvalidParameter)?;
      self.register_command(tag, &name, description, icon, Some(parameters))
   }
}

impl From<commands::Parameter> for Parameter {
   fn from(parameter: commands::Parameter) -> Self {
      Self {
         name:        parameter.name,
         description: parameter.description,
         kind:        match parameter.kind {
            commands::ParameterKind::Text => ParameterKind::Text,
            commands::ParameterKind::Integer => ParameterKind::Integer,
            commands::ParameterKind::Number => ParameterKind::Number,
            commands::ParameterKind::Boolean => ParameterKind::Boolean,
            commands::ParameterKind::User => ParameterKind::User,
            commands::ParameterKind::Channel => ParameterKind::Channel,
            commands::ParameterKind::Role => ParameterKind::Role,
         },
         required:    parameter.required,
      }
   }
}

impl From<arguments::Argument> for commands::Argument {
   fn from(argument: arguments::Argument) -> Self {
      Self {
         name:  argument.name,
         value: match argument.value {
            arguments::Value::Text(text) => commands::Value::Text(text),
            arguments::Value::Integer(number) => commands::Value::Integer(number),
            arguments::Value::Number(number) => commands::Value::Number(number),
            arguments::Value::Boolean(flag) => commands::Value::Boolean(flag),
            arguments::Value::User(id) => commands::Value::User(id),
            arguments::Value::Channel(id) => commands::Value::Channel(id),
            arguments::Value::Role(id) => commands::Value::Role(id),
         },
      }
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
      parameters: Option<Vec<Parameter>>,
   ) -> Result<Resource<Command>, commands::DeclareError> {
      let platform = crate::platform().ok_or(commands::DeclareError::NotOnThisPlatform)?;
      let name = normalize_name(name)
         .filter(|name| name != crate::debug::COMMAND)
         .ok_or(commands::DeclareError::Taken)?;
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
         parameters,
      };
      {
         let mut commands = lock(&COMMANDS);
         if commands.iter().any(|entry| entry.command.name == command.name) {
            return Err(commands::DeclareError::Taken);
         }
         platform.command_added(&command).map_err(|err| {
            match err {
               CommandRefusal::NotOnThisPlatform => commands::DeclareError::NotOnThisPlatform,
               CommandRefusal::Taken => commands::DeclareError::Taken,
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
         commands::DeclareError::NotOnThisPlatform
      })
   }
}

/// Whether any wasm plugin currently holds a registered slash command.
#[must_use]
pub fn has_commands() -> bool {
   !lock(&COMMANDS).is_empty()
}

/// What a command is run with: the text after its name for a `register`ed
/// command, else its parameters' values.
enum Run {
   Text(String),
   Arguments(Vec<arguments::Argument>),
}

impl Run {
   fn of(parameters: Option<&[Parameter]>, input: Input<'_>) -> Result<Self, String> {
      match (parameters, input) {
         (None, Input::Typed(text)) => Ok(Self::Text(text.trim().to_owned())),
         (None, Input::Picked(picked)) => Ok(Self::Text(arguments::joined(&picked))),
         (Some(parameters), input) => arguments::parse(parameters, input).map(Self::Arguments),
      }
   }
}

/// Runs the wasm slash command `name` with `input` in `channel`, toasting its
/// reply, or why `input` does not fit the command's parameters. Returns `None`
/// when no wasm plugin registered `name`.
#[must_use]
pub fn run(name: &str, input: Input<'_>, channel: Option<u64>) -> Option<CommandOutcome> {
   let clean = normalize_name(name)?;
   let (session, tag, parameters) = lock(&COMMANDS)
      .iter()
      .find(|entry| entry.command.name == clean)
      .and_then(|entry| {
         Some((entry.session.upgrade()?, entry.tag, entry.command.parameters.clone()))
      })?;
   let run = match Run::of(parameters.as_deref(), input) {
      Ok(run) => run,
      Err(why) => {
         crate::toast(&format!("/{clean}: {why}"));
         return Some(CommandOutcome::Nothing);
      },
   };
   let guild = channel
      .and_then(|channel| crate::store::channel_guild(&crate::state()?.files_dir(), channel));
   let place = Place { channel, guild };
   let (tx, rx) = mpsc::sync_channel(1);
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         let result = match (run, &instance.arguments, &instance.commands) {
            (Run::Arguments(arguments), Some(handler), _) => {
               let arguments = arguments
                  .into_iter()
                  .map(commands::Argument::from)
                  .collect();
               handler.call_run(accessor, tag, arguments, place).await
            },
            (Run::Arguments(arguments), None, Some(handler)) => {
               let text = arguments::joined(&arguments);
               handler.call_run(accessor, tag, text, place).await
            },
            (Run::Text(text), _, Some(handler)) => {
               handler.call_run(accessor, tag, text, place).await
            },
            (_, _, None) => Ok(Outcome::None),
         };
         let _ = tx.send(result.as_ref().ok().cloned());
         result.map(|_| ())
      })
   }));
   Some(match rx.recv_timeout(COMMAND_TIMEOUT).ok().flatten() {
      Some(Outcome::Send(text)) if !text.is_empty() => CommandOutcome::Send(text),
      Some(Outcome::Reply(reply)) => {
         if !reply.is_empty() {
            crate::toast(&reply);
         }
         CommandOutcome::Nothing
      },
      Some(Outcome::None | Outcome::Send(_)) | None => {
         CommandOutcome::Nothing
      },
   })
}
