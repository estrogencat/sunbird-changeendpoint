//! `phoenix.ipc`.

use std::{
   collections::HashMap,
   sync::{
      Arc,
      LazyLock,
      mpsc,
   },
};

use rquickjs::{
   CatchResultExt,
   Ctx,
   Exception,
   Function,
   Object,
   Promise,
   Value,
   function::{
      Func,
      Opt,
      This,
   },
};

use crate::{
   ipc::{
      self,
      Access,
      Answer,
      Delivery,
      Error,
      Instance,
      Member,
      Reply,
      Service,
      Target,
   },
   js::{
      Registry,
      background::{
         Settlement,
         pending,
      },
   },
};

/// What a running plugin put behind its `phoenix.ipc`.
pub(super) struct Local<'js> {
   pub plugin: String,
   _member:    Member,
   /// By the tag of a registration or subscription and its method or event.
   handlers:   HashMap<(u32, String), Function<'js>>,
   watchers:   Vec<Function<'js>>,
}

pub(super) type Locals<'js> = HashMap<Instance, Local<'js>>;

// A sender may hold QuickJS or drive all wasm components. Deliver in order
// on one worker, started only when a JS plugin requests IPC.
enum Work {
   Deliver(Instance, Delivery),
   Answer(u64, Answer),
}

static WORKER: LazyLock<std::io::Result<mpsc::Sender<Work>>> = LazyLock::new(|| {
   crate::wasm::session::start_exec()?;
   let (tx, rx) = mpsc::channel::<Work>();
   std::thread::Builder::new()
      .name("phoenix-ipc".into())
      .spawn(move || {
         for work in rx {
            let Some(engine) = crate::engine() else {
               continue;
            };
            match work {
               Work::Answer(id, answer) => engine.settle(id, Settlement::Ipc(answer)),
               Work::Deliver(to, delivery) => {
                  engine.with(|ctx| {
                     if delivery.due()
                        && let Err(err) = dispatch(&ctx, to, delivery).catch(&ctx)
                     {
                        log::error!("ipc: {err}");
                     }
                  });
               },
            }
         }
      })?;
   Ok(tx)
});

fn worker(ctx: &Ctx<'_>) -> rquickjs::Result<&'static mpsc::Sender<Work>> {
   WORKER
      .as_ref()
      .map_err(|err| Exception::throw_message(ctx, &err.to_string()))
}

fn throw(ctx: &Ctx<'_>, err: &Error) -> rquickjs::Error {
   Exception::throw_message(ctx, &err.to_string())
}

/// Runs `work` on what `instance` holds, and throws once it was unloaded.
fn local<'js, R>(
   ctx: &Ctx<'js>,
   instance: Instance,
   work: impl FnOnce(&mut Local<'js>) -> R,
) -> rquickjs::Result<R> {
   ctx.userdata::<Registry<'js>>()
      .and_then(|registry| registry.ipc.borrow_mut().get_mut(&instance).map(work))
      .ok_or_else(|| throw(ctx, &Error::Unavailable))
}

fn json<'js>(ctx: &Ctx<'js>, value: Option<Value<'js>>) -> rquickjs::Result<String> {
   ctx.json_stringify(value)?
      .map_or_else(|| Ok("null".to_owned()), |json| json.to_string())
}

fn dispatch(ctx: &Ctx<'_>, instance: Instance, delivery: Delivery) -> rquickjs::Result<()> {
   match delivery {
      Delivery::Request {
         tag,
         caller,
         method,
         payload,
         reply,
      } => {
         let handler = local(ctx, instance, |local| {
            local.handlers.get(&(tag, method)).cloned()
         })?;
         if let Some(handler) = handler {
            let returned = ctx
               .json_parse(payload)
               .and_then(|payload| handler.call((payload, caller)));
            answer(ctx, returned, reply)?;
         }
      },
      Delivery::Event {
         tag,
         event,
         payload,
         slot: _slot,
         ..
      } => {
         let handler = local(ctx, instance, |local| {
            local.handlers.get(&(tag, event)).cloned()
         })?;
         if let Some(handler) = handler {
            handler.call::<_, ()>((ctx.json_parse(&*payload)?,))?;
         }
      },
      Delivery::ServicesChanged(pending) => {
         drop(pending);
         for watcher in local(ctx, instance, |local| local.watchers.clone())? {
            if let Err(err) = watcher.call::<_, ()>(()).catch(ctx) {
               log::error!("ipc: {err}");
            }
         }
      },
   }
   Ok(())
}

/// Answers `reply` with what a handler returned or threw, once that settles.
fn answer<'js>(
   ctx: &Ctx<'js>,
   returned: rquickjs::Result<Value<'js>>,
   reply: Reply,
) -> rquickjs::Result<()> {
   let (promise, resolve, reject) = ctx.promise()?;
   match returned {
      Ok(value) => resolve.call::<_, ()>((value,))?,
      Err(_) => reject.call::<_, ()>((ctx.catch(),))?,
   }
   let reply = Arc::new(reply);
   let failed = Arc::clone(&reply);
   let done = Function::new(ctx.clone(), move |ctx: Ctx<'js>, value: Value<'js>| {
      reply.send(json(&ctx, Some(value)).map_err(|_| Error::Rejected(reason(&ctx.catch()))));
   })?;
   let threw = Function::new(ctx.clone(), move |value: Value<'js>| {
      failed.send(Err(Error::Rejected(reason(&value))));
   })?;
   promise.then()?.call((This(promise.clone()), done, threw))
}

fn reason(value: &Value<'_>) -> String {
   value
      .as_exception()
      .and_then(Exception::message)
      .or_else(|| value.as_string()?.to_string().ok())
      .unwrap_or_else(|| "the provider failed".to_owned())
}

fn target(object: &Object<'_>) -> rquickjs::Result<Target> {
   Ok(Target {
      plugin:  object.get("plugin")?,
      service: object.get("service")?,
      version: object.get("version")?,
   })
}

fn register<'js>(
   ctx: &Ctx<'js>,
   instance: Instance,
   definition: &Object<'js>,
) -> rquickjs::Result<Object<'js>> {
   let access = definition.get::<_, Value<'js>>("access")?;
   let access = match access.as_string() {
      Some(access) if access.to_string()? == "public" => Access::Public,
      _ => Access::Restricted(access.get()?),
   };
   let methods: Option<Object> = definition.get("methods")?;
   let handlers = methods
      .iter()
      .flat_map(Object::props::<String, Function>)
      .collect::<rquickjs::Result<Vec<_>>>()?;
   let service = Service {
      name: definition.get("name")?,
      version: definition.get("version")?,
      access,
      methods: handlers.iter().map(|(name, _)| name.clone()).collect(),
      events: definition
         .get::<_, Option<Vec<String>>>("events")?
         .unwrap_or_default(),
   };
   let registration = Object::new(ctx.clone())?;
   let id = instance
      .register(None, service)
      .map_err(|err| throw(ctx, &err))?;
   let publish = move |ctx: Ctx<'js>, event: String, payload: Opt<Value<'js>>| {
      instance
         .publish(id, &event, json(&ctx, payload.0)?)
         .map_err(|err| throw(&ctx, &err))
   };
   let remove = move |ctx: Ctx<'js>| {
      instance.unregister(id);
      forget(&ctx, instance, id);
   };
   registration
      .set("publish", Func::from(publish))
      .and_then(|()| registration.set("remove", Func::from(remove)))
      .inspect_err(|_| instance.unregister(id))?;
   local(ctx, instance, |local| {
      local
         .handlers
         .extend(handlers.into_iter().map(|(name, f)| ((id, name), f)));
   })?;
   Ok(registration)
}

fn forget(ctx: &Ctx<'_>, instance: Instance, id: u32) {
   let _ = local(ctx, instance, |local| {
      local.handlers.retain(|(key, _), _| *key != id);
   });
}

fn call<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   instance: Instance,
   service: &Object<'js>,
   method: String,
   payload: Option<Value<'js>>,
   timeout: Option<u32>,
) -> rquickjs::Result<Promise<'js>> {
   let target = target(service)?;
   let payload = json(ctx, payload)?;
   let worker = worker(ctx)?;
   let (promise, id) = pending(ctx, plugin)?;
   let settle = move |answer| {
      let _ = worker.send(Work::Answer(id, answer));
   };
   match instance.call(&target, method, payload, timeout, settle) {
      Ok(call) => {
         promise
            .set("cancel", Func::from(move || ipc::cancel(call)))
            .inspect_err(|_| ipc::cancel(call))?;
      },
      Err(err) => {
         if let Some((_, _, reject)) = ctx
            .userdata::<Registry<'js>>()
            .and_then(|registry| registry.pending.borrow_mut().remove(&id))
         {
            reject.call::<_, ()>((Exception::from_message(ctx.clone(), &err.to_string())?,))?;
         }
         promise.set("cancel", Func::from(|| ()))?;
      },
   }
   Ok(promise)
}

/// Adds `ipc` to the `phoenix` object of `plugin`, which goes by `id`.
pub(super) fn attach<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   id: Option<&str>,
   phoenix: &Object<'js>,
) -> rquickjs::Result<()> {
   let worker = worker(ctx)?;
   let member = Member::join(plugin, id, move |to, delivery| {
      let _ = worker.send(Work::Deliver(to, delivery));
   })
   .map_err(|err| throw(ctx, &err))?;
   let instance = member.instance();
   ctx.userdata::<Registry<'js>>()
      .ok_or_else(|| Exception::throw_internal(ctx, "no registry"))?
      .ipc
      .borrow_mut()
      .insert(instance, Local {
         plugin:   plugin.to_owned(),
         _member:  member,
         handlers: HashMap::new(),
         watchers: Vec::new(),
      });

   let api = Object::new(ctx.clone())?;
   api.set(
      "register",
      Func::from(move |ctx: Ctx<'js>, definition: Object<'js>| {
         register(&ctx, instance, &definition)
      }),
   )?;
   api.set(
      "services",
      Func::from(move |ctx: Ctx<'js>| {
         instance
            .services()
            .into_iter()
            .map(|service| {
               let info = Object::new(ctx.clone())?;
               info.set("plugin", service.plugin)?;
               info.set("name", service.name)?;
               info.set("version", service.version)?;
               info.set("methods", service.methods)?;
               info.set("events", service.events)?;
               Ok(info)
            })
            .collect::<rquickjs::Result<Vec<_>>>()
      }),
   )?;
   api.set(
      "onServicesChange",
      Func::from(move |ctx: Ctx<'js>, handler: Function<'js>| {
         local(&ctx, instance, |local| {
            if local.watchers.len() >= ipc::ENTRIES {
               return Err(throw(&ctx, &Error::LimitReached));
            }
            instance.watch_services();
            local.watchers.push(handler);
            Ok(())
         })?
      }),
   )?;
   api.set(
      "subscribe",
      Func::from(
         move |ctx: Ctx<'js>, service: Object<'js>, event: String, handler: Function<'js>| {
            let target = target(&service)?;
            let id = instance
               .subscribe(None, target, event.clone())
               .map_err(|err| throw(&ctx, &err))?;
            let remove = Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
               instance.unsubscribe(id);
               forget(&ctx, instance, id);
            })
            .inspect_err(|_| instance.unsubscribe(id))?;
            local(&ctx, instance, |local| {
               local.handlers.insert((id, event), handler);
            })?;
            Ok::<_, rquickjs::Error>(remove)
         },
      ),
   )?;
   let plugin = plugin.to_owned();
   api.set(
      "call",
      Func::from(
         move |ctx: Ctx<'js>,
               service: Object<'js>,
               method: String,
               payload: Opt<Value<'js>>,
               timeout: Opt<Option<u32>>| {
            let timeout = timeout.0.flatten();
            call(
               &ctx, &plugin, instance, &service, method, payload.0, timeout,
            )
         },
      ),
   )?;
   phoenix.set("ipc", api)
}
