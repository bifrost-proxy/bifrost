//! QuickJS execution in supervised workers or on a trusted in-process path. Each instance owns a fresh runtime and heap.
//! Host bindings and their permissions belong to the caller. Interrupts are
//! cooperative and cannot preempt a blocking native callback.

pub mod os_sandbox;
pub mod pool;
mod wire;

pub use os_sandbox::{OsIsolationMode, OsIsolationReport};
pub use wire::{Handshake, PROTOCOL_V2};

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::{AsyncContext, AsyncRuntime, Context, Ctx, Runtime};

/// Types for implementing host bindings without a separate engine dependency.
pub mod js {
    pub use rquickjs::{
        context::EvalOptions, function::Rest, function::This, object::Accessor, object::Property,
        Array, AsyncContext, Ctx, Error, Function, JobError, Module, Object, Promise, Result,
        Value,
    };
}

struct Budget {
    start: Cell<Instant>,
    timeout: Duration,
    interrupted: Cell<bool>,
}

impl Budget {
    fn expired(&self) -> bool {
        self.start.get().elapsed() >= self.timeout
    }
}

/// Synchronous scripts and PAC programs. Successive calls share JS state
/// (needed by streams), but each gets a fresh execution budget.
pub struct Sandbox {
    context: Context,
    budget: Rc<Budget>,
}

impl Sandbox {
    pub fn new(memory_bytes: usize, timeout: Duration) -> js::Result<Self> {
        let runtime = Runtime::new()?;
        runtime.set_memory_limit(memory_bytes);
        let context = Context::full(&runtime)?;
        context.with(|ctx| {
            let globals = ctx.globals();
            for name in [
                "eval",
                "Function",
                "fetch",
                "XMLHttpRequest",
                "require",
                "process",
            ] {
                globals.remove(name)?;
            }
            Ok::<_, js::Error>(())
        })?;

        let budget = Rc::new(Budget {
            start: Cell::new(Instant::now()),
            timeout,
            interrupted: Cell::new(false),
        });
        let control = budget.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let expired = control.expired();
            control.interrupted.set(expired);
            expired
        })));
        Ok(Self { context, budget })
    }

    pub fn with<R>(&self, f: impl FnOnce(Ctx<'_>) -> R) -> R {
        self.budget.interrupted.set(false);
        self.budget.start.set(Instant::now());
        self.context.with(f)
    }

    /// Whether the engine actually interrupted the last call.
    pub fn interrupted(&self) -> bool {
        self.budget.interrupted.get()
    }

    /// Also detects elapsed time in host calls and short programs for which
    /// QuickJS did not poll the interrupt handler.
    pub fn expired(&self) -> bool {
        self.budget.expired()
    }
}

/// Create a persistent async session with standard JS built-ins. The session
/// owner supplies its deadline and cancellation check for each evaluation.
pub async fn async_session(
    memory_bytes: usize,
    stack_bytes: usize,
    interrupt: impl FnMut() -> bool + 'static,
) -> js::Result<AsyncContext> {
    let runtime = AsyncRuntime::new()?;
    runtime.set_memory_limit(memory_bytes).await;
    runtime.set_max_stack_size(stack_bytes).await;
    runtime
        .set_interrupt_handler(Some(Box::new(interrupt)))
        .await;
    AsyncContext::full(&runtime).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMORY: usize = 4 * 1024 * 1024;

    #[test]
    fn isolated_heaps_and_no_ambient_host_bindings() {
        let a = Sandbox::new(MEMORY, Duration::from_secs(1)).unwrap();
        let b = Sandbox::new(MEMORY, Duration::from_secs(1)).unwrap();
        a.with(|ctx| ctx.eval::<(), _>("globalThis.counter = 3"))
            .unwrap();
        assert_eq!(a.with(|ctx| ctx.eval::<i32, _>("++counter")).unwrap(), 4);
        assert!(b.with(|ctx| ctx.eval::<bool, _>(
            "['counter','eval','Function','process','require','fetch','XMLHttpRequest','file','net','browser','computer'].every(k => !(k in globalThis))"
        )).unwrap());
    }

    #[test]
    fn interrupt_and_renew_budget_on_next_call() {
        let sandbox = Sandbox::new(MEMORY, Duration::from_millis(20)).unwrap();
        assert!(sandbox
            .with(|ctx| ctx.eval::<(), _>("for (;;) {}"))
            .is_err());
        assert!(sandbox.interrupted());
        assert!(sandbox.expired());
        assert_eq!(sandbox.with(|ctx| ctx.eval::<i32, _>("6 * 7")).unwrap(), 42);
        assert!(!sandbox.interrupted());
    }

    #[test]
    fn heap_limit_rejects_large_buffer() {
        let sandbox = Sandbox::new(MEMORY, Duration::from_secs(1)).unwrap();
        assert!(sandbox
            .with(|ctx| ctx.eval::<(), _>("new ArrayBuffer(8388608)"))
            .is_err());
        assert!(!sandbox.interrupted());
    }

    #[tokio::test]
    async fn async_session_preserves_builtins_and_honors_cancellation() {
        let cancel = Rc::new(Cell::new(false));
        let flag = cancel.clone();
        let session = async_session(MEMORY, 1024 * 1024, move || flag.get())
            .await
            .unwrap();
        session
            .with(|ctx| {
                assert_eq!(ctx.eval::<i32, _>("eval('21 * 2')").unwrap(), 42);
                assert!(ctx.eval::<(), _>("new ArrayBuffer(8388608)").is_err());
                cancel.set(true);
                assert!(ctx.eval::<(), _>("while (true) {}").is_err());
            })
            .await;
    }
}
