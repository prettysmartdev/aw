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

thread_local! {
    static HOOKS: RefCell<Vec<Rc<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

/// The component's one value of hook type `H`, created on first use. A
/// failed creation is tried again on the next call.
pub(crate) fn instance<H: Init + 'static>() -> Result<Rc<H>> {
    let existing = HOOKS.with(|hooks| {
        hooks
            .borrow()
            .iter()
            .find_map(|hook| Rc::clone(hook).downcast::<H>().ok())
    });
    if let Some(hook) = existing {
        return Ok(hook);
    }
    let hook = Rc::new(H::init()?);
    HOOKS.with(|hooks| hooks.borrow_mut().push(Rc::clone(&hook) as Rc<dyn Any>));
    Ok(hook)
}
