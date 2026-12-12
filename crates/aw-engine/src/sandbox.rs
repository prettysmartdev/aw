//! Per-hook sandboxes: each hook runs in its own store with exactly the
//! capabilities its manifest entry grants.

use std::sync::Arc;

use aw_data::manifest::{FsMode, HttpGrant};
use aw_data::{Grants, Limits, ProcessEnv, ResolvedHook};
use http::uri::{Scheme, Uri};
use tokio::sync::mpsc::UnboundedSender;
use wasmtime::component::ResourceTable;
use wasmtime::{Engine, Store, UpdateDeadline};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::WasiConfigVariables;
use wasmtime_wasi_http::{RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView};

use crate::error::{Denial, DeniedCapability, EngineError, HookRef};
use crate::host::{ConversationStore, LogSink, ProcessPolicy, StateStore, StatusBoard, Terminal};
use crate::limits::{ComputeBudget, LimitExceeded, MemoryCap};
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
    pub(crate) events: UnboundedSender<SessionEvent>,
    pub(crate) aborts: UnboundedSender<EngineError>,
    /// The session's slash commands and the changes they wait to apply.
    pub(crate) registry: crate::commands::Registry,
    /// Where `aw:host/manifest` calls go: the session's run loop.
    pub(crate) manifest: UnboundedSender<crate::manifest::ManifestMessage>,
}

impl Services {
    /// Ends the session with `error`.
    pub(crate) fn abort(&self, error: EngineError) {
        let _ = self.aborts.send(error);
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
    config: WasiConfigVariables,
}

impl HookCtx {
    pub(crate) fn config(&mut self) -> wasmtime_wasi_config::WasiConfig<'_> {
        wasmtime_wasi_config::WasiConfig::from(&self.config)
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
}

impl Sandbox {
    /// Captures the hook's grants. Fails if a granted directory cannot be
    /// opened.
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
                .config
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            limits: hook.limits,
            process: ProcessPolicy::new(hook, env),
            writes_conversation: hook.writes_conversation(),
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
        let ctx = HookCtx {
            hook: self.hook.clone(),
            budget: ComputeBudget::new(self.limits.call_timeout_ms),
            memory: MemoryCap::new(self.limits.memory_mb),
            wasi: self.wasi_ctx()?,
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            http_policy: HttpPolicy {
                hook: self.hook.clone(),
                allowed: self.grants.http.clone(),
                events: services.events.clone(),
            },
            process: self.process.clone(),
            writes_conversation: self.writes_conversation,
            status_lines: self.grants.status,
            terminal: self.grants.terminal,
            terminal_denied: false,
            manifest: self.grants.manifest,
            suggest: self.grants.suggest,
            suggest_denied: false,
            stdio: self.grants.stdio,
            stdio_denied: false,
            config: config.unwrap_or(&self.config).iter().cloned().collect(),
            services,
        };
        let mut store = Store::new(engine, ctx);
        store.limiter(|ctx| &mut ctx.memory);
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

/// The HTTP allowlist of one hook. Each request is checked, so a redirect to
/// another host is a new request and checked again.
struct HttpPolicy {
    hook: HookRef,
    allowed: Vec<HttpGrant>,
    events: UnboundedSender<SessionEvent>,
}

impl HttpPolicy {
    fn allows(&self, uri: &Uri) -> Result<(), String> {
        let host = uri.host().unwrap_or_default().to_ascii_lowercase();
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme() == Some(&Scheme::HTTP) { 80 } else { 443 });
        if self
            .allowed
            .iter()
            .any(|grant| grant.host == host && grant.port == port)
        {
            Ok(())
        } else {
            Err(format!("{host}:{port}"))
        }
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
        if let Err(authority) = self.allows(request.uri()) {
            let _ = self.events.send(SessionEvent::Denied(Denial {
                hook: self.hook.clone(),
                capability: DeniedCapability::Http { authority },
            }));
            return Box::new(async { Err(wasmtime_wasi_http::Error::HttpRequestDenied) });
        }
        Box::new(async move {
            use http_body_util::BodyExt;
            let (response, io) = wasmtime_wasi_http::default_send_request(request, options).await?;
            Ok((
                response.map(BodyExt::boxed_unsync),
                Box::new(io) as Box<dyn Future<Output = _> + Send>,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(allowed: &[&str]) -> HttpPolicy {
        HttpPolicy {
            hook: HookRef {
                name: "h".into(),
                location: None,
            },
            allowed: allowed.iter().map(|grant| grant.parse().unwrap()).collect(),
            events: tokio::sync::mpsc::unbounded_channel().0,
        }
    }

    #[test]
    fn http_allowlist_matches_host_and_port() {
        let policy = policy(&["api.example.com:443", "localhost:11434"]);
        let allows = |uri: &str| policy.allows(&uri.parse().unwrap());
        assert_eq!(allows("https://api.example.com/v1"), Ok(()));
        assert_eq!(allows("https://API.Example.com:443/v1"), Ok(()));
        assert_eq!(allows("http://localhost:11434/api"), Ok(()));
        assert_eq!(
            allows("http://api.example.com/v1"),
            Err("api.example.com:80".to_string())
        );
        assert_eq!(
            allows("https://evil.example.com/"),
            Err("evil.example.com:443".to_string())
        );
        assert_eq!(allows("http://localhost:8080/"), Err("localhost:8080".to_string()));
    }
}
