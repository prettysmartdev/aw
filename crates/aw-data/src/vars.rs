//! The names of every environment variable aw reads, defined once.
//!
//! What each means for a user is worded in the command catalogue, which
//! renders them into the documentation.

/// The aw home, holding config, cache, data and state.
pub const AW_HOME: &str = "AW_HOME";
/// The manifest to use: a path or a name.
pub const AW_MANIFEST: &str = "AW_MANIFEST";
/// Where sessions and logs are kept.
pub const AW_STATE_DIR: &str = "AW_STATE_DIR";
/// Where plugin data is kept.
pub const AW_DATA_DIR: &str = "AW_DATA_DIR";
/// Where compiled and fetched components are cached.
pub const AW_CACHE_DIR: &str = "AW_CACHE_DIR";
/// The session log file.
pub const AW_LOG_FILE: &str = "AW_LOG_FILE";
/// Registry credentials: `registry=token`, separated by commas.
pub const AW_REGISTRY_AUTH: &str = "AW_REGISTRY_AUTH";
/// A directory of locally built components to use instead of the published
/// ones, for developing aw itself.
pub const AW_DEV_COMPONENTS: &str = "AW_DEV_COMPONENTS";
/// Whether aw reports its state to the terminal with OSC 7501: `on` or
/// `1`, `off` or `0`.
pub const AW_PROGRAM_STATUS: &str = "AW_PROGRAM_STATUS";
/// Whether manifest edits go to a fork of the manifest: `true` or `1`,
/// `false` or `0`.
pub const AW_FORK: &str = "AW_FORK";
/// Turns colour off when set.
pub const NO_COLOR: &str = "NO_COLOR";
/// Turns colour on when set to anything but `0`.
pub const CLICOLOR_FORCE: &str = "CLICOLOR_FORCE";
/// The terminal type; `dumb` turns colour off.
pub const TERM: &str = "TERM";

/// The locale categories that say whether output may use Unicode, first
/// set first.
pub const LC_ALL: &str = "LC_ALL";
/// See [`LC_ALL`].
pub const LC_CTYPE: &str = "LC_CTYPE";
/// See [`LC_ALL`].
pub const LANG: &str = "LANG";
/// The programs' search path, which `aw test` passes to cargo and the host
/// looks granted programs up on.
pub const PATH: &str = "PATH";
/// The XDG configuration base directory.
pub const XDG_CONFIG_HOME: &str = "XDG_CONFIG_HOME";
/// The XDG cache base directory.
pub const XDG_CACHE_HOME: &str = "XDG_CACHE_HOME";
/// The XDG data base directory.
pub const XDG_DATA_HOME: &str = "XDG_DATA_HOME";
/// The XDG state base directory.
pub const XDG_STATE_HOME: &str = "XDG_STATE_HOME";

/// Set by Windows Terminal; aw reports its state to it.
pub const WT_SESSION: &str = "WT_SESSION";
/// The terminal program, such as `vscode`, `ghostty`, `iTerm.app` or
/// `WezTerm`, which says whether aw may report its state.
pub const TERM_PROGRAM: &str = "TERM_PROGRAM";
/// The features iTerm2 says it has; `P` is progress.
pub const TERM_FEATURES: &str = "TERM_FEATURES";
/// Set by terminals built on VTE, to its version.
pub const VTE_VERSION: &str = "VTE_VERSION";
/// Set by kitty in each of its windows.
pub const KITTY_WINDOW_ID: &str = "KITTY_WINDOW_ID";
