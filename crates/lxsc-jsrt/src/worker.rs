use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rquickjs::{
    Coerced, Context, Ctx, Exception, Function, Object, Persistent, Promise, Runtime, Value,
    function::{Args, This},
};
use serde_json::Value as Json;
use tokio::sync::{mpsc, oneshot};

use crate::{
    Callbacks, CancellationToken, HttpClient, JsError, JsException, RuntimeOptions, Script,
    gate::Permit,
};

pub(crate) enum Operation {
    Initialize {
        scripts: Vec<Script>,
        wait_for_inited: Option<Duration>,
    },
    Call {
        function: String,
        args: Vec<Json>,
    },
}

pub(crate) enum Command {
    Request(Request),
    Wake,
}

pub(crate) struct Request {
    pub operation: Operation,
    pub scope: Arc<Scope>,
    pub reply: oneshot::Sender<Result<Json, JsError>>,
    pub permit: Permit,
}

pub(crate) struct Scope {
    pub id: u64,
    pub cancelled: CancellationToken,
    deadline: Mutex<Option<Instant>>,
    initializing: CellSafeBool,
}

// 归属由外部线程取消，由 JS 线程提升为初始化后台任务。
type CellSafeBool = std::sync::atomic::AtomicBool;

impl Scope {
    pub fn new(id: u64, deadline: Instant) -> Self {
        Self {
            id,
            cancelled: CancellationToken::new(),
            deadline: Mutex::new(Some(deadline)),
            initializing: CellSafeBool::new(false),
        }
    }

    fn error(&self, lifetime: &CancellationToken) -> Option<JsError> {
        if lifetime.is_cancelled() {
            Some(JsError::Closed)
        } else if self
            .deadline
            .lock()
            .unwrap()
            .is_some_and(|when| Instant::now() >= when)
        {
            Some(JsError::Timeout)
        } else if self.cancelled.is_cancelled() {
            Some(JsError::Cancelled)
        } else {
            None
        }
    }

    fn promote(&self) {
        *self.deadline.lock().unwrap() = None;
    }
}

pub(crate) struct CancelGuard {
    scope: Arc<Scope>,
    sender: mpsc::UnboundedSender<Command>,
    active: bool,
}

impl CancelGuard {
    pub fn new(scope: Arc<Scope>, sender: mpsc::UnboundedSender<Command>) -> Self {
        Self {
            scope,
            sender,
            active: true,
        }
    }
    pub fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.active {
            self.scope.cancelled.cancel();
            let _ = self.sender.send(Command::Wake);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Timer {
    pub owner: Arc<Scope>,
    pub when: Instant,
    pub repeat: Option<Duration>,
    pub callback: Persistent<Function<'static>>,
}

pub(crate) struct FetchTask {
    pub owner: Arc<Scope>,
    pub cancelled: CancellationToken,
    pub callback: Persistent<Function<'static>>,
}

pub(crate) type FetchCompletion = (u32, Result<crate::fetch::Response, crate::fetch::Failure>);

pub(crate) struct State {
    pub options: RuntimeOptions,
    pub lifetime: CancellationToken,
    pub callbacks: Callbacks,
    current: RefCell<Option<Arc<Scope>>>,
    next_resource: Cell<u32>,
    pub timers: RefCell<HashMap<u32, Timer>>,
    pub fetches: RefCell<HashMap<u32, FetchTask>>,
    pub network: tokio::runtime::Handle,
    pub completed: mpsc::UnboundedSender<FetchCompletion>,
    pub network_tasks: RefCell<HashMap<u32, tokio::task::JoinHandle<()>>>,
    inited: RefCell<HashMap<u64, Json>>,
}

impl State {
    pub fn check(&self, ctx: &Ctx<'_>) -> rquickjs::Result<()> {
        if self.lifetime.is_cancelled()
            || self
                .current
                .borrow()
                .as_ref()
                .is_some_and(|scope| scope.error(&self.lifetime).is_some())
        {
            Err(Exception::throw_message(ctx, "JS 调用已结束"))
        } else {
            Ok(())
        }
    }

    pub fn owner(&self, ctx: &Ctx<'_>) -> rquickjs::Result<Arc<Scope>> {
        self.check(ctx)?;
        self.current
            .borrow()
            .clone()
            .ok_or_else(|| Exception::throw_message(ctx, "没有活动的 JS 调用"))
    }

    pub fn reserve(&self, ctx: &Ctx<'_>) -> rquickjs::Result<u32> {
        if self.timers.borrow().len() + self.fetches.borrow().len()
            >= self.options.max_pending_resources
        {
            let error = Exception::from_message(ctx.clone(), "JS 资源额度已满")?;
            error.as_object().set("code", "EBUSY")?;
            return Err(error.throw());
        }
        let id = self
            .next_resource
            .get()
            .checked_add(1)
            .ok_or_else(|| Exception::throw_range(ctx, "资源标识耗尽"))?;
        self.next_resource.set(id);
        Ok(id)
    }

    pub fn log(&self, level: &str, message: &str) {
        if let Some(log) = &self.callbacks.log {
            log(level, message);
        }
    }

    fn enter(&self, scope: Arc<Scope>) -> Enter<'_> {
        let previous = self.current.replace(Some(scope));
        Enter {
            state: self,
            previous,
        }
    }

    fn cancel_resources(&self, scope: &Scope) {
        self.timers
            .borrow_mut()
            .retain(|_, timer| timer.owner.id != scope.id);
        self.fetches.borrow_mut().retain(|_, task| {
            if task.owner.id == scope.id {
                task.cancelled.cancel();
                false
            } else {
                true
            }
        });
        self.inited.borrow_mut().remove(&scope.id);
    }

    fn clean_resources(&self) {
        self.timers
            .borrow_mut()
            .retain(|_, timer| timer.owner.error(&self.lifetime).is_none());
        self.fetches.borrow_mut().retain(|_, task| {
            if task.owner.error(&self.lifetime).is_some() {
                task.cancelled.cancel();
                false
            } else {
                true
            }
        });
    }
}

struct Enter<'a> {
    state: &'a State,
    previous: Option<Arc<Scope>>,
}
impl Drop for Enter<'_> {
    fn drop(&mut self) {
        self.state.current.replace(self.previous.take());
    }
}

enum PendingMode {
    Call(Persistent<Promise<'static>>),
    Initialize { wait_until: Option<Instant> },
}

struct Pending {
    scope: Arc<Scope>,
    reply: oneshot::Sender<Result<Json, JsError>>,
    _permit: Permit,
    mode: PendingMode,
}

struct Worker {
    // Rust 按声明顺序析构字段；所有 Persistent 必须先于 context/runtime 释放。
    promise: Persistent<Object<'static>>,
    resolve: Persistent<Function<'static>>,
    pending: HashMap<u64, Pending>,
    state: Rc<State>,
    context: Context,
    runtime: Runtime,
}

pub(crate) fn run(
    http: HttpClient,
    options: RuntimeOptions,
    callbacks: Callbacks,
    lifetime: CancellationToken,
    network: tokio::runtime::Handle,
    commands: mpsc::UnboundedReceiver<Command>,
    ready: oneshot::Sender<Result<(), JsError>>,
) {
    let executor = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(executor) => executor,
        Err(e) => {
            let _ = ready.send(Err(JsError::Engine(e.to_string())));
            return;
        }
    };
    executor.block_on(async move {
        let (completed, completions) = mpsc::unbounded_channel();
        let state = Rc::new(State {
            options,
            lifetime,
            callbacks,
            current: RefCell::new(None),
            next_resource: Cell::new(0),
            timers: RefCell::new(HashMap::new()),
            fetches: RefCell::new(HashMap::new()),
            network,
            completed,
            network_tasks: RefCell::new(HashMap::new()),
            inited: RefCell::new(HashMap::new()),
        });
        match Worker::new(state.clone(), http) {
            Ok(mut worker) => {
                if ready.send(Ok(())).is_ok() {
                    worker.drive(commands, completions).await;
                }
                worker.stop();
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        }
    });
}

impl Worker {
    fn new(state: Rc<State>, http: HttpClient) -> Result<Self, JsError> {
        let runtime = Runtime::new().map_err(|e| JsError::Engine(e.to_string()))?;
        runtime.set_memory_limit(state.options.memory_limit);
        runtime.set_max_stack_size(state.options.stack_limit);
        let shared = state.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            shared.lifetime.is_cancelled()
                || shared
                    .current
                    .borrow()
                    .as_ref()
                    .is_some_and(|scope| scope.error(&shared.lifetime).is_some())
        })));
        let context = Context::full(&runtime).map_err(|e| JsError::Engine(e.to_string()))?;
        let (promise, resolve) = context.with(|ctx| {
            checked(&ctx, install(&ctx, state.clone(), http))?;
            let promise: Object = checked(&ctx, ctx.globals().get("Promise"))?;
            let resolve: Function = checked(&ctx, promise.get("resolve"))?;
            Ok::<_, JsError>((
                Persistent::save(&ctx, promise),
                Persistent::save(&ctx, resolve),
            ))
        })?;
        Ok(Self {
            context,
            runtime,
            state,
            pending: HashMap::new(),
            promise,
            resolve,
        })
    }

    /// 每个宏任务后排空到底，发生中断也继续清空残留 jobs，绝不带入下一次调用。
    fn drain(&self) -> Result<(), JsError> {
        let mut error = None;
        loop {
            match self.runtime.execute_pending_job() {
                Ok(false) => return error.map_or(Ok(()), Err),
                Ok(true) => (),
                Err(job) => {
                    let found = job.0.with(|ctx| exception(&ctx, ctx.catch()));
                    if error.is_none() {
                        error = Some(found);
                    }
                }
            }
        }
    }

    fn start(&mut self, request: Request) {
        let Request {
            operation,
            scope,
            reply,
            permit: _permit,
        } = request;
        if let Some(error) = scope.error(&self.state.lifetime) {
            drop(_permit);
            let _ = reply.send(Err(error));
            return;
        }
        let result = {
            let _enter = self.state.enter(scope.clone());
            let result = match operation {
                Operation::Initialize {
                    scripts,
                    wait_for_inited,
                } => {
                    scope
                        .initializing
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    let mut result = Ok(());
                    for script in scripts {
                        let evaluated = self.context.with(|ctx| {
                            let mut options = rquickjs::context::EvalOptions::default();
                            options.filename = Some(script.name);
                            checked(
                                &ctx,
                                ctx.eval_with_options::<Value, _>(
                                    script.source.as_bytes(),
                                    options,
                                ),
                            )
                            .map(|_| ())
                        });
                        // Context::with 持有引擎锁，必须离开它以后再驱动 runtime 的 jobs。
                        result = evaluated.and(self.drain());
                        if result.is_err() {
                            break;
                        }
                    }
                    result.map(|()| PendingMode::Initialize {
                        wait_until: wait_for_inited.map(|wait| Instant::now() + wait),
                    })
                }
                Operation::Call { function, args } => self.context.with(|ctx| {
                    let callable: Function = checked(&ctx, ctx.globals().get(function.as_str()))?;
                    let mut arguments = Args::new(ctx.clone(), args.len());
                    for argument in args {
                        let argument = checked(
                            &ctx,
                            ctx.json_parse(serde_json::to_string(&argument).unwrap()),
                        )?;
                        checked(&ctx, arguments.push_arg(argument))?;
                    }
                    let result: Value = checked(&ctx, arguments.apply(&callable))?;
                    let promise = checked(&ctx, self.promise.clone().restore(&ctx))?;
                    let resolve = checked(&ctx, self.resolve.clone().restore(&ctx))?;
                    let pending: Promise = checked(&ctx, resolve.call((This(promise), result)))?;
                    Ok(PendingMode::Call(Persistent::save(&ctx, pending)))
                }),
            };
            let drained = self.drain();
            result.and_then(|mode| drained.map(|()| mode))
        };
        let result = scope.error(&self.state.lifetime).map_or(result, Err);
        match result {
            Ok(mode) => {
                self.pending.insert(
                    scope.id,
                    Pending {
                        scope,
                        reply,
                        _permit,
                        mode,
                    },
                );
            }
            Err(error) => {
                scope.cancelled.cancel();
                self.state.cancel_resources(&scope);
                drop(_permit);
                let _ = reply.send(Err(error));
            }
        }
    }

    fn poll_results(&mut self) {
        let ids = self.pending.keys().copied().collect::<Vec<_>>();
        for id in ids {
            let pending = &self.pending[&id];
            let result = if let Some(error) = pending.scope.error(&self.state.lifetime) {
                Some(Err(error))
            } else {
                match &pending.mode {
                    PendingMode::Initialize { wait_until } => {
                        let inited = self.state.inited.borrow_mut().remove(&id);
                        if inited.is_some() || wait_until.is_none() {
                            Some(Ok(inited.unwrap_or(Json::Null)))
                        } else if wait_until.is_some_and(|when| Instant::now() >= when) {
                            Some(Err(JsError::Timeout))
                        } else {
                            None
                        }
                    }
                    PendingMode::Call(promise) => {
                        let _enter = self.state.enter(pending.scope.clone());
                        let result = self.context.with(|ctx| {
                            let promise = promise
                                .clone()
                                .restore(&ctx)
                                .map_err(|e| JsError::Engine(e.to_string()))?;
                            promise
                                .result::<Value>()
                                .map(|v| checked(&ctx, v).and_then(|v| json(&ctx, v)))
                                .transpose()
                        });
                        let drained = self.drain();
                        match result {
                            Ok(Some(value)) => Some(drained.map(|()| value)),
                            Ok(None) => drained.err().map(Err),
                            Err(error) => Some(Err(error)),
                        }
                    }
                }
            };
            if let Some(mut result) = result {
                let Pending {
                    scope,
                    reply,
                    _permit,
                    mode,
                } = self.pending.remove(&id).unwrap();
                if let Some(error) = scope.error(&self.state.lifetime) {
                    result = Err(error);
                }
                if matches!(mode, PendingMode::Initialize { .. }) && result.is_ok() {
                    scope.promote();
                    scope
                        .initializing
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                } else {
                    scope.cancelled.cancel();
                    self.state.cancel_resources(&scope);
                }
                // 回包会唤醒另一个线程；必须先归还额度，才能立即串接下一次调用。
                drop(_permit);
                let _ = reply.send(result);
            }
        }
    }

    fn timer(&mut self) -> bool {
        let due = self
            .state
            .timers
            .borrow()
            .iter()
            .filter(|(_, timer)| timer.when <= Instant::now())
            .min_by_key(|(id, timer)| (timer.when, **id))
            .map(|(id, _)| *id);
        let Some(id) = due else {
            return false;
        };
        let timer = self.state.timers.borrow_mut().remove(&id).unwrap();
        if timer.owner.error(&self.state.lifetime).is_some() {
            return true;
        }
        if let Some(repeat) = timer.repeat {
            let mut next = timer.clone();
            next.when = Instant::now() + repeat;
            self.state.timers.borrow_mut().insert(id, next);
        }
        let _enter = self.state.enter(timer.owner.clone());
        let result = self.context.with(|ctx| {
            let callback = checked(&ctx, timer.callback.restore(&ctx))?;
            checked(&ctx, callback.call::<_, ()>(()))
        });
        let result = result.and(self.drain());
        if let Err(error) = result
            && timer.owner.error(&self.state.lifetime).is_none()
        {
            self.state.log("error", &format!("定时器回调异常：{error}"));
        }
        true
    }

    fn fetched(&mut self, id: u32, result: Result<crate::fetch::Response, crate::fetch::Failure>) {
        self.state.network_tasks.borrow_mut().remove(&id);
        let task = self.state.fetches.borrow_mut().remove(&id);
        let Some(task) = task else {
            return;
        };
        if task.owner.error(&self.state.lifetime).is_some() {
            return;
        }
        let _enter = self.state.enter(task.owner.clone());
        let delivered = self.context.with(|ctx| {
            let callback = checked(&ctx, task.callback.restore(&ctx))?;
            checked(&ctx, crate::fetch::deliver(&ctx, callback, result))
        });
        let delivered = delivered.and(self.drain());
        if let Err(error) = delivered
            && task.owner.error(&self.state.lifetime).is_none()
        {
            self.state.log("error", &format!("HTTP 回调异常：{error}"));
        }
    }

    fn next_wake(&self) -> Instant {
        let mut when = Instant::now() + Duration::from_secs(60);
        for pending in self.pending.values() {
            if let Some(deadline) = *pending.scope.deadline.lock().unwrap() {
                when = when.min(deadline);
            }
            if let PendingMode::Initialize {
                wait_until: Some(deadline),
            } = pending.mode
            {
                when = when.min(deadline);
            }
        }
        for timer in self.state.timers.borrow().values() {
            when = when.min(timer.when);
        }
        when
    }

    async fn drive(
        &mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        mut completions: mpsc::UnboundedReceiver<FetchCompletion>,
    ) {
        loop {
            self.poll_results();
            self.state.clean_resources();
            if self.state.lifetime.is_cancelled() {
                break;
            }
            tokio::select! {
                () = self.state.lifetime.cancelled() => break,
                command = commands.recv() => match command {
                    Some(Command::Request(request)) => self.start(request),
                    Some(Command::Wake) => (),
                    None => break,
                },
                Some((id, result)) = completions.recv() => self.fetched(id, result),
                () = tokio::time::sleep_until(self.next_wake().into()) => { self.timer(); },
            }
            // 高频 interval 也必须给通道与网络驱动机会，不能连续到点时饿死其它宏任务。
            tokio::task::yield_now().await;
        }
        // 完成通道在退出时释放尚未消费的正文和 SDK 出站额度。
    }

    fn stop(&mut self) {
        self.state.lifetime.cancel();
        self.state.clean_resources();
        for (_, task) in self.state.network_tasks.borrow_mut().drain() {
            task.abort();
        }
        for (_, pending) in self.pending.drain() {
            let Pending { reply, _permit, .. } = pending;
            drop(_permit);
            let _ = reply.send(Err(JsError::Closed));
        }
        self.state.inited.borrow_mut().clear();
        // JS 值和 callback 持有的 Rc 必须先于 runtime 释放。
        self.runtime.set_interrupt_handler(None);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn install<'js>(ctx: &Ctx<'js>, state: Rc<State>, http: HttpClient) -> rquickjs::Result<()> {
    let host = Object::new(ctx.clone())?;
    let shared = state.clone();
    let log = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, level: Coerced<String>, message: Coerced<String>| {
            shared.check(&ctx)?;
            shared.log(&level.0, &message.0);
            Ok::<_, rquickjs::Error>(())
        },
    )?;
    host.set("log", log.clone())?;
    let shared = state.clone();
    host.set(
        "inited",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, payload: Coerced<String>| {
                let owner = shared.owner(&ctx)?;
                if owner
                    .initializing
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    let value = serde_json::from_str(&payload.0)
                        .map_err(|_| Exception::throw_type(&ctx, "inited 不是合法 JSON"))?;
                    shared.inited.borrow_mut().entry(owner.id).or_insert(value);
                }
                if let Some(callback) = &shared.callbacks.inited {
                    callback(&payload.0);
                }
                Ok::<_, rquickjs::Error>(())
            },
        )?,
    )?;
    let shared = state.clone();
    host.set(
        "updateAlert",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, payload: Coerced<String>| {
                shared.check(&ctx)?;
                if let Some(callback) = &shared.callbacks.update_alert {
                    callback(&payload.0);
                }
                Ok::<_, rquickjs::Error>(())
            },
        )?,
    )?;
    crate::codec::install(ctx, &host, state.clone())?;
    crate::fetch::install(ctx, &host, state.clone(), http)?;
    ctx.globals().set("__host", host)?;
    crate::globals::install(ctx, state, log)
}

pub(crate) fn checked<'js, T>(ctx: &Ctx<'js>, result: rquickjs::Result<T>) -> Result<T, JsError> {
    result.map_err(|error| {
        if matches!(error, rquickjs::Error::Exception) {
            exception(ctx, ctx.catch())
        } else {
            JsError::Engine(error.to_string())
        }
    })
}

fn exception<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> JsError {
    let object = value.as_object();
    let message = object
        .and_then(|o| {
            o.get::<_, Option<Coerced<String>>>("message")
                .ok()
                .flatten()
        })
        .map(|v| v.0)
        .unwrap_or_else(|| {
            value
                .get::<Coerced<String>>()
                .map(|v| v.0)
                .unwrap_or_else(|_| "脚本异常".into())
        });
    let code = object
        .and_then(|o| o.get::<_, Option<Coerced<String>>>("code").ok().flatten())
        .map(|v| v.0);
    let retry_after = object
        .and_then(|o| {
            o.get::<_, Option<Coerced<i64>>>("retryAfter")
                .ok()
                .flatten()
        })
        .map(|v| v.0);
    let stack = object
        .and_then(|o| o.get::<_, Option<Coerced<String>>>("stack").ok().flatten())
        .map(|v| v.0);
    // 属性 getter 本身可能抛异常；消费掉，不能污染下一次进入。
    let _ = ctx.catch();
    JsError::Exception(JsException {
        message,
        code,
        retry_after,
        stack,
    })
}

fn json<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Json, JsError> {
    let text = checked(ctx, ctx.json_stringify(value))?;
    match text {
        Some(text) => {
            let text = checked(ctx, text.to_string())?;
            serde_json::from_str(&text)
                .map_err(|e| JsError::Engine(format!("JS 返回的 JSON 不合法：{e}")))
        }
        None => Ok(Json::Null),
    }
}
