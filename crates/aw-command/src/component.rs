//! A component named on the command line: a local file, or a registry
//! source fetched into the shared cache.

use std::path::{Path, PathBuf};

use aw_data::manifest::SourceRef;
use aw_data::{OciReference, ProcessEnv, RolePaths};
use aw_engine::{ComponentInfo, ComponentStore, Runtime};

use crate::error::AwError;
use crate::frontend::Frontend;
use crate::prepare::{Progress, registry_auth};

/// Where a component named on the command line comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ComponentArg {
    /// A file, as an absolute path.
    File(PathBuf),
    /// A registry source.
    Registry {
        /// As the user wrote it.
        written: String,
        /// What it names.
        reference: OciReference,
    },
}

/// A component read from a file or fetched.
pub(crate) struct Loaded {
    /// What it is.
    pub(crate) info: ComponentInfo,
    /// The file its bytes are in: the file named, or the cached blob.
    pub(crate) file: PathBuf,
}

impl ComponentArg {
    /// `text` as a registry source when it is written as one, else as a
    /// path relative to the working directory.
    pub(crate) fn parse(text: &str, env: &ProcessEnv) -> Result<Self, AwError> {
        if !OciReference::is_written_as_reference(text) {
            return Ok(ComponentArg::File(env.absolute(text)));
        }
        let reference = OciReference::parse(text).map_err(|error| AwError::InvalidSource { message: error.0 })?;
        Ok(ComponentArg::Registry {
            written: text.to_string(),
            reference,
        })
    }

    /// Reads the file, or fetches the component into the cache of the
    /// role paths `paths` gives, showing progress on `frontend`.
    pub(crate) async fn load(
        &self,
        env: &ProcessEnv,
        paths: impl FnOnce() -> Result<RolePaths, AwError>,
        frontend: &mut dyn Frontend,
    ) -> Result<Loaded, AwError> {
        match self {
            ComponentArg::File(path) => Ok(Loaded {
                info: ComponentInfo::read(path)?,
                file: path.clone(),
            }),
            ComponentArg::Registry { written, reference } => {
                let runtime = Runtime::new()?;
                let store = ComponentStore::new(&runtime, &paths()?).registry_auth(registry_auth(env)?);
                let fetched = store.fetch(reference, written, &mut Progress::new(frontend)).await?;
                Ok(Loaded {
                    info: ComponentInfo::parse(Path::new(written), &fetched.bytes)?,
                    file: fetched.path,
                })
            }
        }
    }

    /// The source as the user wrote it, or the file's path.
    pub(crate) fn written(&self) -> String {
        match self {
            ComponentArg::File(path) => path.display().to_string(),
            ComponentArg::Registry { written, .. } => written.clone(),
        }
    }

    /// How a manifest in the aw home names it: a file by its absolute path.
    pub(crate) fn source_ref(&self) -> SourceRef {
        match self {
            ComponentArg::File(path) => SourceRef::path(path.to_string_lossy(), Path::new("/")),
            ComponentArg::Registry { written, reference } => SourceRef::Oci {
                written: written.clone(),
                reference: reference.clone(),
            },
        }
    }

    /// A hook name for the component: from the file's name, or the
    /// registry repository's last segment. `my_gate.wasm` and
    /// `aw:my-gate@0.1` are both `my-gate`.
    pub(crate) fn default_name(&self) -> String {
        let stem = match self {
            ComponentArg::File(path) => path.file_stem().map(|stem| stem.to_string_lossy().into_owned()),
            ComponentArg::Registry { written, reference } => match written.strip_prefix("aw:") {
                Some(rest) => rest.split('@').next().map(str::to_string),
                None => reference.repository.rsplit('/').next().map(str::to_string),
            },
        };
        stem.unwrap_or_default().replace('_', "-").to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arg(text: &str) -> ComponentArg {
        ComponentArg::parse(text, &ProcessEnv::new("/work")).unwrap()
    }

    #[test]
    fn registry_sources_are_told_from_paths() {
        assert_eq!(
            arg("hooks/a.wasm"),
            ComponentArg::File(PathBuf::from("/work/hooks/a.wasm"))
        );
        assert!(matches!(arg("aw:tools-fs@0.1"), ComponentArg::Registry { .. }));
        let error = ComponentArg::parse("aw:tools-fs", &ProcessEnv::new("/work")).unwrap_err();
        assert_eq!(error.code(), "AW0107");
    }

    #[test]
    fn names_come_from_the_file_or_repository() {
        assert_eq!(arg("/x/my_gate.wasm").default_name(), "my-gate");
        assert_eq!(arg("Clock.wasm").default_name(), "clock");
        assert_eq!(arg("aw:tools-fs@0.1").default_name(), "tools-fs");
        assert_eq!(arg("oci://ghcr.io/me/hooks/no-rm:1.0").default_name(), "no-rm");
    }
}
