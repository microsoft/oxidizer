// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builds a live, mock-backed request context for this crate's own unit tests.
//!
//! Exercising the callback-ownership protocol (implementation.md section 4)
//! requires a fully installed request context: a mock session handle, a mock
//! connect handle, a pooled [`RequestContext`], and a
//! [`RequestGuard`](crate::operation::RequestGuard) whose raw context pointer
//! can be handed to [`callback::dispatch_completion`] exactly as `WinHTTP` would. That
//! setup is identical for every test that drives a callback, but the modules
//! that need it - [`crate::operation`] for the handoff itself,
//! [`crate::context`] for the state a callback records, and
//! [`crate::callback`] for dispatch and the operation slot's atomic ownership
//! transfer - are three separate modules, so the harness lives here rather
//! than being duplicated or arbitrarily hosted by one of them.
//!
//! The module is `#[cfg(test)]`-gated and crate-private, unlike the public
//! `testing` modules elsewhere in this workspace: it depends on
//! [`BindingsFacade::mock`], which is itself `#[cfg(test)]`-gated, so it cannot
//! be compiled into a shipped build or consumed from `tests/`. Synthetic
//! callbacks and teardown must use the installation's registry or a clone of
//! it; an independent registry does not retain the same context records.
//!
//! The mock bindings count `WinHttpCloseHandle` calls per handle, which is what
//! lets a test assert the exactly-once closure and the ordered release of the
//! session before the connect handle that `HANDLE_CLOSING` performs
//! (implementation.md section 4.3).
//!
//! Delivering a notification is an `unsafe` operation here, exactly as it is
//! in [`callback::dispatch_completion`]: the payload the caller describes and the absence
//! of an overlapping notification are properties no harness can inspect. The
//! harness does record which contexts are installed, so that a pointer no
//! installation produced, or one that `HANDLE_CLOSING` already reclaimed, is a
//! panic rather than the undefined behavior it would otherwise be. That check
//! narrows the caller's obligations, it does not discharge them.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use future_assert::FutureTestExt;
use plurality::Pool;
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_INCORRECT_HANDLE_STATE, WINHTTP_ASYNC_RESULT, WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING,
    WINHTTP_CALLBACK_STATUS_REQUEST_ERROR,
};

use crate::bindings::{BindingsFacade, MockBindings, WINHTTP_OPTION_CONTEXT_VALUE};
use crate::callback;
use crate::context::RequestContext;
use crate::error::{WinHttpError, WinHttpOperation};
use crate::handle::{ConnectHandle, RawHandle, RequestHandle, SessionHandle};
use crate::operation::{ContextInstallation, ContextPool, RequestGuard};
use crate::session::WinHttpSession;

/// Number of polls [`drive`] spends before declaring a future stalled.
///
/// Mock-backed completions are delivered inline by the binding that submits the
/// operation, so an awaited stage is already complete by the time the future
/// observes it and a whole request lifecycle resolves in a handful of polls.
/// The budget is far above that, which keeps it clear of any legitimate
/// multi-stage sequence while still bounding a stall.
const STALL_POLL_BUDGET: usize = 1024;

/// Drives a mock-backed future to completion without parking the thread.
///
/// Every awaited stage of a request resolves against the operation slot, whose
/// occupant is chosen by the completion-routing tables in
/// [`OperationKind`](crate::context::OperationKind). A defect in that routing
/// leaves the awaited stage forever unanswered, so blocking on such a future
/// would hang the test binary rather than fail it. Polling to a bounded budget
/// turns that stall into an ordinary test failure, which is also what keeps
/// mutation testing of the routing tables terminating.
///
/// Tests that require a completion delivered by another thread cannot use this
/// helper, because no amount of polling substitutes for waiting on that thread.
///
/// # Panics
///
/// Panics if the future is still pending after [`STALL_POLL_BUDGET`] polls.
#[track_caller]
pub(crate) fn drive<F: Future>(future: F) -> F::Output {
    future.unwrap_ready_within(STALL_POLL_BUDGET)
}

/// Address used for the mock session handle.
///
/// The three handle constants are distinct nonzero addresses so that the
/// close-counting mock can attribute each `WinHttpCloseHandle` call to the
/// handle it closed. They are never dereferenced.
pub(crate) const SESSION: usize = 1;
/// Address used for the mock connect handle. See [`SESSION`].
pub(crate) const CONNECT: usize = 2;
/// Address used for the mock request handle. See [`SESSION`].
pub(crate) const REQUEST: usize = 3;

/// Records what the mock bindings observed for one request lifecycle.
///
/// Handle closure is the observable half of the ownership protocol, so tests
/// assert against these counters rather than against internal state: the
/// request closes when its guard drops, while the connect and session parents
/// close only when `HANDLE_CLOSING` reclaims the context. `context` retains the
/// pointer-sized value that was installed through
/// `WINHTTP_OPTION_CONTEXT_VALUE`, so a test can prove the value `WinHTTP`
/// received is the same one the callback is later invoked with.
#[derive(Default)]
pub(crate) struct CloseCounts {
    pub(crate) context: AtomicUsize,
    pub(crate) session: AtomicUsize,
    pub(crate) connect: AtomicUsize,
    pub(crate) request: AtomicUsize,
}

/// Installs a context on a mock request handle and returns the live protocol state.
///
/// The fixture owns exactly the values a request task holds between
/// installation and completion, so a test can submit operations and dispatch
/// callbacks against them. Synthetic callbacks and teardown must use its
/// registry or a clone of it so they resolve the installed context.
pub(crate) fn installed() -> InstalledFixture {
    let registry = ContextRegistry::new();
    let (facade, closes) = bindings(registry.clone(), false);
    let contexts = ContextPool::new(Pool::new());
    let session = session(facade.clone());
    let guard = ContextInstallation::new(
        RequestHandle::new(raw_handle(REQUEST), facade.clone()),
        ConnectHandle::new(raw_handle(CONNECT), facade),
        Arc::clone(&session),
        &contexts,
    )
    .install()
    .unwrap();
    let context = registry.installed_context(&guard);

    InstalledFixture {
        guard,
        context,
        contexts,
        session,
        closes,
        registry,
    }
}

/// Records a context observed through `WINHTTP_OPTION_CONTEXT_VALUE`.
///
/// A harness whose mock bindings drive a request pipeline it does not own sees
/// the installation only as the pointer-sized value `WinHTTP` is handed, so it
/// registers the context from that value. Call this where the installation is
/// observed rather than where a notification is delivered: registering at
/// delivery would admit every address a caller names and cost the record its
/// purpose.
pub(crate) fn installed_context_value(registry: &ContextRegistry, value: usize) -> *mut RequestContext {
    registry.record_installed(registry.context_pointer(value))
}

/// Keeps one installed context and all teardown state under one owner.
///
/// Callbacks may clone `registry` for workers. The final [`finish`] call
/// consumes this fixture so its context cannot be paired with another
/// installation's registry.
pub(crate) struct InstalledFixture {
    /// Owns request-handle close authority until terminal teardown.
    pub(crate) guard: RequestGuard,
    /// Identifies the installed context while the registry retains it.
    pub(crate) context: *mut RequestContext,
    /// Reclaims and verifies the callback context allocation.
    pub(crate) contexts: ContextPool,
    /// Keeps the session alive through request installation and completion.
    pub(crate) session: Arc<WinHttpSession>,
    /// Records exact handle-close counts for teardown assertions.
    pub(crate) closes: Arc<CloseCounts>,
    /// Links installation, callbacks, and final reclamation for this fixture.
    pub(crate) registry: ContextRegistry,
}

/// Runs the terminal half of the ownership protocol and asserts it completed.
///
/// Dropping the session owner and the guard closes the request handle, and the
/// subsequent `HANDLE_CLOSING` dispatch is what returns the context to the pool
/// and releases the retained connect and session parents
/// (implementation.md section 4.3). Every handle must be closed exactly once.
///
/// # Safety
///
/// The obligations of [`closing`] apply to the notification this delivers,
/// except that consuming `guard` discharges the one forbidding later use of a
/// guard that still holds the reclaimed context.
pub(crate) unsafe fn finish(fixture: InstalledFixture) {
    let InstalledFixture {
        guard,
        context,
        contexts,
        session,
        closes,
        registry,
    } = fixture;
    drop(session);
    drop(guard);
    // SAFETY: closing requires the pointer of an installed context whose
    // reclaiming notification has not been delivered, no overlapping
    // notification, no outstanding exclusive borrow, and no later use of the
    // pointer or of a guard holding it. This function's contract demands the
    // first three of its own caller. The guard is dropped above and the pointer
    // is not touched again here, so the last one holds for this call site.
    unsafe {
        closing(&registry, context);
    }

    assert_eq!(contexts.lock().unwrap().len(), 0);
    assert_eq!(closes.request.load(Ordering::SeqCst), 1);
    assert_eq!(closes.connect.load(Ordering::SeqCst), 1);
    assert_eq!(closes.session.load(Ordering::SeqCst), 1);
}

/// Delivers one status notification exactly as the `WinHTTP` callback would.
///
/// The pointer is checked against the record of installed contexts before it
/// reaches [`callback::dispatch_completion`], so an address no installation produced, or
/// one a `HANDLE_CLOSING` notification already reclaimed, panics here instead
/// of reconstructing the pooled box twice or reading released storage. The
/// record compares addresses, which cannot verify the caller's pointer
/// provenance, so that check narrows the contract below rather than replacing it.
///
/// # Safety
///
/// - `registry` must be the registry from `context`'s installation or a clone
///   of it. `context` must be the pointer [`installed`], the registry's
///   `installed_context` method, or
///   [`installed_context_value`] produced, and the `HANDLE_CLOSING`
///   notification for it must not have been delivered yet.
/// - `info` must be null, or readable and initialized for `len` bytes that stay
///   valid and unmodified until this function returns.
///   `WINHTTP_CALLBACK_STATUS_READ_COMPLETE` is exempt: its payload states the
///   address and byte count of the buffer the read filled and is compared
///   against the submitted buffer rather than dereferenced, which is what lets
///   a caller describe bytes no read wrote.
/// - No other notification for the same context may overlap this one, so a
///   caller that dispatches from another thread must join that thread before
///   delivering the next notification.
/// - No exclusive borrow of the request context may be outstanding, because the
///   callback takes its own shared borrow. Shared borrows may be held across
///   the call.
/// - `WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING` reclaims the context allocation,
///   so afterwards neither `context` nor a [`RequestGuard`] that still holds it
///   may be dereferenced. Dropping such a guard remains permitted, because that
///   closes the request handle without reaching the context.
pub(crate) unsafe fn complete(registry: &ContextRegistry, context: *mut RequestContext, status: u32, info: *mut c_void, len: u32) {
    assert!(
        registry.claim(context, status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING),
        "the harness delivers notifications only to a context it installed and has not yet reclaimed: \
         take the pointer from `installed`, `installed_context` or `installed_context_value`, and deliver `HANDLE_CLOSING` once"
    );

    // SAFETY: Both callback entry points require a live installed context,
    // matching payload, no overlapping notification or exclusive borrow, and
    // exactly-once final reclamation. This function demands those unchanged;
    // claim additionally checks installation and reclamation. Installation
    // exposed the context pointer's provenance before passing its address to
    // WinHTTP. The native ABI receives that address without exposing it again;
    // strict Miri uses the retained pointer directly.
    unsafe {
        #[cfg(miri_strict_provenance)]
        callback::dispatch_completion(context, status, info, len);
        #[cfg(not(miri_strict_provenance))]
        callback::status_callback(std::ptr::null_mut(), context.addr(), status, info, len);
    }
}

/// Retains a context pointer and whether a mock observed its installation.
#[derive(Debug)]
struct ContextRecord {
    /// The pointer is initialized before insertion and never mutated afterward.
    /// Every load runs under the records mutex, so that mutex publishes the
    /// pointer and orders access to the record; `Ordering::Relaxed` is
    /// sufficient unless access moves outside that mutex.
    pointer: AtomicPtr<RequestContext>,
    installed: bool,
}

/// Owns the pointer-provenance records for one mock-backed test lifecycle.
#[derive(Clone, Debug, Default)]
pub(crate) struct ContextRegistry {
    records: Arc<Mutex<Vec<ContextRecord>>>,
}

impl ContextRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn records(&self) -> MutexGuard<'_, Vec<ContextRecord>> {
        self.records
            .lock()
            .expect("the context registry is poisoned only by an unexpected panic during a mutation")
    }

    /// Retains `context` before its address reaches the mock bindings.
    pub(crate) fn record_context(&self, context: *mut RequestContext) {
        self.records().push(ContextRecord {
            pointer: AtomicPtr::new(context),
            installed: false,
        });
    }

    /// Forgets a retained context when installation fails and is locally reclaimed.
    ///
    /// # Panics
    ///
    /// Panics if the installation did not retain this context.
    pub(crate) fn forget_context(&self, context: *mut RequestContext) {
        let index = {
            let mut records = self.records();
            let index = records.iter().position(|record| record.pointer.load(Ordering::Relaxed) == context);
            if let Some(index) = index {
                records.swap_remove(index);
            }
            index
        };
        assert!(index.is_some(), "installation cleanup forgets only a retained context");
    }

    /// Records that a mock binding installed `context`, returning its pointer.
    ///
    /// # Panics
    ///
    /// Panics if the installation did not retain this context.
    fn record_installed(&self, context: *mut RequestContext) -> *mut RequestContext {
        let installed = {
            let mut records = self.records();
            let record = records.iter_mut().find(|record| record.pointer.load(Ordering::Relaxed) == context);
            if let Some(record) = record {
                record.installed = true;
                true
            } else {
                false
            }
        };
        assert!(installed, "WinHTTP installs only a retained context");
        context
    }

    /// Records a guard's context as installed and returns its raw pointer.
    ///
    /// # Panics
    ///
    /// Panics if the installation did not retain the guard's context.
    pub(crate) fn installed_context(&self, guard: &RequestGuard) -> *mut RequestContext {
        self.record_installed(guard.context_ptr())
    }

    /// Looks up the retained pointer for an address handed to `WinHTTP`.
    ///
    /// This lookup preserves provenance without admitting the context for
    /// dispatch. Installation must separately mark the record as installed.
    ///
    /// # Panics
    ///
    /// Panics if no retained, active record contains `value`.
    pub(crate) fn context_pointer(&self, value: usize) -> *mut RequestContext {
        let context = self
            .records()
            .iter()
            .map(|record| record.pointer.load(Ordering::Relaxed))
            .find(|pointer| pointer.addr() == value);
        context.expect("the harness must look up a context retained by installation and not yet reclaimed")
    }

    /// Claims one dispatch and removes a record when reclamation closes it.
    ///
    /// Returns whether the context was installed and not yet reclaimed. For a
    /// reclaiming notification, the installed-state check and record removal
    /// happen under one records-mutex acquisition. Callback dispatch happens
    /// after that guard is released, so cloning the registry does not
    /// serialize callbacks.
    fn claim(&self, context: *mut RequestContext, reclaims: bool) -> bool {
        let mut records = self.records();
        let Some(index) = records
            .iter()
            .position(|record| record.installed && record.pointer.load(Ordering::Relaxed) == context)
        else {
            return false;
        };

        // A closing claim consumes the installed record while the mutex is
        // held, so two concurrent closing notifications cannot both dispatch.
        if reclaims {
            records.swap_remove(index);
        }
        true
    }
}

/// Reports the native status-info length for a status payload of type `T`.
pub(crate) fn status_info_len<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap()
}

/// Delivers the final `HANDLE_CLOSING` notification for an installed context.
///
/// # Safety
///
/// The obligations of [`complete`] apply, except the one describing the
/// payload: this notification carries none. It is the notification that
/// reclaims the pooled allocation, so afterwards neither `context` nor a
/// [`RequestGuard`] that still holds it may be dereferenced.
pub(crate) unsafe fn closing(registry: &ContextRegistry, context: *mut RequestContext) {
    // SAFETY: complete requires an installed, not-yet-reclaimed context, a
    // payload matching the notification, no overlapping notification, no
    // outstanding exclusive borrow, and no use of the context after the
    // reclaiming notification. All but the payload are demanded of this
    // function's own caller in the same terms. `HANDLE_CLOSING` carries no
    // payload, and a null pointer of zero length is how `WinHTTP` states that.
    unsafe {
        complete(registry, context, WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING, std::ptr::null_mut(), 0);
    }
}

/// Delivers a `REQUEST_ERROR` notification carrying `code`.
///
/// The payload lives on this function's own stack frame for the duration of the
/// dispatch, which is how the notification's payload obligation is discharged
/// for every caller at once.
///
/// # Safety
///
/// The obligations of [`complete`] apply, except the one describing the
/// payload, which this function supplies.
pub(crate) unsafe fn complete_request_error(registry: &ContextRegistry, context: *mut RequestContext, code: u32) {
    let mut result = WINHTTP_ASYNC_RESULT {
        dwResult: 0,
        dwError: code,
    };

    // SAFETY: complete requires an installed, not-yet-reclaimed context, a
    // payload readable and unmodified for the call, no overlapping
    // notification, no outstanding exclusive borrow, and no use of the context
    // after the reclaiming notification. All but the payload are demanded of
    // this function's own caller in the same terms. The payload is the local
    // above, which `WINHTTP_ASYNC_RESULT` initializes in full, lives until this
    // function returns, and nothing else can reach.
    unsafe {
        complete(
            registry,
            context,
            WINHTTP_CALLBACK_STATUS_REQUEST_ERROR,
            (&raw mut result).cast(),
            status_info_len::<WINHTTP_ASYNC_RESULT>(),
        );
    }
}

/// Wraps a mock session handle in the owner that installed contexts retain.
pub(crate) fn session(facade: BindingsFacade) -> Arc<WinHttpSession> {
    Arc::new(WinHttpSession::from_handle(SessionHandle::new(raw_handle(SESSION), facade)))
}

/// Builds mock bindings that accept or reject the context-value installation.
///
/// `fail_context_option` drives the one failure mode that must not leak: when
/// `WinHttpSetOption` rejects `WINHTTP_OPTION_CONTEXT_VALUE`, `WinHTTP` never
/// takes ownership, so the request task remains responsible for reclaiming the
/// context and closing both handles itself.
pub(crate) fn bindings(registry: ContextRegistry, fail_context_option: bool) -> (BindingsFacade, Arc<CloseCounts>) {
    let closes = Arc::new(CloseCounts::default());
    let mut bindings = MockBindings::new();
    let context_counts = Arc::clone(&closes);
    bindings
        .expect_set_option()
        .withf(|handle, option, value| {
            *handle == raw_handle(REQUEST)
                && *option == WINHTTP_OPTION_CONTEXT_VALUE
                && value.len() == size_of::<usize>()
                && usize::from_ne_bytes(value.try_into().unwrap()) != 0
        })
        .once()
        .returning(move |_, _, value| {
            context_counts
                .context
                .store(usize::from_ne_bytes(value.try_into().unwrap()), Ordering::SeqCst);
            if fail_context_option {
                // Models a SetOption call rejected because the handle is not in
                // a state that accepts it.
                Err(WinHttpError::new(ERROR_WINHTTP_INCORRECT_HANDLE_STATE, WinHttpOperation::SetOption))
            } else {
                Ok(())
            }
        });
    let close_counts = Arc::clone(&closes);
    bindings.expect_close_handle().times(3).returning(move |handle| {
        match handle.as_ptr().addr() {
            SESSION => &close_counts.session,
            CONNECT => &close_counts.connect,
            REQUEST => &close_counts.request,
            _ => panic!("unexpected test handle"),
        }
        .fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    (BindingsFacade::mock_with_registry(Arc::new(bindings), registry), closes)
}

/// Builds a raw handle from one of the fixed test addresses.
pub(crate) fn raw_handle(value: usize) -> RawHandle {
    RawHandle::new(std::ptr::without_provenance_mut::<c_void>(value)).unwrap()
}

#[test]
fn missing_forget_does_not_poison_the_registry() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let registry = ContextRegistry::new();
    let missing = std::ptr::without_provenance_mut::<RequestContext>(1);
    assert!(catch_unwind(AssertUnwindSafe(|| registry.forget_context(missing))).is_err());

    let retained = std::ptr::without_provenance_mut::<RequestContext>(2);
    registry.record_context(retained);
    assert_eq!(registry.context_pointer(retained.addr()), retained);
    registry.forget_context(retained);
}

#[test]
fn missing_installation_does_not_poison_the_registry() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let registry = ContextRegistry::new();
    let missing = std::ptr::without_provenance_mut::<RequestContext>(1);
    catch_unwind(AssertUnwindSafe(|| registry.record_installed(missing))).unwrap_err();

    let retained = std::ptr::without_provenance_mut::<RequestContext>(2);
    registry.record_context(retained);
    assert_eq!(registry.record_installed(retained), retained);
    registry.forget_context(retained);
}
