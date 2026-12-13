//! `aw:host/grants`: what a hook is granted, for the schemes the host does
//! not see used.

use crate::bindings::grants;
use crate::sandbox::HookCtx;

impl grants::Host for HookCtx {
    fn schemes(&mut self) -> Vec<String> {
        let mut schemes = vec!["https".to_string()];
        schemes.extend(self.schemes.iter().filter(|scheme| *scheme != "https").cloned());
        schemes
    }
}
