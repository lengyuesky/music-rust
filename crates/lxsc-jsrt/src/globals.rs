use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use rquickjs::{Ctx, Exception, Function, Persistent, Value, function::Opt};
use url::Url;

use crate::worker::{State, Timer};

pub(crate) fn install<'js>(
    ctx: &Ctx<'js>,
    state: Rc<State>,
    log: Function<'js>,
) -> rquickjs::Result<()> {
    let shared = state.clone();
    let schedule = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, callback: Function<'js>, ms: u32, repeat: bool| {
            let owner = shared.owner(&ctx)?;
            let id = shared.reserve(&ctx)?;
            let delay = Duration::from_millis(u64::from(ms));
            shared.timers.borrow_mut().insert(
                id,
                Timer {
                    owner,
                    when: Instant::now() + delay,
                    repeat: repeat.then_some(delay),
                    callback: Persistent::save(&ctx, callback),
                },
            );
            Ok::<_, rquickjs::Error>(id)
        },
    )?;
    let clear = Function::new(ctx.clone(), move |id: u32| {
        state.timers.borrow_mut().remove(&id);
    })?;
    let parse = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, input: String, base: Opt<String>| {
            let url = match base.0 {
                Some(base) => Url::parse(&base).and_then(|base| base.join(&input)),
                None => Url::parse(&input),
            }
            .map_err(|_| Exception::throw_type(&ctx, "Invalid URL"))?;
            parts(&ctx, &url)
        },
    )?;
    let mutate = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, input: String, field: String, value: String| {
            let mut url =
                Url::parse(&input).map_err(|_| Exception::throw_type(&ctx, "Invalid URL"))?;
            match field.as_str() {
                "protocol" => {
                    let _ = url.set_scheme(value.trim_end_matches(':'));
                }
                "host" => {
                    if let Ok(host) = Url::parse(&format!("{}://{value}/", url.scheme()))
                        && let Some(hostname) = host.host_str()
                    {
                        let _ = url.set_host(Some(hostname));
                        let _ = url.set_port(host.port());
                    }
                }
                "hostname" => {
                    let _ = url.set_host(Some(&value));
                }
                "port" => {
                    if value.is_empty() {
                        let _ = url.set_port(None);
                    } else if let Ok(port) = value.parse() {
                        let _ = url.set_port(Some(port));
                    }
                }
                "username" => {
                    let _ = url.set_username(&value);
                }
                "password" => {
                    let _ = url.set_password(Some(&value));
                }
                "pathname" => url.set_path(&value),
                "search" => url.set_query(
                    (!value.is_empty()).then(|| value.strip_prefix('?').unwrap_or(&value)),
                ),
                "hash" => url.set_fragment(
                    (!value.is_empty()).then(|| value.strip_prefix('#').unwrap_or(&value)),
                ),
                _ => return Err(Exception::throw_type(&ctx, "Invalid URL property")),
            }
            parts(&ctx, &url)
        },
    )?;
    let query_parse = Function::new(ctx.clone(), |ctx: Ctx<'js>, input: String| {
        let pairs = url::form_urlencoded::parse(input.as_bytes())
            .map(|(k, v)| [k.into_owned(), v.into_owned()])
            .collect::<Vec<_>>();
        ctx.json_parse(serde_json::to_string(&pairs).unwrap())
    })?;
    let query_encode = Function::new(ctx.clone(), |pairs: Vec<Vec<String>>| {
        let mut encoded = url::form_urlencoded::Serializer::new(String::new());
        for pair in pairs {
            if pair.len() == 2 {
                encoded.append_pair(&pair[0], &pair[1]);
            }
        }
        encoded.finish()
    })?;
    let bootstrap: Function = ctx.eval(include_str!("globals.js"))?;
    bootstrap.call((
        schedule,
        clear,
        log,
        parse,
        mutate,
        query_parse,
        query_encode,
    ))
}

fn parts<'js>(ctx: &Ctx<'js>, url: &Url) -> rquickjs::Result<Value<'js>> {
    let hostname = url.host_str().unwrap_or_default();
    let host = match url.port() {
        Some(port) => format!("{hostname}:{port}"),
        None => hostname.into(),
    };
    let value = serde_json::json!({
        "href": url.as_str(),
        "origin": url.origin().ascii_serialization(),
        "protocol": format!("{}:", url.scheme()),
        "host": host,
        "hostname": hostname,
        "port": url.port().map(|n| n.to_string()).unwrap_or_default(),
        "username": url.username(),
        "password": url.password().unwrap_or_default(),
        "pathname": url.path(),
        "search": url.query().filter(|v| !v.is_empty()).map(|v| format!("?{v}")).unwrap_or_default(),
        "hash": url.fragment().filter(|v| !v.is_empty()).map(|v| format!("#{v}")).unwrap_or_default(),
    });
    ctx.json_parse(serde_json::to_string(&value).unwrap())
}
