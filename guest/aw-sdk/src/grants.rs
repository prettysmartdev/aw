//! What the manifest granted this hook, for capabilities the host cannot
//! enforce for it.
//!
//! The host enforces `http` and `https` requests itself. A hook that
//! implements another URL scheme, such as `file:` or `data:`, must check
//! that the user granted it:
//!
//! ```no_run
//! fn may_use(scheme: &str) -> bool {
//!     aw::grants::schemes().iter().any(|granted| granted == scheme)
//! }
//! ```

/// The URL schemes this hook is granted, lowercase, always including
/// `https`; the others come from the manifest's `permissions.schemes`.
pub fn schemes() -> Vec<String> {
    crate::bindings::aw::host::grants::schemes()
}
