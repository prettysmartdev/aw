//! Per-hook sandboxes: each hook runs in its own store with exactly the
//! capabilities its manifest entry grants.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aw_data::manifest::{FsMode, HttpGrant};
use aw_data::{Grants, Limits, ProcessEnv, ResolvedHook};
use http::uri::{Scheme, Uri};
use tokio::sync::mpsc::UnboundedSender;

use crate::events::EventSender;
use wasmtime::component::ResourceTable;
use wasmtime::{Engine, Store, UpdateDeadline};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::WasiConfigVariables;
use wasmtime_wasi_http::{RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView};

use crate::calls::Calls;
use crate::error::{Denial, DeniedCapability, EngineError, FailureReason, HookRef};
use crate::held::Held;
use crate::host::rate::Burst;
use crate::host::{ConversationStore, LogSink, ProcessPolicy, StateStore, StatusBoard, Terminal};
use crate::limits::{self, ComputeBudget, LimitExceeded, MemoryCap};
use crate::net::{self, Resolve, SystemResolver};
use crate::session::SessionEvent;

/// What every hook of one session shares.
pub(crate) struct Services {
    /// Keeps other aw processes out of the session's files while it runs.
    pub(crate) _lock: aw_data::session::SessionLock,
    pub(crate) state: StateStore,
    pub(crate) conversation: ConversationStore,
    pub(crate) status: StatusBoard,
    pub(crate) log: LogSink,
    pub(crate) terminal: Arc<dyn Terminal>,
    pub(crate) events: EventSender,
    pub(crate) aborts: UnboundedSender<EngineError>,
    /// The session's slash commands and the changes they wait to apply.
    pub(crate) registry: crate::commands::Registry,
    /// Where `aw:host/manifest` calls go: the session's run loop.
    pub(crate) manifest: UnboundedSender<crate::manifest::ManifestMessage>,
    /// Whether the driver runs the session, so an abort ends it; not when
    /// the hooks are called directly, as the test harness does.
    pub(crate) running: AtomicBool,
    /// The programs the hooks started, to end what runs when the session
    /// does.
    pub(crate) processes: crate::host::Processes,
    /// Asked before an instance is made while the session runs.
    pub(crate) guard: Option<Arc<dyn InstanceGuard>>,
}

/// Decides whether a new instance of a hook may be made while a session
/// runs: at a hook's first use, after a trap and when a changed setting
/// re-creates it. The layer above implements it for what only it can know,
/// such as whether the user approved a file the hook's config names, or
/// whether the plugin the hook is from still matches its pin. Not asked
/// about the instances a session's start or an approved reload make at
/// once.
pub trait InstanceGuard: Send + Sync {
    /// Whether hook `hook`, holding `grants`, may get an instance whose
    /// `wasi:config` is `config`; else why not, a
    /// [`FailureReason::Refused`] or [`FailureReason::Unpinned`] in words
    /// that complete "hook `x` was not started: ".
    fn admit(&self, hook: &str, grants: &Grants, config: &[(String, String)]) -> Result<(), FailureReason>;
}

impl Services {
    /// Ends the session with `error`.
    pub(crate) fn abort(&self, error: EngineError) {
        let _ = self.aborts.send(error);
    }

    /// Marks the session as run by its driver: from now on an abort ends it.
    pub(crate) fn run(&self) {
        self.running.store(true, Ordering::SeqCst);
    }

    /// Whether an abort ends the session, so the hook that caused it need
    /// not go on.
    pub(crate) fn aborts_end_the_session(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

/// The data of one hook's store.
pub(crate) struct HookCtx {
    pub(crate) hook: HookRef,
    pub(crate) services: Arc<Services>,
    pub(crate) budget: ComputeBudget,
    memory: MemoryCap,
    wasi: WasiCtx,
    pub(crate) table: ResourceTable,
    http: WasiHttpCtx,
    http_policy: HttpPolicy,
    pub(crate) process: ProcessPolicy,
    /// What each call in flight into the hook started: the child processes
    /// and tool calls a cancelled call is ended with.
    pub(crate) calls: Calls,
    /// What the host holds for this instance outside its memory cap, each
    /// kind within its bound.
    pub(crate) held: Arc<Held>,
    /// Whether the hook may append to and replace the conversation.
    pub(crate) writes_conversation: bool,
    /// The most status lines the hook may show; 0 for none.
    pub(crate) status_lines: u8,
    /// Whether the hook may read from and write to the terminal.
    pub(crate) terminal: bool,
    /// Whether the user has been told this instance was denied the
    /// terminal.
    pub(crate) terminal_denied: bool,
    /// Whether the hook may read and edit the manifest.
    pub(crate) manifest: bool,
    /// Whether the hook may suggest the user's next message.
    pub(crate) suggest: bool,
    /// Whether the user was told this instance may not suggest.
    pub(crate) suggest_denied: bool,
    /// Whether the hook may use stdin and stdout as lines in stdio mode.
    pub(crate) stdio: bool,
    /// Whether the user was told this instance may not use stdio.
    pub(crate) stdio_denied: bool,
    /// Whether the hook joins the `input` stack: its reads of a line are
    /// the user's next message. Any other hook's read is a question.
    pub(crate) reads_input: bool,
    /// How many records this instance logged lately (`aw:host/log`).
    pub(crate) log_rate: Burst,
    /// How many of this instance's process starts were denied lately.
    pub(crate) spawn_denials: Burst,
    config: WasiConfigVariables,
}

impl HookCtx {
    pub(crate) fn config(&mut self) -> wasmtime_wasi_config::WasiConfig<'_> {
        wasmtime_wasi_config::WasiConfig::from(&self.config)
    }

    /// Replaces what the instance reads from `wasi:config`, in place: for
    /// the driver, whose instance runs the whole session.
    pub(crate) fn set_config(&mut self, config: Vec<(String, String)>) {
        self.config = config.into_iter().collect();
    }
}

impl WasiView for HookCtx {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for HookCtx {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            hooks: &mut self.http_policy,
            table: &mut self.table,
            ctx: &mut self.http,
        }
    }
}

/// Everything needed to build one hook's store, as many times as the hook is
/// instantiated.
pub(crate) struct Sandbox {
    hook: HookRef,
    grants: Grants,
    env: Vec<(String, String)>,
    config: Vec<(String, String)>,
    limits: Limits,
    process: ProcessPolicy,
    writes_conversation: bool,
    reads_input: bool,
}

impl Sandbox {
    /// Captures the hook's grants and config. Fails if a granted directory
    /// cannot be opened, or a variable its config reads is not set.
    pub(crate) fn new(hook: &ResolvedHook, env: &ProcessEnv) -> Result<Self, EngineError> {
        let sandbox = Self {
            hook: HookRef::of(hook),
            grants: hook.grants.clone(),
            env: hook
                .grants
                .env
                .iter()
                .filter_map(|name| Some((name.clone(), env.var(name)?.to_string())))
                .collect(),
            config: hook
                .config_values()
                .map_err(|error| EngineError::Manifest(Box::new(error)))?,
            limits: hook.limits,
            process: ProcessPolicy::new(hook, env),
            writes_conversation: hook.writes_conversation(),
            reads_input: hook.joins(aw_data::HookKind::Input),
        };
        sandbox.wasi_ctx()?;
        Ok(sandbox)
    }

    pub(crate) fn hook(&self) -> &HookRef {
        &self.hook
    }

    pub(crate) fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Whether the session's guard lets an instance with `config`, or the
    /// hook's own, be made.
    pub(crate) fn admitted(
        &self,
        services: &Services,
        config: Option<&[(String, String)]>,
    ) -> Result<(), FailureReason> {
        match &services.guard {
            Some(guard) => guard.admit(&self.hook.name, &self.grants, config.unwrap_or(&self.config)),
            None => Ok(()),
        }
    }

    /// Keeps `config` for every later instance, once an instance made with
    /// it has started.
    pub(crate) fn set_config(&mut self, config: Vec<(String, String)>) {
        self.config = config;
    }

    /// A fresh store for one instance of the hook, with `config` in place of
    /// the hook's own when given.
    pub(crate) fn store(
        &self,
        engine: &Engine,
        services: Arc<Services>,
        config: Option<&[(String, String)]>,
    ) -> Result<Store<HookCtx>, EngineError> {
        let calls = Calls::default();
        let mut table = ResourceTable::new();
        table.set_max_capacity(limits::MAX_HOST_RESOURCES);
        let mut http = WasiHttpCtx::new();
        http.set_field_size_limit(limits::MAX_HTTP_FIELDS);
        let ctx = HookCtx {
            hook: self.hook.clone(),
            budget: ComputeBudget::new(self.limits.call_timeout_ms),
            memory: MemoryCap::new(self.limits.memory_mb),
            wasi: self.wasi_ctx()?,
            table,
            http,
            http_policy: HttpPolicy {
                hook: self.hook.clone(),
                allowed: self.grants.http.clone(),
                schemes: self.grants.schemes.clone(),
                resolver: Arc::new(SystemResolver),
                events: services.events.clone(),
            },
            process: self.process.clone(),
            calls: calls.clone(),
            held: Held::new(&self.hook.name, &self.limits),
            writes_conversation: self.writes_conversation,
            status_lines: self.grants.status,
            terminal: self.grants.terminal,
            terminal_denied: false,
            manifest: self.grants.manifest,
            suggest: self.grants.suggest,
            suggest_denied: false,
            stdio: self.grants.stdio,
            stdio_denied: false,
            reads_input: self.reads_input,
            log_rate: crate::host::log::log_burst(),
            spawn_denials: crate::host::process_denials(),
            config: config.unwrap_or(&self.config).iter().cloned().collect(),
            services,
        };
        let mut store = Store::new(engine, ctx);
        store.limiter(|ctx| &mut ctx.memory);
        // What `memory_mb` does not count is bounded here: what one call
        // copies into the host, and how many resources, streams, futures
        // and tasks the host keeps for the instance.
        store.set_hostcall_fuel(limits::transfer_bytes(&self.limits));
        store.set_max_component_handles(limits::MAX_HANDLES);
        if let Some(table) = store.concurrent_resource_table() {
            table.set_max_capacity(limits::MAX_ASYNC_ENTRIES);
        }
        store.task_group_hook(calls.hook());
        store.call_hook(|mut ctx, transition| {
            ctx.data_mut().budget.observe(transition);
            Ok(())
        });
        store.epoch_deadline_callback(|ctx| {
            if ctx.data().budget.exceeded() {
                Err(LimitExceeded::Deadline.into())
            } else {
                Ok(UpdateDeadline::Yield(1))
            }
        });
        store.set_epoch_deadline(1);
        Ok(store)
    }

    /// The WASI context: granted preopens and variables, no sockets, no stdio.
    fn wasi_ctx(&self) -> Result<WasiCtx, EngineError> {
        let mut builder = WasiCtxBuilder::new();
        builder.allow_tcp(false).allow_udp(false).allow_ip_name_lookup(false);
        for (name, value) in &self.env {
            builder.env(name, value);
        }
        for preopen in &self.grants.fs {
            let perms = match preopen.mode {
                FsMode::ReadOnly => FsPerms::ReadOnly,
                FsMode::ReadWrite => FsPerms::ReadWrite,
            };
            builder
                .preopened_dir(&preopen.host, &preopen.guest, perms)
                .map_err(|source| EngineError::Preopen {
                    hook: self.hook.clone(),
                    path: preopen.host.clone(),
                    source,
                })?;
        }
        Ok(builder.build())
    }
}

/// The HTTP policy of one hook: the hosts and schemes it is granted, and
/// the addresses it may reach. Each request is checked, so a redirect to
/// another host is a new request and checked again.
struct HttpPolicy {
    hook: HookRef,
    allowed: Vec<HttpGrant>,
    /// Schemes besides `https`.
    schemes: Vec<String>,
    resolver: Arc<dyn Resolve>,
    events: EventSender,
}

/// A request the grants allow: where it goes, and whether a grant names
/// its host exactly, so that it may reach an address that is not public.
#[derive(Debug, PartialEq, Eq)]
struct Allowed {
    host: String,
    port: u16,
    named: bool,
}

impl HttpPolicy {
    fn allows(&self, uri: &Uri) -> Result<Allowed, DeniedCapability> {
        let host = uri.host().unwrap_or_default().to_ascii_lowercase();
        // Without a scheme or a host there is nothing to judge, and what
        // would be sent is not what a grant names.
        let Some(scheme) = uri.scheme_str().filter(|_| !host.is_empty()) else {
            return Err(DeniedCapability::Http {
                authority: uri.authority().map(ToString::to_string).unwrap_or_default(),
            });
        };
        let scheme = scheme.to_ascii_lowercase();
        let plain = uri.scheme() == Some(&Scheme::HTTP);
        let port = uri.port_u16().unwrap_or(if plain { 80 } else { 443 });
        let authority = format!("{host}:{port}");
        if scheme != "https" && !self.schemes.contains(&scheme) {
            return Err(DeniedCapability::HttpScheme { scheme, authority });
        }
        let matching = self.allowed.iter().filter(|grant| grant.allows(&host, port));
        let mut allowed = None;
        for grant in matching {
            let named = grant.names(&host);
            allowed = Some(named);
            if named {
                break;
            }
        }
        match allowed {
            Some(named) => Ok(Allowed { host, port, named }),
            None => Err(DeniedCapability::Http { authority }),
        }
    }

    fn deny(events: &EventSender, hook: &HookRef, capability: DeniedCapability) {
        let _ = events.send(SessionEvent::Denied(Denial {
            hook: hook.clone(),
            capability,
        }));
    }
}

type ResponseFuture = Box<
    dyn Future<
            Output = wasmtime_wasi_http::Result<(
                http::Response<WasiBody>,
                Box<dyn Future<Output = wasmtime_wasi_http::Result<()>> + Send>,
            )>,
        > + Send,
>;

impl WasiHttpHooks for HttpPolicy {
    fn send_request(
        &mut self,
        request: http::Request<WasiBody>,
        options: Option<RequestOptions>,
        _response_processed: Box<dyn Future<Output = wasmtime_wasi_http::Result<()>> + Send>,
    ) -> ResponseFuture {
        let allowed = match self.allows(request.uri()) {
            Ok(allowed) => allowed,
            Err(capability) => {
                Self::deny(&self.events, &self.hook, capability);
                return Box::new(async { Err(wasmtime_wasi_http::Error::HttpRequestDenied) });
            }
        };
        let resolver = self.resolver.clone();
        let events = self.events.clone();
        let hook = self.hook.clone();
        Box::new(async move {
            let Allowed { host, port, named } = allowed;
            let addresses = match net::checked(resolver.as_ref(), &host, port, named).await? {
                Ok(addresses) => addresses,
                Err(refused) => {
                    Self::deny(
                        &events,
                        &hook,
                        DeniedCapability::HttpAddress {
                            authority: format!("{host}:{port}"),
                            address: refused.address,
                            reason: refused.reason,
                        },
                    );
                    return Err(wasmtime_wasi_http::Error::HttpRequestDenied);
                }
            };
            net::send(request, options, host, addresses).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(allowed: &[&str], schemes: &[&str]) -> HttpPolicy {
        HttpPolicy {
            hook: HookRef {
                name: "h".into(),
                location: None,
            },
            allowed: allowed.iter().map(|grant| grant.parse().unwrap()).collect(),
            schemes: schemes.iter().map(ToString::to_string).collect(),
            resolver: Arc::new(SystemResolver),
            events: crate::events::channel().0,
        }
    }

    fn allowed(host: &str, port: u16, named: bool) -> Result<Allowed, DeniedCapability> {
        Ok(Allowed {
            host: host.into(),
            port,
            named,
        })
    }

    fn http(authority: &str) -> Result<Allowed, DeniedCapability> {
        Err(DeniedCapability::Http {
            authority: authority.into(),
        })
    }

    #[test]
    fn http_allowlist_matches_host_and_port() {
        let policy = policy(&["api.example.com:443", "localhost:11434"], &["http"]);
        let allows = |uri: &str| policy.allows(&uri.parse().unwrap());
        assert_eq!(
            allows("https://api.example.com/v1"),
            allowed("api.example.com", 443, true)
        );
        assert_eq!(
            allows("https://API.Example.com:443/v1"),
            allowed("api.example.com", 443, true)
        );
        assert_eq!(allows("http://localhost:11434/api"), allowed("localhost", 11434, true));
        assert_eq!(allows("http://api.example.com/v1"), http("api.example.com:80"));
        assert_eq!(allows("https://evil.example.com/"), http("evil.example.com:443"));
        assert_eq!(allows("http://localhost:8080/"), http("localhost:8080"));
    }

    #[test]
    fn patterns_allow_public_hosts_only_by_name_reach_private_ones() {
        let policy = policy(&["*.example.com:443", "*:8443", "intranet.example.com:443"], &[]);
        let allows = |uri: &str| policy.allows(&uri.parse().unwrap());
        assert_eq!(
            allows("https://api.example.com/"),
            allowed("api.example.com", 443, false)
        );
        assert_eq!(
            allows("https://intranet.example.com/"),
            allowed("intranet.example.com", 443, true)
        );
        assert_eq!(allows("https://docs.rs:8443/"), allowed("docs.rs", 8443, false));
        assert_eq!(allows("https://example.com/"), http("example.com:443"));
        assert_eq!(allows("https://127.0.0.1:8443/"), http("127.0.0.1:8443"));
        assert_eq!(allows("https://localhost:8443/"), http("localhost:8443"));
    }

    #[test]
    fn only_https_is_allowed_without_a_scheme_grant() {
        let refused = policy(&["localhost:11434", "api.example.com:80"], &[]);
        assert_eq!(
            refused.allows(&"http://localhost:11434/api".parse().unwrap()),
            Err(DeniedCapability::HttpScheme {
                scheme: "http".into(),
                authority: "localhost:11434".into()
            })
        );
        let granted = policy(&["localhost:11434"], &["http"]);
        assert_eq!(
            granted.allows(&"http://localhost:11434/api".parse().unwrap()),
            allowed("localhost", 11434, true)
        );
    }
}
