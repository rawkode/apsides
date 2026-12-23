//! The only native functions provided to the bootstrap. Keep V8 handles on
//! the isolate thread and release every state borrow before re-entering JS.

use crate::ops::{self, EngineOpState, FetchOutcome, FetchRequestArgs};
use crate::v8_alloc::CappedAllocatorState;
use futures_util::{FutureExt, Stream, future::LocalBoxFuture, stream::FuturesUnordered};
use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use v8::{FunctionCallbackArguments as Args, Global, Local, PinScope, ReturnValue};

type Completion = (Global<v8::PromiseResolver>, FetchOutcome);
type Pending = FuturesUnordered<LocalBoxFuture<'static, Completion>>;

pub(super) struct Bridge {
    pub state: Rc<RefCell<EngineOpState>>,
    pending: RefCell<Pending>,
    unhandled: Cell<usize>,
    buffer: Global<v8::Function>,
    budget: Arc<CappedAllocatorState>,
    uncaught: Cell<bool>,
}

impl Bridge {
    pub fn install(
        scope: &mut PinScope,
        state: EngineOpState,
        budget: Arc<CappedAllocatorState>,
    ) -> Option<Rc<Self>> {
        // Capture the original constructor before running the guard. Responses
        // allocate through the same capped allocator as handler-created buffers.
        let key = v8::String::new(scope, "ArrayBuffer")?;
        let global = scope.get_current_context().global(scope);
        let ctor = Local::<v8::Function>::try_from(global.get(scope, key.into())?).ok()?;
        let host = Rc::new(Self {
            state: Rc::new(RefCell::new(state)),
            pending: RefCell::default(),
            unhandled: Cell::new(0),
            buffer: Global::new(scope, ctor),
            budget,
            uncaught: Cell::new(false),
        });
        scope.set_promise_reject_callback(record_rejection);
        if !scope.add_message_listener(record_uncaught) {
            return None;
        }
        let script = v8::String::new(scope, include_str!("bootstrap.js"))?;
        let factory = v8::Script::compile(scope, script, None)?.run(scope)?;
        let factory = Local::<v8::Function>::try_from(factory).ok()?;
        let callbacks = [
            v8::Function::new(scope, fetch)?.into(),
            v8::Function::new(scope, output)?.into(),
            v8::Function::new(scope, log)?.into(),
        ];
        let receiver = v8::undefined(scope).into();
        factory.call(scope, receiver, &callbacks)?;
        scope.set_slot(Rc::clone(&host));
        Some(host)
    }

    pub const fn rejected(&self) -> bool {
        self.uncaught.get() || self.unhandled.get() != 0
    }

    pub fn is_idle(&self) -> bool {
        self.pending.borrow().is_empty()
    }

    #[allow(
        clippy::future_not_send,
        reason = "operation handles are local to this isolate"
    )]
    pub async fn next(&self) -> Option<Completion> {
        poll_fn(|cx| Pin::new(&mut *self.pending.borrow_mut()).poll_next(cx)).await
    }

    pub fn resolve(&self, scope: &mut PinScope, completion: Completion) -> Option<()> {
        let (resolver, outcome) = completion;
        let resolver = Local::new(scope, &resolver);
        let value = json_value(scope, &outcome)?;
        if let FetchOutcome::Ok { body, .. } = outcome {
            if !self.budget.fits(body.len()) {
                return None;
            }
            let length = v8::Integer::new_from_unsigned(scope, u32::try_from(body.len()).ok()?);
            let ctor = Local::new(scope, &self.buffer);
            // A JS allocation can return a catchable allocation error. The
            // infallible C++ ArrayBuffer::New API would abort on exhaustion.
            let buffer = ctor.new_instance(scope, &[length.into()])?;
            let buffer = Local::<v8::ArrayBuffer>::try_from(buffer).ok()?;
            let store = buffer.get_backing_store();
            if store.byte_length() != body.len() {
                return None;
            }
            for (dst, byte) in store.iter().zip(body) {
                dst.set(byte);
            }
            let view = v8::Uint8Array::new(scope, buffer, 0, store.byte_length())?;
            let key = v8::String::new(scope, "body")?;
            let object = Local::<v8::Object>::try_from(value).ok()?;
            if !object.create_data_property(scope, key.into(), view.into())? {
                return None;
            }
        }
        resolver.resolve(scope, value)?.then_some(())
    }
}

/// A thrown queueMicrotask callback has no enclosing user promise. V8
/// reports it to the embedder and otherwise continues the checkpoint.
#[allow(unsafe_code, reason = "V8 invokes this callback with a live message")]
extern "C" fn record_uncaught(message: Local<v8::Message>, _: Local<v8::Value>) {
    // SAFETY: the V8 callback guarantees a live isolate for this message.
    v8::callback_scope!(unsafe scope, message);
    if let Some(bridge) = scope.get_slot::<Rc<Bridge>>() {
        bridge.uncaught.set(true);
    }
}

/// V8 sends one matching event if a rejection acquires a handler before the
/// checkpoint. We only need a count and never retain arbitrary rejection data.
#[allow(
    unsafe_code,
    reason = "V8 invokes this callback inside the message's live isolate"
)]
extern "C" fn record_rejection(message: v8::PromiseRejectMessage) {
    // SAFETY: called exclusively by V8 through set_promise_reject_callback.
    // The callback scope and all handles are dropped before we return to V8.
    v8::callback_scope!(unsafe scope, &message);
    if let Some(bridge) = scope.get_slot::<Rc<Bridge>>() {
        let count = &bridge.unhandled;
        match message.get_event() {
            v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
                count.set(count.get().saturating_add(1));
            }
            v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
                count.set(count.get().saturating_sub(1));
            }
            _ => {}
        }
    }
}

fn json_value<'s>(
    scope: &PinScope<'s, '_>,
    value: &impl serde::Serialize,
) -> Option<Local<'s, v8::Value>> {
    let text = v8::String::new(scope, &serde_json::to_string(value).ok()?)?;
    v8::json::parse(scope, text)
}

fn string(scope: &mut PinScope, value: Local<v8::Value>) -> Option<String> {
    Some(
        Local::<v8::String>::try_from(value)
            .ok()?
            .to_rust_string_lossy(scope),
    )
}

fn copy(view: &v8::Uint8Array) -> Option<Vec<u8>> {
    let mut bytes = vec![0; view.byte_length()];
    (view.copy_contents(&mut bytes) == bytes.len()).then_some(bytes)
}

fn fail(scope: &mut PinScope) {
    if let Some(message) = v8::String::new(scope, "invalid handler operation") {
        let error = v8::Exception::type_error(scope, message);
        scope.throw_exception(error);
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "V8 callback signature takes Args by value"
)]
fn log(scope: &mut PinScope, args: Args, _: ReturnValue) {
    let (Some(level), Some(text)) = (string(scope, args.get(0)), string(scope, args.get(1))) else {
        return fail(scope);
    };
    if let Some(host) = scope.get_slot::<Rc<Bridge>>() {
        ops::log(&mut host.state.borrow_mut(), &level, &text);
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "V8 callback signature takes Args by value"
)]
fn output(scope: &mut PinScope, args: Args, mut result: ReturnValue) {
    let (Some(id), Some(key), Ok(bytes)) = (
        string(scope, args.get(0)),
        string(scope, args.get(1)),
        Local::<v8::Uint8Array>::try_from(args.get(2)),
    ) else {
        return fail(scope);
    };
    let (Some(host), Some(data)) = (scope.get_slot::<Rc<Bridge>>(), copy(&bytes)) else {
        return fail(scope);
    };
    let outcome = ops::output_write(&mut host.state.borrow_mut(), &id, &key, &data);
    if let Some(value) = json_value(scope, &outcome) {
        result.set(value);
    } else {
        fail(scope);
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "V8 callback signature takes Args by value"
)]
fn fetch(scope: &mut PinScope, args: Args, mut result: ReturnValue) {
    let request = string(scope, args.get(0))
        .and_then(|json| serde_json::from_str::<FetchRequestArgs>(&json).ok());
    let (Some(request), Ok(view), Some(host)) = (
        request,
        Local::<v8::Uint8Array>::try_from(args.get(1)),
        scope.get_slot::<Rc<Bridge>>().cloned(),
    ) else {
        return fail(scope);
    };
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return fail(scope);
    };
    result.set(resolver.get_promise(scope).into());
    let resolver = Global::new(scope, resolver);
    let task = if view.byte_length() > ops::MAX_FETCH_REQUEST_BODY_BYTES {
        let outcome = FetchOutcome::from(ops::FetchError::RequestBodyTooLarge(
            view.byte_length(),
            ops::MAX_FETCH_REQUEST_BODY_BYTES,
        ));
        futures_util::future::ready((resolver, outcome)).boxed_local()
    } else {
        let Some(body) = copy(&view) else {
            return fail(scope);
        };
        let state = Rc::clone(&host.state);
        async move { (resolver, ops::fetch_outcome(state, request, body).await) }.boxed_local()
    };
    // Poll immediately so each call reserves its byte and concurrency budget
    // before a sibling call is admitted. Refused requests never enter the queue.
    let mut task = task;
    if let Some(ready) = task.as_mut().now_or_never() {
        if host.resolve(scope, ready).is_none() {
            fail(scope);
        }
    } else {
        host.pending.borrow().push(task);
    }
}
