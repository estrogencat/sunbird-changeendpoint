//! Slash command parameters a plugin declares, and the values a command is
//! run with: typed out after `/name` on mobile, or picked through the options
//! Desktop draws from Discord's application command index.

use serde::Deserialize;

/// The most options Discord lists for one command.
const MAX_PARAMETERS: usize = 25;
/// Discord's limit on an option's name.
const MAX_NAME: usize = 32;
/// Discord's limit on an option's description.
const MAX_DESCRIPTION: usize = 100;

/// What a parameter takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterKind {
   Text,
   Integer,
   Number,
   Boolean,
   User,
   Channel,
   Role,
}

impl ParameterKind {
   /// Discord's application command option type.
   #[must_use]
   pub const fn discord_type(self) -> u8 {
      match self {
         Self::Text => 3,
         Self::Integer => 4,
         Self::Boolean => 5,
         Self::User => 6,
         Self::Channel => 7,
         Self::Role => 8,
         Self::Number => 10,
      }
   }

   /// The kind a JS plugin names, Discord's own `string` included.
   #[must_use]
   pub fn named(name: &str) -> Option<Self> {
      match name {
         "text" | "string" => Some(Self::Text),
         "integer" => Some(Self::Integer),
         "number" => Some(Self::Number),
         "boolean" => Some(Self::Boolean),
         "user" => Some(Self::User),
         "channel" => Some(Self::Channel),
         "role" => Some(Self::Role),
         _ => None,
      }
   }
}

/// One value a command takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
   pub name:        String,
   pub description: String,
   pub kind:        ParameterKind,
   pub required:    bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
   Text(String),
   Integer(i64),
   Number(f64),
   Boolean(bool),
   User(u64),
   Channel(u64),
   Role(u64),
}

/// A parameter's value, as a command is run with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Argument {
   pub name:  String,
   pub value: Value,
}

/// How a command was invoked.
#[derive(Clone, Debug)]
pub enum Input<'a> {
   /// The text after `/name`.
   Typed(&'a str),
   /// The options picked in Discord's command UI.
   Picked(Vec<Argument>),
}

/// Checks `parameters` the way Discord checks an app's options: names are
/// lowercase without spaces and unique, descriptions are not empty, and every
/// required parameter comes before the optional ones.
pub fn validate(parameters: Vec<Parameter>) -> Result<Vec<Parameter>, String> {
   if parameters.len() > MAX_PARAMETERS {
      return Err(format!("more than {MAX_PARAMETERS} parameters"));
   }
   let mut checked = Vec::<Parameter>::with_capacity(parameters.len());
   for parameter in parameters {
      let name = parameter.name.trim().to_lowercase();
      if name.is_empty() || name.chars().count() > MAX_NAME || name.contains(char::is_whitespace) {
         return Err(format!(
            "parameter {:?} needs a name of 1 to {MAX_NAME} characters without spaces",
            parameter.name
         ));
      }
      if checked.iter().any(|seen| seen.name == name) {
         return Err(format!("parameter {name:?} is declared twice"));
      }
      if parameter.required && checked.last().is_some_and(|last| !last.required) {
         return Err(format!(
            "required parameter {name:?} comes after an optional one"
         ));
      }
      let description = match parameter.description.trim() {
         "" => name.clone(),
         text => text.chars().take(MAX_DESCRIPTION).collect(),
      };
      checked.push(Parameter {
         name,
         description,
         ..parameter
      });
   }
   Ok(checked)
}

/// The arguments `input` gives `parameters`, in declared order, or why it
/// doesn't fit them.
///
/// Typed text fills each parameter from one word or one `"quoted run"`, and
/// the last parameter, when it takes text, takes the rest of the line.
pub fn parse(parameters: &[Parameter], input: Input<'_>) -> Result<Vec<Argument>, String> {
   let picked = match input {
      Input::Typed(text) => typed(parameters, text)?,
      Input::Picked(picked) => picked,
   };
   let mut arguments = Vec::with_capacity(parameters.len());
   for parameter in parameters {
      match picked
         .iter()
         .find(|argument| argument.name == parameter.name)
      {
         Some(argument) => {
            arguments.push(Argument {
               name:  parameter.name.clone(),
               value: coerce(parameter, argument.value.clone())?,
            });
         },
         None if parameter.required => return Err(format!("{} is required", parameter.name)),
         None => {},
      }
   }
   if let Some(stray) = picked.iter().find(|argument| {
      !parameters
         .iter()
         .any(|parameter| parameter.name == argument.name)
   }) {
      return Err(format!("no parameter is named {}", stray.name));
   }
   Ok(arguments)
}

fn typed(parameters: &[Parameter], text: &str) -> Result<Vec<Argument>, String> {
   let mut rest = text.trim();
   let mut arguments = Vec::new();
   for (at, parameter) in parameters.iter().enumerate() {
      if rest.is_empty() {
         break;
      }
      let last = at + 1 == parameters.len();
      let raw = if last && parameter.kind == ParameterKind::Text {
         let whole = unquote(rest).unwrap_or(rest);
         rest = "";
         whole.to_owned()
      } else {
         let (word, after) = next_word(rest)?;
         rest = after.trim_start();
         word
      };
      arguments.push(Argument {
         name:  parameter.name.clone(),
         value: value_of(parameter, &raw)?,
      });
   }
   if !rest.is_empty() {
      return Err(format!("{rest:?} is more than the command takes"));
   }
   Ok(arguments)
}

/// `text` without its surrounding quotes, when it is one quoted run.
fn unquote(text: &str) -> Option<&str> {
   let inner = text.strip_prefix('"')?.strip_suffix('"')?;
   (!inner.contains('"')).then_some(inner)
}

/// The first word or `"quoted run"` of `text`, and what follows it.
fn next_word(text: &str) -> Result<(String, &str), String> {
   if let Some(quoted) = text.strip_prefix('"') {
      let end = quoted
         .find('"')
         .ok_or_else(|| "a quote is never closed".to_owned())?;
      return Ok((quoted[..end].to_owned(), &quoted[end + 1..]));
   }
   let end = text.find(char::is_whitespace).unwrap_or(text.len());
   Ok((text[..end].to_owned(), &text[end..]))
}

/// A picked value as `parameter` takes it. Discord's client sends numbers and
/// booleans as JSON values and ids as strings.
fn coerce(parameter: &Parameter, value: Value) -> Result<Value, String> {
   match (parameter.kind, value) {
      (_, Value::Text(text)) => value_of(parameter, &text),
      (ParameterKind::Integer, value @ Value::Integer(_))
      | (ParameterKind::Number, value @ Value::Number(_))
      | (ParameterKind::Boolean, value @ Value::Boolean(_))
      | (ParameterKind::User, value @ Value::User(_))
      | (ParameterKind::Channel, value @ Value::Channel(_))
      | (ParameterKind::Role, value @ Value::Role(_)) => Ok(value),
      #[expect(clippy::cast_precision_loss, reason = "a number parameter is an f64")]
      (ParameterKind::Number, Value::Integer(number)) => Ok(Value::Number(number as f64)),
      (ParameterKind::Text, Value::Integer(number)) => Ok(Value::Text(number.to_string())),
      _ => Err(format!("{} takes {}", parameter.name, what(parameter.kind))),
   }
}

fn value_of(parameter: &Parameter, raw: &str) -> Result<Value, String> {
   let wrong = || {
      format!(
         "{} takes {}, not {raw:?}",
         parameter.name,
         what(parameter.kind)
      )
   };
   let id = |prefixes: &[&str]| {
      let inner = raw
         .strip_prefix('<')
         .and_then(|inner| inner.strip_suffix('>'))
         .and_then(|inner| {
            prefixes
               .iter()
               .find_map(|prefix| inner.strip_prefix(prefix))
         })
         .unwrap_or(raw);
      inner
         .bytes()
         .all(|byte| byte.is_ascii_digit())
         .then(|| inner.parse::<u64>().ok())
         .flatten()
         .ok_or_else(wrong)
   };
   match parameter.kind {
      ParameterKind::Text => Ok(Value::Text(raw.to_owned())),
      ParameterKind::Integer => raw.parse().map(Value::Integer).map_err(|_| wrong()),
      ParameterKind::Number => {
         raw.parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .map(Value::Number)
            .ok_or_else(wrong)
      },
      ParameterKind::Boolean => {
         match raw.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Ok(Value::Boolean(true)),
            "false" | "no" | "off" | "0" => Ok(Value::Boolean(false)),
            _ => Err(wrong()),
         }
      },
      ParameterKind::User => id(&["@!", "@"]).map(Value::User),
      ParameterKind::Channel => id(&["#"]).map(Value::Channel),
      ParameterKind::Role => id(&["@&"]).map(Value::Role),
   }
}

const fn what(kind: ParameterKind) -> &'static str {
   match kind {
      ParameterKind::Text => "text",
      ParameterKind::Integer => "a whole number",
      ParameterKind::Number => "a number",
      ParameterKind::Boolean => "true or false",
      ParameterKind::User => "a user",
      ParameterKind::Channel => "a channel",
      ParameterKind::Role => "a role",
   }
}

/// `arguments` as one line of text, for a handler that takes the text after
/// `/name`: values in order, ids as the mentions Discord renders.
#[must_use]
pub fn joined(arguments: &[Argument]) -> String {
   arguments
      .iter()
      .map(|argument| {
         match &argument.value {
            Value::Text(text) => text.clone(),
            Value::Integer(number) => number.to_string(),
            Value::Number(number) => number.to_string(),
            Value::Boolean(flag) => flag.to_string(),
            Value::User(id) => format!("<@{id}>"),
            Value::Channel(id) => format!("<#{id}>"),
            Value::Role(id) => format!("<@&{id}>"),
         }
      })
      .collect::<Vec<_>>()
      .join(" ")
}

/// An option of an interaction Discord's client sends for a picked command.
#[derive(Deserialize)]
pub struct InteractionOption {
   pub name:  String,
   pub value: OptionValue,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum OptionValue {
   Boolean(bool),
   Integer(i64),
   Number(f64),
   Text(String),
}

impl From<InteractionOption> for Argument {
   fn from(option: InteractionOption) -> Self {
      let value = match option.value {
         OptionValue::Boolean(flag) => Value::Boolean(flag),
         OptionValue::Integer(number) => Value::Integer(number),
         OptionValue::Number(number) => Value::Number(number),
         OptionValue::Text(text) => Value::Text(text),
      };
      Self {
         name: option.name,
         value,
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn parameter(name: &str, kind: ParameterKind, required: bool) -> Parameter {
      Parameter {
         name: name.to_owned(),
         description: String::new(),
         kind,
         required,
      }
   }

   fn argument(name: &str, value: Value) -> Argument {
      Argument {
         name: name.to_owned(),
         value,
      }
   }

   #[test]
   fn validate_fills_descriptions_and_lowercases_names() {
      let checked = validate(vec![parameter("Name", ParameterKind::Text, true)]).unwrap();
      assert_eq!(checked[0].name, "name");
      assert_eq!(checked[0].description, "name");
   }

   #[test]
   fn validate_refuses_what_discord_refuses() {
      for parameters in [
         vec![parameter("two words", ParameterKind::Text, false)],
         vec![parameter("", ParameterKind::Text, false)],
         vec![
            parameter("a", ParameterKind::Text, false),
            parameter("A", ParameterKind::Text, false),
         ],
         vec![
            parameter("a", ParameterKind::Text, false),
            parameter("b", ParameterKind::Text, true),
         ],
         vec![parameter(&"x".repeat(33), ParameterKind::Text, false)],
      ] {
         assert!(validate(parameters).is_err());
      }
   }

   #[test]
   fn typed_last_text_takes_the_rest() {
      let parameters = [
         parameter("count", ParameterKind::Integer, true),
         parameter("message", ParameterKind::Text, false),
      ];
      assert_eq!(
         parse(&parameters, Input::Typed("3  hello there ")).unwrap(),
         [
            argument("count", Value::Integer(3)),
            argument("message", Value::Text("hello there".to_owned())),
         ]
      );
      assert_eq!(parse(&parameters, Input::Typed("3")).unwrap(), [argument(
         "count",
         Value::Integer(3)
      )]);
   }

   #[test]
   fn typed_quotes_and_mentions() {
      let parameters = [
         parameter("title", ParameterKind::Text, true),
         parameter("who", ParameterKind::User, true),
         parameter("where", ParameterKind::Channel, false),
         parameter("loud", ParameterKind::Boolean, false),
      ];
      assert_eq!(
         parse(&parameters, Input::Typed(r#""two words" <@!12> <#34> yes"#)).unwrap(),
         [
            argument("title", Value::Text("two words".to_owned())),
            argument("who", Value::User(12)),
            argument("where", Value::Channel(34)),
            argument("loud", Value::Boolean(true)),
         ]
      );
   }

   #[test]
   fn typed_refuses_missing_extra_and_malformed() {
      let parameters = [
         parameter("who", ParameterKind::User, true),
         parameter("times", ParameterKind::Number, false),
      ];
      for text in [
         "", "<#12>", "@someone", "12 nan", "12 inf", "12 3 4", "\"12",
      ] {
         assert!(parse(&parameters, Input::Typed(text)).is_err(), "{text}");
      }
      assert!(parse(&[], Input::Typed("anything")).is_err());
      assert_eq!(parse(&[], Input::Typed("  ")).unwrap(), []);
   }

   #[test]
   fn picked_follows_declared_order_and_types() {
      let parameters = [
         parameter("role", ParameterKind::Role, true),
         parameter("ratio", ParameterKind::Number, true),
         parameter("note", ParameterKind::Text, false),
      ];
      let options: Vec<InteractionOption> = serde_json::from_str(
         r#"[{"name":"ratio","type":10,"value":2},{"name":"role","type":8,"value":"99"}]"#,
      )
      .unwrap();
      let picked = options.into_iter().map(Argument::from).collect();
      assert_eq!(parse(&parameters, Input::Picked(picked)).unwrap(), [
         argument("role", Value::Role(99)),
         argument("ratio", Value::Number(2.0)),
      ]);
   }

   #[test]
   fn picked_refuses_unknown_missing_and_mistyped() {
      let parameters = [parameter("n", ParameterKind::Integer, true)];
      for picked in [
         vec![],
         vec![argument("m", Value::Integer(1))],
         vec![argument("n", Value::Boolean(true))],
         vec![argument("n", Value::Number(1.5))],
         vec![argument("n", Value::Text("x".to_owned()))],
      ] {
         assert!(parse(&parameters, Input::Picked(picked)).is_err());
      }
   }

   #[test]
   fn joined_renders_mentions() {
      assert_eq!(
         joined(&[
            argument("a", Value::Text("hi".to_owned())),
            argument("b", Value::User(1)),
            argument("c", Value::Role(2)),
            argument("d", Value::Integer(-3)),
         ]),
         "hi <@1> <@&2> -3"
      );
   }
}
