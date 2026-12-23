//! V8 memory limits. The FFI allocator only governs fixed-size buffers.
//! The bootstrap removes growth and deserialization paths before any user
//! code runs. The bridge copies response data through the capped constructor.
//! V8 invokes both the allocator and the near-heap-limit callback with
//! opaque pointers. Their allocations must outlive the registered callbacks.
#![allow(unsafe_code, reason = "V8 allocator and heap limit FFI callbacks")]

use std::alloc::{self, Layout};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Byte alignment requested from the system allocator for V8-owned
/// `ArrayBuffer` backing stores. 16 is what V8's own default allocator uses
/// and is sufficient for every typed-array view V8 constructs over it.
const ALIGN: usize = 16;

/// Shared, thread-safe accounting for a capped V8 `ArrayBuffer` allocator.
///
/// V8 may call the allocator vtable from any of its background threads
/// (e.g. during a background GC sweep that frees a detached buffer), so this
/// must be `Send + Sync`; `AtomicUsize` gives that without a lock.
pub(super) struct CappedAllocatorState {
    /// Shared with the `Arc<AtomicUsize>` returned to the caller, so tests
    /// can observe live usage without reaching back into V8.
    used: Arc<AtomicUsize>,
    cap_bytes: usize,
}

impl CappedAllocatorState {
    /// Conservatively skip a response allocation that cannot currently fit.
    /// The allocator repeats the check atomically before committing bytes.
    pub(super) fn fits(&self, len: usize) -> bool {
        len <= self
            .cap_bytes
            .saturating_sub(self.used.load(Ordering::Relaxed))
    }

    /// Reserves `len` bytes against the cap. Returns `false` (reservation
    /// refused) if it would exceed `cap_bytes`; the allocator vtable must
    /// then return a null pointer, which V8 treats as allocation failure.
    ///
    /// On this pinned V8 build that does *not* reliably surface to JS as a
    /// catchable `RangeError` the way V8's own allocator-failure contract
    /// describes: `tests/spike.rs`'s
    /// `array_buffer_allocation_over_the_cap_terminates_the_isolate...`
    /// found that a failed allocation here instead invokes the isolate's
    /// near-heap-limit callback (`lib.rs`), which terminates the whole
    /// isolate. This function's own job -- refuse the allocation and update
    /// `used` correctly -- is unaffected either way; only the caller-visible
    /// failure shape differs from what the allocator's own contract implies.
    fn try_reserve(&self, len: usize) -> bool {
        let mut current = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = current.checked_add(len) else {
                return false;
            };
            if next > self.cap_bytes {
                return false;
            }
            match self.used.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    fn release(&self, len: usize) {
        self.used.fetch_sub(len, Ordering::Relaxed);
    }
}

unsafe extern "C" fn allocate(state: &CappedAllocatorState, len: usize) -> *mut c_void {
    allocate_impl(state, len, true)
}

unsafe extern "C" fn allocate_uninitialized(
    state: &CappedAllocatorState,
    len: usize,
) -> *mut c_void {
    allocate_impl(state, len, false)
}

fn allocate_impl(state: &CappedAllocatorState, len: usize, zeroed: bool) -> *mut c_void {
    if !state.try_reserve(len) {
        return std::ptr::null_mut();
    }
    let Ok(layout) = Layout::from_size_align(len.max(1), ALIGN) else {
        state.release(len);
        return std::ptr::null_mut();
    };
    // SAFETY: `layout` has a non-zero size (`len.max(1)`) and `ALIGN` (16) is
    // a non-zero power of two, so `Layout::from_size_align` above already
    // validated the two preconditions `alloc`/`alloc_zeroed` require.
    let ptr = unsafe {
        if zeroed {
            alloc::alloc_zeroed(layout)
        } else {
            alloc::alloc(layout)
        }
    };
    if ptr.is_null() {
        state.release(len);
    }
    ptr.cast()
}

unsafe extern "C" fn free(state: &CappedAllocatorState, data: *mut c_void, len: usize) {
    if data.is_null() {
        return;
    }
    if let Ok(layout) = Layout::from_size_align(len.max(1), ALIGN) {
        // SAFETY: `data` was returned by `allocate`/`allocate_uninitialized`
        // above from a matching `Layout::from_size_align(len.max(1), ALIGN)`,
        // per the `RustAllocatorVtable` contract V8 upholds (it only ever
        // calls `free` with a pointer and length it previously received from
        // `allocate*` with that same length).
        unsafe { alloc::dealloc(data.cast(), layout) };
    }
    state.release(len);
}

unsafe extern "C" fn drop_handle(handle: *const CappedAllocatorState) {
    // SAFETY: `handle` was produced by `Arc::into_raw` in
    // `capped_array_buffer_allocator` below and V8 calls `drop` exactly once,
    // when the `v8::Allocator` it wraps is itself destroyed at isolate
    // teardown, per the `RustAllocatorVtable` contract.
    drop(unsafe { Arc::from_raw(handle) });
}

const VTABLE: v8::RustAllocatorVtable<CappedAllocatorState> = v8::RustAllocatorVtable {
    allocate,
    allocate_uninitialized,
    free,
    drop: drop_handle,
};

/// Builds a V8 `ArrayBuffer` allocator that refuses any allocation once the
/// isolate's outstanding `ArrayBuffer` backing-store bytes would exceed
/// `cap_bytes`. Returns the allocator, to install via
/// `v8::CreateParams::array_buffer_allocator`.
///
/// `usage` is the live byte-usage counter this allocator updates on every
/// `allocate`/`allocate_uninitialized`/`free` call. It is caller-supplied
/// (rather than created here) so the caller can keep its own `Arc` clone and
/// inspect it during and after the isolate's run -- see
/// `tests/spike.rs`'s over-cap tests, which assert usage never exceeded the
/// cap even when the isolate itself was terminated.
pub fn capped_array_buffer_allocator(
    cap_bytes: usize,
    usage: Arc<AtomicUsize>,
) -> (v8::UniqueRef<v8::Allocator>, Arc<CappedAllocatorState>) {
    let state = Arc::new(CappedAllocatorState {
        used: usage,
        cap_bytes,
    });
    let handle = Arc::into_raw(Arc::clone(&state));
    // SAFETY: `handle` is a valid `Arc<CappedAllocatorState>` pointer just
    // produced above by `Arc::into_raw`, kept alive until `drop_handle`
    // reclaims it (V8 owns that call), and `VTABLE`'s function pointers all
    // match the `T = CappedAllocatorState` type of `handle`.
    (unsafe { v8::new_rust_allocator(handle, &VTABLE) }, state)
}

struct HeapLimit {
    handle: v8::IsolateHandle,
    terminated: Arc<AtomicBool>,
    headroom: AtomicUsize,
}

pub(super) fn watch_heap(isolate: &mut v8::Isolate, terminated: Arc<AtomicBool>) {
    let limit = Arc::new(HeapLimit {
        handle: isolate.thread_safe_handle(),
        terminated,
        headroom: AtomicUsize::new(0),
    });
    let ptr = Arc::as_ptr(&limit).cast_mut().cast::<c_void>();
    isolate.set_slot(limit);
    isolate.add_near_heap_limit_callback(near_heap_limit, ptr);
}

pub(super) fn unwatch_heap(isolate: &mut v8::Isolate) {
    isolate.remove_near_heap_limit_callback(near_heap_limit, 0);
    isolate.remove_slot::<Arc<HeapLimit>>();
}

unsafe extern "C" fn near_heap_limit(data: *mut c_void, current: usize, initial: usize) -> usize {
    // SAFETY: watch_heap stores the Arc in a private isolate slot before
    // registering the callback. Runtime removes the callback first in Drop.
    let limit = unsafe { &*data.cast::<HeapLimit>() };
    limit.terminated.store(true, Ordering::SeqCst);
    limit.handle.terminate_execution();
    // Give V8 bounded headroom to unwind instead of hitting a fatal allocation
    // failure while it propagates the termination exception.
    let step = crate::HEAP_LIMIT_TERMINATION_HEADROOM_STEP_BYTES;
    let granted = limit.headroom.fetch_add(step, Ordering::SeqCst);
    if granted >= crate::HEAP_LIMIT_TERMINATION_HEADROOM_TOTAL_CAP_BYTES {
        return current;
    }
    initial.saturating_add(granted.saturating_add(step))
}
