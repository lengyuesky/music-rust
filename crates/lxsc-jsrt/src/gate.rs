use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::Notify;

use crate::{CallOptions, JsError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateConfig {
    pub max_running: usize,
    pub max_queued: usize,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            max_running: 16,
            max_queued: 128,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateSnapshot {
    pub running: usize,
    pub queued: usize,
    pub config: GateConfig,
}

/// 所有环境共享时就是进程级并发闸。重新配置不清零在途计数。
#[derive(Clone)]
pub struct CallGate(Arc<Inner>);

struct Inner {
    state: Mutex<GateSnapshot>,
    released: Notify,
}

impl CallGate {
    pub fn new(config: GateConfig) -> Result<Self, JsError> {
        validate(config)?;
        Ok(Self(Arc::new(Inner {
            state: Mutex::new(GateSnapshot {
                running: 0,
                queued: 0,
                config,
            }),
            released: Notify::new(),
        })))
    }

    pub fn global() -> Self {
        static GLOBAL: OnceLock<CallGate> = OnceLock::new();
        GLOBAL
            .get_or_init(|| CallGate::new(GateConfig::default()).unwrap())
            .clone()
    }

    pub fn configure(&self, config: GateConfig) -> Result<(), JsError> {
        validate(config)?;
        self.0.state.lock().unwrap().config = config;
        self.0.released.notify_waiters();
        Ok(())
    }

    pub fn snapshot(&self) -> GateSnapshot {
        *self.0.state.lock().unwrap()
    }

    pub(crate) async fn enter(&self, options: &CallOptions) -> Result<Permit, JsError> {
        options.check()?;
        let mut queue = {
            let mut state = self.0.state.lock().unwrap();
            // 已有排队者时统一计入排队额度，避免新请求绕过排队上限。
            if state.running < state.config.max_running && state.queued == 0 {
                state.running += 1;
                return Ok(Permit(self.clone()));
            }
            if state.queued >= state.config.max_queued {
                return Err(JsError::Busy);
            }
            state.queued += 1;
            Queue {
                gate: self.clone(),
                active: true,
            }
        };
        loop {
            let released = self.0.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            options.check()?;
            {
                let mut state = self.0.state.lock().unwrap();
                if state.running < state.config.max_running {
                    state.running += 1;
                    state.queued -= 1;
                    queue.active = false;
                    return Ok(Permit(self.clone()));
                }
            }
            tokio::select! {
                biased;
                () = options.cancellation.cancelled() => return Err(JsError::Cancelled),
                () = tokio::time::sleep_until(options.deadline.into()) => return Err(JsError::Timeout),
                () = &mut released => (),
            }
        }
    }
}

fn validate(config: GateConfig) -> Result<(), JsError> {
    if config.max_running == 0 {
        Err(JsError::InvalidOptions("max_running 必须大于零".into()))
    } else {
        Ok(())
    }
}

pub(crate) struct Permit(CallGate);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.0.state.lock().unwrap().running -= 1;
        self.0.0.released.notify_waiters();
    }
}

struct Queue {
    gate: CallGate,
    active: bool,
}

impl Drop for Queue {
    fn drop(&mut self) {
        if self.active {
            self.gate.0.state.lock().unwrap().queued -= 1;
            self.gate.0.released.notify_waiters();
        }
    }
}
