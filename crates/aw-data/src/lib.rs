//! aw layer 0: values, file formats and resolution rules.
//!
//! This crate knows what a manifest, a lock file and the aw home are, and how
//! they combine into a [`ResolvedManifest`] the engine can run. It has no
//! Wasmtime, no network and no terminal.

mod add_dirs;
mod config;
mod config_keys;
mod defaults;
mod digest;
mod env;
mod file_action;
mod fs;
mod home;
pub mod layers;
mod locate;
mod lock;
pub mod manifest;
mod metadata;
mod oci;
mod paths;
mod placement;
pub mod plugin;
mod published;
mod resolve;
pub mod session;
pub mod settings;
mod setup;
mod source;
mod text;
mod time;
mod trust;
pub mod vars;
mod version;

pub use add_dirs::AddedDirs;
pub use config::{
    ConfigLocations, ConfigPath, ConfigRef, FormatProblem, PathSegment, ResolvedConfig, SecretFormat, Shape,
    UnsetVariable, UnsetVariables,
};
pub use config_keys::{
    ConfigKeyDecl, ConfigProblem, ConfigType, MalformedReason, SECRET_FIX, check_config, check_value,
};
pub use defaults::{
    AvailableComponent, Components, DEV_COMPONENTS_VAR, DefaultHook, Defaults, STARTER_FILES, STARTER_MANIFEST,
    STARTER_MODELS, STARTER_PROJECT, dev_components_dir,
};
pub use digest::{Digest, InvalidDigest};
pub use env::ProcessEnv;
pub use file_action::FileAction;
pub use fs::{
    Links, create_owner_dir, create_private_dir, is_private_file, owner_only, rewrite_atomic, write_atomic,
    write_atomic_private,
};
pub use home::{AwHome, HomeError};
pub use locate::{
    DEFAULT_MANIFEST, DEV_MANIFEST, LocateError, LocatedManifest, ManifestLocator, default_manifest_name,
};
pub use lock::{LockError, Lockfile, Pin, lock_path};
pub use manifest::{
    Alias, AliasTarget, ConversationAccess, Exposure, HookKind, InvalidProgramStatus, LogLevel, Manifest,
    ManifestError, OscMode, PluginEntry, PluginSource, ProgramStatusMode, SettingOverride, StackName, TerminalSettings,
    TitleTemplate,
};
pub use metadata::{ComponentMetadata, METADATA_SECTION, MetadataError, PermissionRequest};
pub use oci::{
    AW_NAMESPACE, AW_REGISTRY, Credential, InvalidReference, OciReference, REGISTRY_AUTH_VAR, Reference, RegistryAuth,
};
pub use paths::{PathOverrides, RolePaths};
pub use placement::Misplaced;
pub use resolve::{
    DEFAULT_CALL_TIMEOUT_MS, DEFAULT_MEMORY_MB, Grants, HookOrigin, Limits, Preopen, ReferencedFile, ResolvedHook,
    ResolvedManifest, ResolvedManifestBuilder, ResolvedPlugin, UnsetReference, merged_names,
};
pub use settings::{
    CurrentValue, Reserved, Setting, SettingDecl, SettingError, SettingLayer, SettingType, SettingValues, Settings,
};
pub use setup::{CommandDecl, Endpoint, InvalidEndpoint, ModelSetup, SetupEndpoint, SetupKey};
pub use source::{Location, SourceFile};
pub use text::{has_hidden, is_hidden, visible, visible_lines};
pub use time::rfc3339_millis;
pub use trust::{Approved, TrustStore};
pub use version::{AW_VERSION, RequiresError, check_requires};
