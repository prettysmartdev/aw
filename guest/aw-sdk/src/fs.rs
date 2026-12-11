//! The directories the manifest granted this hook.

/// The guest paths of the directories granted to this hook with
/// `permissions.fs`, in manifest order. Empty when the hook has no file
/// access.
pub fn granted_dirs() -> Vec<String> {
    crate::bindings::wasi::filesystem::preopens::get_directories()
        .into_iter()
        .map(|(_, path)| path)
        .collect()
}
