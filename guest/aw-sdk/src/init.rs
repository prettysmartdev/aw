//! How a hook's value is made: from its config, once per component instance.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use serde::de::DeserializeOwned;

use crate::Result;

/// Creates a hook's value when its component first serves a call.
///
/// Every type that implements `Deserialize` gets this from the hook's
/// manifest config, so a hook is usually just its config:
///
/// ```
/// #[derive(serde::Deserialize)]
/// struct Retry {
///     #[serde(default = "three")]
///     max_attempts: u32,
/// }
/// # fn three() -> u32 { 3 }
/// ```
///
/// Implement it by hand for a hook that needs more than its config.
pub trait Init: Sized {
    /// Creates the hook's value.
    fn init() -> Result<Self>;
}

impl<T: DeserializeOwned> Init for T {
    fn init() -> Result<Self> {
        crate::config()
    }
}

/// The hook values of this component instance.
///
/// Not a `thread_local!` on WebAssembly: on `wasm32-wasip3` each call of an
/// export runs as its own component-model task with its own thread-local
/// storage, and the value must outlive the call.
#[cfg(target_family = "wasm")]
struct Hooks(RefCell<Vec<Rc<dyn Any>>>);

// SAFETY: `static` needs `Sync`, which `RefCell` and `Rc` are not.
// Invariant: a component instance never runs on more than one thread, and
// `with_hooks` never holds the borrow across an await, so the cell is never
// reached from two threads or borrowed twice. The WebAssembly runtime could
// break it, by running one instance on several threads (WASI threads or
// shared memory), and so could a change to `with_hooks` that keeps the borrow
// across an await. Rejected alternative: a `Mutex` with `H: Send + Sync`,
// which would force hook authors to use atomics and `Mutex` for state that
// only ever lives on one thread.
#[cfg(target_family = "wasm")]
#[allow(unsafe_code)]
unsafe impl Sync for Hooks {}

#[cfg(target_family = "wasm")]
static HOOKS: Hooks = Hooks(RefCell::new(Vec::new()));

#[cfg(target_family = "wasm")]
fn with_hooks<T>(f: impl FnOnce(&RefCell<Vec<Rc<dyn Any>>>) -> T) -> T {
    f(&HOOKS.0)
}

#[cfg(not(target_family = "wasm"))]
thread_local! {
    static HOOKS: RefCell<Vec<Rc<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

#[cfg(not(target_family = "wasm"))]
fn with_hooks<T>(f: impl FnOnce(&RefCell<Vec<Rc<dyn Any>>>) -> T) -> T {
    HOOKS.with(f)
}

/// The component's one value of hook type `H`, created on first use. A
/// failed creation is tried again on the next call.
pub(crate) fn instance<H: Init + 'static>() -> Result<Rc<H>> {
    let existing = with_hooks(|hooks| {
        hooks
            .borrow()
            .iter()
            .find_map(|hook| Rc::clone(hook).downcast::<H>().ok())
    });
    if let Some(hook) = existing {
        return Ok(hook);
    }
    let hook = Rc::new(H::init()?);
    with_hooks(|hooks| hooks.borrow_mut().push(Rc::clone(&hook) as Rc<dyn Any>));
    Ok(hook)
}
