//! The parameters a `phoenix.commands.register` call declares as `options`,
//! and the `ctx.options` its `execute` gets, on every platform.

use rquickjs::{
   Array,
   Ctx,
   Exception,
   Object,
   Value,
};

use crate::arguments::{
   self,
   Argument,
   Input,
   Parameter,
   ParameterKind,
};

/// The `options` `register` declares, or `None` when it declares none, which
/// keeps `execute` taking the text after `/name`.
pub fn parameters<'js>(
   ctx: &Ctx<'js>,
   options: &Object<'js>,
) -> rquickjs::Result<Option<Vec<Parameter>>> {
   let Some(declared) = options.get::<_, Option<Array<'js>>>("options")? else {
      return Ok(None);
   };
   let mut parameters = Vec::with_capacity(declared.len());
   for option in declared.iter::<Object<'js>>() {
      let option = option?;
      let kind = option
         .get::<_, Option<String>>("type")?
         .map_or(Some(ParameterKind::Text), |kind| {
            ParameterKind::named(&kind)
         })
         .ok_or_else(|| {
            Exception::throw_type(
               ctx,
               "an option's type is text, integer, number, boolean, user, channel or role",
            )
         })?;
      parameters.push(Parameter {
         name: option.get::<_, Option<String>>("name")?.unwrap_or_default(),
         description: option
            .get::<_, Option<String>>("description")?
            .unwrap_or_default(),
         kind,
         required: option.get::<_, Option<bool>>("required")?.unwrap_or(false),
      });
   }
   arguments::validate(parameters)
      .map(Some)
      .map_err(|why| Exception::throw_type(ctx, &format!("commands.register: {why}")))
}

/// What `execute` gets for `input`: the text it takes as `args`, and the
/// declared options' values for `ctx.options`, or why `input` does not fit.
pub fn arguments_of(
   parameters: Option<&[Parameter]>,
   input: Input<'_>,
) -> Result<(String, Option<Vec<Argument>>), String> {
   match (parameters, input) {
      (None, Input::Typed(text)) => Ok((text.trim().to_owned(), None)),
      (None, Input::Picked(picked)) => Ok((arguments::joined(&picked), None)),
      (Some(parameters), input) => {
         let parsed = arguments::parse(parameters, input)?;
         Ok((arguments::joined(&parsed), Some(parsed)))
      },
   }
}

/// `arguments` as `ctx.options`, by name: numbers and booleans as themselves,
/// ids as strings.
pub fn options_object<'js>(
   ctx: &Ctx<'js>,
   arguments: &[Argument],
) -> rquickjs::Result<Object<'js>> {
   let object = Object::new(ctx.clone())?;
   for argument in arguments {
      let value = match &argument.value {
         arguments::Value::Text(text) => {
            Value::from_string(rquickjs::String::from_str(ctx.clone(), text)?)
         },
         #[expect(clippy::cast_precision_loss, reason = "JS numbers are f64")]
         arguments::Value::Integer(number) => Value::new_number(ctx.clone(), *number as f64),
         arguments::Value::Number(number) => Value::new_number(ctx.clone(), *number),
         arguments::Value::Boolean(flag) => Value::new_bool(ctx.clone(), *flag),
         arguments::Value::User(id)
         | arguments::Value::Channel(id)
         | arguments::Value::Role(id) => {
            Value::from_string(rquickjs::String::from_str(ctx.clone(), &id.to_string())?)
         },
      };
      object.set(argument.name.as_str(), value)?;
   }
   Ok(object)
}
