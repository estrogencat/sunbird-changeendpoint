//! `phoenix.commands` in Discord's own `/` list. Desktop draws that list from
//! the application command index, so plugin commands join the index as the
//! commands of a Sunbird app, and the interaction Discord sends for one runs
//! the plugin instead of reaching Discord.

use std::{
   sync::{
      Mutex,
      PoisonError,
   },
   time::{
      SystemTime,
      UNIX_EPOCH,
   },
};

use phoenix_runtime::{
   arguments::{
      Argument,
      Input,
      InteractionOption,
      Parameter,
   },
   discord::{
      InFlight,
      api_path,
      watch_rewritten,
   },
};
use serde::{
   Deserialize,
   Serialize,
};
use serde_json::value::RawValue;

use crate::{
   gateway_send,
   js,
};

/// The Sunbird app's id, and the ceiling its command ids count down from.
///
/// A snowflake's top bits are milliseconds since 2015-01-01, so ids below
/// 2^22 date from the first millisecond of Discord's epoch, months before it
/// made its first id, and no app or command can have one. The bottom of the
/// range is taken on the client: Phoenix keeps app id 1 for its built-in
/// commands and runs a picked app-1 command as the built-in of its name (a
/// plugin `/gif` became Discord's GIF search, which wants a `query` option, and
/// did nothing), so Sunbird takes the top.
const APP_ID: u64 = (1 << 22) - 1;

/// A plugin command as the index lists it.
#[derive(Clone)]
pub struct Entry {
   pub name:        String,
   pub description: String,
   pub plugin:      String,
   /// Listed as the command's options, none for a command declaring none.
   pub parameters:  Vec<Parameter>,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static WASM_ENTRIES: Mutex<Vec<(u64, Entry)>> = Mutex::new(Vec::new());

pub fn sync(entries: Vec<Entry>) {
   *ENTRIES.lock().unwrap_or_else(PoisonError::into_inner) = entries;
}

/// Registers a wasm plugin's slash command for Discord's `/` list.
pub fn add_wasm(
   command: &phoenix_runtime::WasmCommand,
) -> Result<(), phoenix_runtime::CommandRefusal> {
   let js = ENTRIES.lock().unwrap_or_else(PoisonError::into_inner);
   let mut wasm = WASM_ENTRIES.lock().unwrap_or_else(PoisonError::into_inner);
   if js.iter().any(|entry| entry.name == command.name)
      || wasm.iter().any(|(_, entry)| entry.name == command.name)
   {
      return Err(phoenix_runtime::CommandRefusal::Taken);
   }
   drop(js);
   wasm.push((
      command.id,
      Entry {
         name:        command.name.clone(),
         description: command.description.clone(),
         plugin:      command.plugin.clone(),
         parameters:  command.parameters.clone().unwrap_or_default(),
      },
   ));
   drop(wasm);
   Ok(())
}

pub fn remove_wasm(id: u64) {
   WASM_ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|(entry_id, _)| *entry_id != id);
}

/// The plugins' commands, and `/debug` unless a plugin took its name.
pub fn entries() -> Vec<Entry> {
   let mut entries = ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone();
   for (_, entry) in WASM_ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
   {
      if !entries.iter().any(|existing| existing.name == entry.name) {
         entries.push(entry.clone());
      }
   }
   entries.sort_by(|left, right| left.name.cmp(&right.name));
   if !entries
      .iter()
      .any(|entry| entry.name == phoenix_runtime::debug::COMMAND)
   {
      entries.push(Entry {
         name:        phoenix_runtime::debug::COMMAND.to_owned(),
         description: phoenix_runtime::debug::DESCRIPTION.to_owned(),
         plugin:      "Sunbird".to_owned(),
         parameters:  Vec::new(),
      });
   }
   entries
}

/// The index response to `method url`, when the plugin commands belong in it.
pub fn watch(method: &str, url: &str) -> Option<InFlight> {
   let path = api_path(url)?;
   let index = method.eq_ignore_ascii_case("GET")
      && path
         .split('?')
         .next()
         .is_some_and(|path| path.ends_with("/application-command-index"));
   if !index {
      return None;
   }
   watch_rewritten(method, url, add_entries)
}

#[derive(Deserialize, Serialize)]
struct Index {
   applications:         Vec<Box<RawValue>>,
   application_commands: Vec<Box<RawValue>>,
   #[serde(flatten)]
   rest:                 serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize)]
struct App {
   id:          String,
   name:        &'static str,
   description: &'static str,
   icon:        Option<&'static str>,
   flags:       &'static str,
}

#[derive(Serialize)]
struct Command<'a> {
   id:                         String,
   #[serde(rename = "type")]
   kind:                       u8,
   application_id:             String,
   version:                    &'static str,
   name:                       &'a str,
   description:                &'a str,
   default_member_permissions: Option<&'static str>,
   dm_permission:              bool,
   integration_types:          [u8; 2],
   contexts:                   [u8; 3],
   options:                    Vec<CommandOption<'a>>,
}

/// A parameter the plugin declared, as Discord's option.
#[derive(Serialize)]
struct CommandOption<'a> {
   #[serde(rename = "type")]
   kind:        u8,
   name:        &'a str,
   description: &'a str,
   required:    bool,
}

impl<'a> From<&'a Parameter> for CommandOption<'a> {
   fn from(parameter: &'a Parameter) -> Self {
      Self {
         kind:        parameter.kind.discord_type(),
         name:        &parameter.name,
         description: &parameter.description,
         required:    parameter.required,
      }
   }
}

const CHAT_INPUT: u8 = 1;

fn add_entries(body: Vec<u8>) -> Vec<u8> {
   with_entries(body, &entries())
}

fn with_entries(body: Vec<u8>, entries: &[Entry]) -> Vec<u8> {
   let Ok(mut index) = serde_json::from_slice::<Index>(&body) else {
      return body;
   };
   let app = App {
      id:          APP_ID.to_string(),
      name:        "Sunbird",
      description: "",
      icon:        None,
      flags:       "0",
   };
   let commands = entries.iter().zip(1..).map(|(entry, below)| {
      Command {
         id:                         APP_ID.saturating_sub(below).to_string(),
         kind:                       CHAT_INPUT,
         application_id:             APP_ID.to_string(),
         version:                    "1",
         name:                       &entry.name,
         description:                if entry.description.is_empty() {
            &entry.plugin
         } else {
            &entry.description
         },
         default_member_permissions: None,
         dm_permission:              true,
         integration_types:          [0, 1],
         contexts:                   [0, 1, 2],
         options:                    entry.parameters.iter().map(CommandOption::from).collect(),
      }
   });
   let added = commands
      .map(|command| serde_json::value::to_raw_value(&command))
      .collect::<Result<Vec<_>, _>>();
   let (Ok(app), Ok(mut added)) = (serde_json::value::to_raw_value(&app), added) else {
      return body;
   };
   index.applications.push(app);
   index.application_commands.append(&mut added);
   serde_json::to_vec(&index).unwrap_or(body)
}

#[derive(Deserialize)]
struct Interaction {
   application_id: String,
   channel_id:     String,
   nonce:          Option<String>,
   data:           InteractionData,
}

#[derive(Deserialize)]
struct InteractionData {
   name:    String,
   #[serde(default)]
   options: Vec<InteractionOption>,
}

/// What Discord would hear from an app that answered at once.
#[derive(Serialize)]
struct Answered<'a> {
   id:    String,
   nonce: &'a str,
}

/// What the client hears once Discord has the interaction's 204.
pub struct Answer {
   nonce:   Option<String>,
   channel: String,
}

impl Answer {
   /// Tells the client the app took the interaction, and removes its pending
   /// row: Phoenix keys that row by the nonce and keeps it after
   /// `INTERACTION_SUCCESS`, "thinking" until the app's message arrives, and a
   /// plugin command answers with none. The removal goes to Phoenix alone,
   /// ahead of the events, so plugins never see a deleted message.
   pub fn deliver(self) {
      const DISCORD_EPOCH_MS: u128 = 1_420_070_400_000;

      let Some(nonce) = self.nonce else {
         return;
      };
      if !phoenix_runtime::local::delete(&self.channel, &nonce) {
         log::warn!("commands: no MESSAGE_DELETE handler, the pending command stays");
      }
      let now = SystemTime::now()
         .duration_since(UNIX_EPOCH)
         .map_or(0, |since| since.as_millis());
      let id = (now.saturating_sub(DISCORD_EPOCH_MS) << 22).to_string();
      let answered = Answered { id, nonce: &nonce };
      for event in ["INTERACTION_CREATE", "INTERACTION_SUCCESS"] {
         gateway_send::inject(event, &answered);
      }
   }
}

/// Runs the plugin command an interaction names, and how to answer it when it
/// was one. Discord has no Sunbird app to deliver the interaction to, so the
/// request is answered here instead.
pub fn intercept(method: &str, path: &str, body: &[u8]) -> Option<Answer> {
   if !method.eq_ignore_ascii_case("POST") || path.split('?').next() != Some("/interactions") {
      return None;
   }
   let interaction = serde_json::from_slice::<Interaction>(body).ok()?;
   // Phoenix writes the id back as it parsed it, so it is compared as a number.
   if interaction.application_id.parse::<u64>() != Ok(APP_ID) {
      return None;
   }
   let picked = interaction
      .data
      .options
      .into_iter()
      .map(Argument::from)
      .collect::<Vec<_>>();
   let name = interaction.data.name;
   let channel = interaction.channel_id.clone();
   std::thread::spawn(move || {
      js::commands::run_and_send(&name, Input::Picked(picked), &channel);
   });
   Some(Answer {
      nonce:   interaction.nonce,
      channel: interaction.channel_id,
   })
}

#[cfg(test)]
mod tests {
   use phoenix_runtime::arguments::{
      ParameterKind,
      Value,
   };

   use super::*;

   fn entry(name: &str, parameters: Vec<Parameter>) -> Entry {
      Entry {
         name: name.to_owned(),
         description: String::new(),
         plugin: "Test".to_owned(),
         parameters,
      }
   }

   #[test]
   fn index_lists_declared_options_and_none_otherwise() {
      let body = br#"{"applications":[],"application_commands":[],"version":"7"}"#.to_vec();
      let entries = [
         entry("gifs", Vec::new()),
         entry("gif", vec![Parameter {
            name:        "name".to_owned(),
            description: "The GIF's name".to_owned(),
            kind:        ParameterKind::Integer,
            required:    true,
         }]),
      ];
      let index: serde_json::Value = serde_json::from_slice(&with_entries(body, &entries)).unwrap();
      assert_eq!(index["version"], "7");
      assert_eq!(index["applications"][0]["id"], "4194303");
      let commands = &index["application_commands"];
      assert_eq!(commands[0]["application_id"], "4194303");
      assert_eq!(commands[0]["id"], "4194302");
      assert_eq!(commands[1]["id"], "4194301");
      assert_eq!(commands[0]["name"], "gifs");
      assert_eq!(commands[0]["description"], "Test");
      assert_eq!(commands[0]["options"], serde_json::json!([]));
      assert_eq!(
         commands[1]["options"],
         serde_json::json!([
            {"type": 4, "name": "name", "description": "The GIF's name", "required": true},
         ])
      );
   }

   #[test]
   fn index_left_alone_when_unreadable() {
      let body = b"not json".to_vec();
      assert_eq!(with_entries(body.clone(), &[entry("x", Vec::new())]), body);
   }

   #[test]
   fn other_apps_interactions_pass() {
      for app in ["1", "0", "41771983423143937"] {
         let body = format!(
            r#"{{"type":2,"application_id":"{app}","channel_id":"5","data":{{"name":"gif"}}}}"#
         );
         assert!(intercept("POST", "/interactions", body.as_bytes()).is_none());
      }
   }

   #[test]
   fn interaction_options_keep_their_json_types() {
      let interaction: Interaction = serde_json::from_str(
         r#"{"type":2,"application_id":"4194303","channel_id":"5","nonce":"9","data":{
            "id":"2","name":"roll","type":1,"version":"1","options":[
               {"type":4,"name":"sides","value":20},
               {"type":5,"name":"loud","value":false},
               {"type":3,"name":"note","value":"hi"}]}}"#,
      )
      .unwrap();
      let picked = interaction
         .data
         .options
         .into_iter()
         .map(Argument::from)
         .map(|argument| argument.value)
         .collect::<Vec<_>>();
      assert_eq!(picked, [
         Value::Integer(20),
         Value::Boolean(false),
         Value::Text("hi".to_owned()),
      ]);
   }
}
