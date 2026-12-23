//! Execute one pre-bundled ES module in a fresh isolate. V8 local handles
//! never live across a Rust await. Only the bridge can schedule asynchronous
//! work, so a pending promise with no operations left cannot make progress.

use crate::{InvokeError, Limits, LogLine, bridge::Bridge, ops::EngineOpState, v8_alloc};
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize},
};
use v8::{Global, Local, PinScope};

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("failed to initialize the handler isolate")]
    Bootstrap,
    #[error("unable to compile the handler bundle")]
    Load,
    #[error("handler bundles must be self-contained")]
    Imports,
    #[error("failed to evaluate the handler module")]
    Evaluate,
    #[error("handler threw an exception")]
    Call,
    #[error("handler promise rejected")]
    Rejected,
    #[error("handler left a promise pending with no work to resolve it")]
    Pending,
    #[error("failed to deliver an operation result")]
    Operation,
}

pub(super) struct Runtime {
    // Globals and outstanding operations must drop before the isolate.
    context: Global<v8::Context>,
    bridge: Rc<Bridge>,
    isolate: v8::OwnedIsolate,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        v8_alloc::unwatch_heap(&mut self.isolate);
        self.isolate.remove_slot::<Rc<Bridge>>();
    }
}

impl Runtime {
    pub fn new(
        limits: Limits,
        usage: Arc<AtomicUsize>,
        terminated: Arc<AtomicBool>,
        state: EngineOpState,
    ) -> Result<Self, EngineError> {
        crate::ensure_platform_initialized();
        let (allocator, budget) =
            v8_alloc::capped_array_buffer_allocator(limits.max_array_buffer_bytes, usage);
        let params = v8::CreateParams::default()
            .array_buffer_allocator(allocator)
            .heap_limits(limits.max_heap_bytes, limits.max_heap_bytes);
        let mut isolate = v8::Isolate::new(params);
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        let (context, bridge) = {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, v8::ContextOptions::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            v8::tc_scope!(let scope, scope);
            let bridge = Bridge::install(scope, state, budget).ok_or(EngineError::Bootstrap)?;
            (Global::new(scope, context), bridge)
        };
        v8_alloc::watch_heap(&mut isolate, terminated);
        Ok(Self {
            context,
            bridge,
            isolate,
        })
    }

    pub fn handle(&self) -> v8::IsolateHandle {
        self.isolate.thread_safe_handle()
    }

    pub fn logs(&self) -> Vec<LogLine> {
        let state = self.bridge.state.borrow();
        state.emit_dropped_log_record_if_needed();
        state.logs.clone()
    }

    fn enter<T>(
        &mut self,
        action: impl FnOnce(&mut PinScope) -> Result<T, InvokeError>,
    ) -> Result<T, InvokeError> {
        v8::scope!(let scope, &mut self.isolate);
        let context = Local::new(scope, &self.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        v8::tc_scope!(let scope, scope);
        let value = action(scope)?;
        if scope.has_caught() || scope.has_terminated() {
            return Err(EngineError::Call.into());
        }
        Ok(value)
    }

    #[allow(
        clippy::future_not_send,
        reason = "the isolate stays on the invoking thread"
    )]
    pub async fn invoke(
        &mut self,
        bundle: &str,
        export: &str,
        event: &serde_json::Value,
    ) -> Result<serde_json::Value, InvokeError> {
        let (module, evaluated) = self.enter(|scope| evaluate(scope, bundle))?;
        self.settle(evaluated, true).await?;
        let value = self.enter(|scope| call(scope, &module, export, event))?;
        let value = self.settle(value, false).await?;
        // Result getters and toJSON methods are user code. They must never
        // gain a second opportunity to write outputs or start a request.
        self.bridge.state.borrow_mut().closed = true;
        self.enter(|scope| read_result(scope, &value))
    }

    #[allow(
        clippy::future_not_send,
        reason = "the isolate stays on the invoking thread"
    )]
    async fn settle(
        &mut self,
        value: Global<v8::Value>,
        drain_operations: bool,
    ) -> Result<Global<v8::Value>, InvokeError> {
        let bridge = Rc::clone(&self.bridge);
        let deadline = bridge.state.borrow().deadline;
        loop {
            let ready = self.enter(|scope| {
                scope.perform_microtask_checkpoint();
                if bridge.rejected() {
                    return Err(EngineError::Rejected.into());
                }
                let local = Local::new(scope, &value);
                let Ok(promise) = Local::<v8::Promise>::try_from(local) else {
                    return Ok(Some(Global::new(scope, local)));
                };
                match promise.state() {
                    v8::PromiseState::Fulfilled => {
                        Ok(Some(Global::new(scope, promise.result(scope))))
                    }
                    v8::PromiseState::Rejected => Err(EngineError::Rejected.into()),
                    v8::PromiseState::Pending => Ok(None),
                }
            })?;
            if let Some(result) = ready
                && (!drain_operations || bridge.is_idle())
            {
                return Ok(result);
            }
            let completion = tokio::time::timeout_at(deadline.into(), bridge.next())
                .await
                .map_err(|_| InvokeError::Timeout)?
                .ok_or(EngineError::Pending)?;
            self.enter(|scope| {
                bridge
                    .resolve(scope, completion)
                    .ok_or_else(|| EngineError::Operation.into())
            })?;
        }
    }
}

const fn deny_import<'s>(
    _: Local<'s, v8::Context>,
    _: Local<'s, v8::String>,
    _: Local<'s, v8::FixedArray>,
    _: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    None
}

fn evaluate(
    scope: &mut PinScope,
    bundle: &str,
) -> Result<(Global<v8::Module>, Global<v8::Value>), InvokeError> {
    let code = v8::String::new(scope, bundle).ok_or(EngineError::Load)?;
    let name =
        v8::String::new(scope, "file:///apsides-engine/handler.js").ok_or(EngineError::Load)?;
    let origin = v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        true,
        None,
    );
    let mut src = v8::script_compiler::Source::new(code, Some(&origin));
    let module = v8::script_compiler::compile_module(scope, &mut src).ok_or(EngineError::Load)?;
    if module.get_module_requests().length() != 0
        || module.instantiate_module(scope, deny_import) != Some(true)
    {
        return Err(EngineError::Imports.into());
    }
    let value = module.evaluate(scope).ok_or(EngineError::Evaluate)?;
    Ok((Global::new(scope, module), Global::new(scope, value)))
}

fn call(
    scope: &mut PinScope,
    module: &Global<v8::Module>,
    export: &str,
    event: &serde_json::Value,
) -> Result<Global<v8::Value>, InvokeError> {
    let module = Local::new(scope, module);
    let namespace = Local::<v8::Object>::try_from(module.get_module_namespace())
        .map_err(|_| EngineError::Evaluate)?;
    let key = v8::String::new(scope, export).ok_or(EngineError::Call)?;
    if namespace.has_own_property(scope, key.into()) != Some(true) {
        return Err(InvokeError::ExportNotFound(export.to_owned()));
    }
    let function = namespace.get(scope, key.into()).ok_or(EngineError::Call)?;
    let function = Local::<v8::Function>::try_from(function)
        .map_err(|_| InvokeError::ExportNotCallable(export.to_owned()))?;
    let text =
        serde_json::to_string(event).map_err(|err| InvokeError::EventMarshal(err.to_string()))?;
    let event = v8::String::new(scope, &text)
        .and_then(|text| v8::json::parse(scope, text))
        .ok_or_else(|| InvokeError::EventMarshal("invalid event JSON".to_owned()))?;
    let receiver = v8::undefined(scope).into();
    let value = function
        .call(scope, receiver, &[event])
        .ok_or(EngineError::Call)?;
    Ok(Global::new(scope, value))
}

fn read_result(
    scope: &mut PinScope,
    value: &Global<v8::Value>,
) -> Result<serde_json::Value, InvokeError> {
    let local = Local::new(scope, value);
    if local.is_null_or_undefined() {
        return Ok(serde_json::Value::Null);
    }
    let text = v8::json::stringify(scope, local)
        .ok_or_else(|| InvokeError::ResultMarshal("expected a JSON result".to_owned()))?;
    serde_json::from_str(&text.to_rust_string_lossy(scope))
        .map_err(|err| InvokeError::ResultMarshal(err.to_string()))
}
