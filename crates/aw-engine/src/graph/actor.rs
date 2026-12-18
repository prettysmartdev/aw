//! One task per hook. It owns the hook's store, keeps the store's event loop
//! running so streams and background tasks make progress, serves calls from
//! other hooks concurrently, and replaces the instance after a trap so the
//! session can go on.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use aw_data::LogLevel;
use futures::stream::{FuturesUnordered, StreamExt};
use tokio::sync::{mpsc, oneshot};
use wasmtime::component::{Accessor, ComponentNamedList, Instance, InstancePre, Lift, Lower, TypedFunc};
use wasmtime::{Engine, Store};

use crate::error::{FailureReason, HookFailure, HookRef};
use crate::host::LogRecord;
use crate::host::log::HOST;
use crate::limits::failure_reason;
use crate::sandbox::{HookCtx, Sandbox, Services};
use crate::session::SessionEvent;
use crate::wit::Contract;

type JobFuture<'a> = Pin<Box<dyn Future<Output = wasmtime::Result<()>> + Send + 'a>>;
type RunJob = Box<dyn for<'a> FnOnce(&'a Accessor<HookCtx>, Instance) -> JobFuture<'a> + Send>;

/// The future a job body returns.
pub(crate) type BodyFuture<'a, T> = Pin<Box<dyn Future<Output = wasmtime::Result<T>> + Send + 'a>>;

/// A call into a hook, run inside its store. An error from the body is a
/// trap: it ends the instance.
pub(crate) struct Job {
    run: RunJob,
    reply: Arc<dyn PendingReply>,
}

/// The reply slot of a job, so the actor can fail calls that were in flight
/// when the hook trapped.
trait PendingReply: Send + Sync {
    fn fail(&self, failure: &HookFailure);
    fn is_done(&self) -> bool;
}

type ReplySlot<T> = Mutex<Option<oneshot::Sender<Result<T, HookFailure>>>>;

impl<T: Send> PendingReply for ReplySlot<T> {
    fn fail(&self, failure: &HookFailure) {
        if let Some(sender) = lock(self).take() {
            let _ = sender.send(Err(failure.clone()));
        }
    }

    fn is_done(&self) -> bool {
        lock(self).is_none()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

type Reply<T> = oneshot::Receiver<Result<T, HookFailure>>;

impl Job {
    /// Wraps `body`, returning the job and where its result arrives. With
    /// `cancel`, the job ends without an answer once `cancel` resolves: its
    /// sender, held by the caller, was dropped because the caller stopped
    /// waiting.
    ///
    /// `serving` counts the call as one its hook serves until the job ends:
    /// it returned, was cancelled, was lost to a trap or was never run.
    fn new<T, F>(body: F, cancel: Option<oneshot::Receiver<()>>, serving: Serving) -> (Self, Reply<T>)
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<HookCtx>, Instance) -> BodyFuture<'a, T> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        let slot: Arc<ReplySlot<T>> = Arc::new(Mutex::new(Some(sender)));
        let reply = Arc::clone(&slot);
        let run: RunJob = Box::new(move |accessor, instance| {
            Box::pin(async move {
                let body = body(accessor, instance);
                let value = match cancel {
                    None => body.await?,
                    Some(cancel) => tokio::select! {
                        value = body => value?,
                        _ = cancel => return Ok(()),
                    },
                };
                // A caller awakened on another thread can offer a step
                // immediately on receipt of this reply.
                drop(serving);
                if let Some(sender) = lock(&slot).take() {
                    let _ = sender.send(Ok(value));
                }
                Ok(())
            })
        });
        (Self { run, reply }, receiver)
    }
}

/// A request to replace a hook's instance with one made from new config.
pub(crate) struct Recreate {
    config: Vec<(String, String)>,
    reply: oneshot::Sender<Result<(), FailureReason>>,
}

/// A handle for calling into one hook. Cheap to clone.
#[derive(Clone)]
pub(crate) struct HookHandle {
    hook: HookRef,
    inbox: mpsc::UnboundedSender<Job>,
    control: mpsc::UnboundedSender<Recreate>,
    /// The `aw:hooks` contract the hook's component was built against.
    contract: Contract,
    calls: Arc<Calls>,
}

/// How many calls one hook is serving: those sent to it that have not
/// ended. At a step boundary the driver serves one, its own `run`, and
/// every other hook none (`wit.md` rule 10).
#[derive(Default)]
pub(crate) struct Calls(AtomicUsize);

impl Calls {
    /// The calls being served now.
    pub(crate) fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    /// Counts one more call until the returned guard drops.
    fn enter(self: &Arc<Self>) -> Serving {
        self.0.fetch_add(1, Ordering::SeqCst);
        Serving(Arc::clone(self))
    }
}

/// A call being served; dropping it ends that, however the call ended.
pub(crate) struct Serving(Arc<Calls>);

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Where a hook's task receives its calls and re-creation requests.
pub(crate) struct Inbox {
    pub(crate) jobs: mpsc::UnboundedReceiver<Job>,
    pub(crate) control: mpsc::UnboundedReceiver<Recreate>,
}

impl HookHandle {
    pub(crate) fn new(hook: HookRef, contract: Contract) -> (Self, Inbox) {
        let (inbox, jobs) = mpsc::unbounded_channel();
        let (control, control_receiver) = mpsc::unbounded_channel();
        (
            Self {
                hook,
                inbox,
                control,
                contract,
                calls: Arc::new(Calls::default()),
            },
            Inbox {
                jobs,
                control: control_receiver,
            },
        )
    }

    /// The hook.
    pub(crate) fn hook(&self) -> &HookRef {
        &self.hook
    }

    /// How many calls the hook is serving now, queued ones included.
    pub(crate) fn serving(&self) -> usize {
        self.calls.count()
    }

    /// Replaces the hook's instance with a fresh one whose `wasi:config`
    /// is `config`, once no call is in flight. The hook's state and the
    /// conversation live in the host, so they carry over. If the new
    /// instance cannot be made, the old one stays, with its old config, and
    /// the reason is returned: nothing is half-applied.
    pub(crate) async fn recreate(&self, config: Vec<(String, String)>) -> Result<(), FailureReason> {
        let gone = || FailureReason::Trap {
            detail: "the hook is no longer running".to_string(),
        };
        let (reply, receiver) = oneshot::channel();
        self.control.send(Recreate { config, reply }).map_err(|_| gone())?;
        receiver.await.unwrap_or_else(|_| Err(gone()))
    }

    /// The `aw:hooks` contract the hook's component was built against.
    pub(crate) fn contract(&self) -> Contract {
        self.contract
    }

    /// `interface`, an `aw:hooks` interface, as the hook's component
    /// exports it.
    pub(crate) fn named(&self, interface: &str) -> String {
        self.contract.named(interface)
    }

    /// Runs `body` in the hook's store and waits for its result.
    pub(crate) async fn run<T, F>(&self, body: F) -> Result<T, HookFailure>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<HookCtx>, Instance) -> BodyFuture<'a, T> + Send + 'static,
    {
        self.submit(body).await
    }

    /// Like [`run`](Self::run), but `body` is handed to the hook now, not
    /// when the returned future is first polled: it runs whether or not
    /// anyone waits for its result.
    pub(crate) fn submit<T, F>(
        &self,
        body: F,
    ) -> impl Future<Output = Result<T, HookFailure>> + Send + 'static + use<T, F>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<HookCtx>, Instance) -> BodyFuture<'a, T> + Send + 'static,
    {
        let hook = self.hook.clone();
        let gone = move || HookFailure {
            hook,
            reason: FailureReason::Trap {
                detail: "the hook is no longer running".to_string(),
            },
        };
        let (job, reply) = Job::new(body, None, self.calls.enter());
        let sent = self.inbox.send(job).is_ok();
        async move {
            if !sent {
                return Err(gone());
            }
            reply.await.unwrap_or_else(|_| Err(gone()))
        }
    }

    /// Like [`run`](Self::run), but the call stops being served when the
    /// caller stops waiting for it: dropping the returned future ends the
    /// job. Wasmtime does not cancel a guest task whose call is dropped, so
    /// the guest's task is left to finish on its own, but the hook no longer
    /// counts the call as in flight, and a call that may never complete
    /// (`input.waiting`) does not hold off re-creating the instance at the
    /// turn boundary.
    pub(crate) async fn run_cancellable<T, F>(&self, body: F) -> Result<T, HookFailure>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<HookCtx>, Instance) -> BodyFuture<'a, T> + Send + 'static,
    {
        let gone = || HookFailure {
            hook: self.hook.clone(),
            reason: FailureReason::Trap {
                detail: "the hook is no longer running".to_string(),
            },
        };
        // Dropped with this future, which ends the job.
        let (_waiting, cancel) = oneshot::channel::<()>();
        let (job, reply) = Job::new(body, Some(cancel), self.calls.enter());
        self.inbox.send(job).map_err(|_| gone())?;
        reply.await.unwrap_or_else(|_| Err(gone()))
    }

    /// Calls `function` of the exported `interface` with `params`.
    pub(crate) async fn call<P, R>(&self, interface: &str, function: &'static str, params: P) -> Result<R, HookFailure>
    where
        P: ComponentNamedList + Lower + Send + Sync + 'static,
        R: ComponentNamedList + Lift + Send + Sync + 'static,
    {
        let interface = self.contract.named(interface);
        self.run(move |accessor, instance| {
            Box::pin(async move {
                let func: TypedFunc<P, R> = export(accessor, instance, &interface, function)?;
                func.call_concurrent(accessor, params).await
            })
        })
        .await
    }

    /// Calls `function` of the exported `interface` with `params`, a
    /// function a later version of `interface` added: `None` when the hook's
    /// component, built against an earlier version, does not export it.
    /// With `cancellable`, as [`run_cancellable`](Self::run_cancellable).
    pub(crate) async fn call_if_exported<P, R>(
        &self,
        interface: &str,
        function: &'static str,
        params: P,
        cancellable: bool,
    ) -> Result<Option<R>, HookFailure>
    where
        P: ComponentNamedList + Lower + Send + Sync + 'static,
        R: ComponentNamedList + Lift + Send + Sync + 'static,
    {
        let interface = self.contract.named(interface);
        if cancellable {
            self.run_cancellable(move |accessor, instance| {
                Box::pin(call_optional(accessor, instance, interface, function, params))
            })
            .await
        } else {
            self.run(move |accessor, instance| Box::pin(call_optional(accessor, instance, interface, function, params)))
                .await
        }
    }
}

/// Calls `function` of `interface` on `instance`, or returns `None` when the
/// component does not export it.
async fn call_optional<P, R>(
    accessor: &Accessor<HookCtx>,
    instance: Instance,
    interface: String,
    function: &'static str,
    params: P,
) -> wasmtime::Result<Option<R>>
where
    P: ComponentNamedList + Lower + Send + Sync + 'static,
    R: ComponentNamedList + Lift + Send + Sync + 'static,
{
    let Some(func) = optional_export::<P, R>(accessor, instance, &interface, function)? else {
        return Ok(None);
    };
    Ok(Some(func.call_concurrent(accessor, params).await?))
}

/// Looks up a typed export of `instance`, or `None` when the component does
/// not export `function` of `interface`.
fn optional_export<P, R>(
    accessor: &Accessor<HookCtx>,
    instance: Instance,
    interface: &str,
    function: &str,
) -> wasmtime::Result<Option<TypedFunc<P, R>>>
where
    P: ComponentNamedList + Lower + Send + Sync + 'static,
    R: ComponentNamedList + Lift + Send + Sync + 'static,
{
    accessor.with(|mut store| {
        let Some(interface_index) = instance.get_export_index(&mut store, None, interface) else {
            return Ok(None);
        };
        let Some(function_index) = instance.get_export_index(&mut store, Some(&interface_index), function) else {
            return Ok(None);
        };
        instance.get_typed_func(&mut store, function_index).map(Some)
    })
}

/// Looks up a typed export of `instance`.
pub(crate) fn export<P, R>(
    accessor: &Accessor<HookCtx>,
    instance: Instance,
    interface: &str,
    function: &str,
) -> wasmtime::Result<TypedFunc<P, R>>
where
    P: ComponentNamedList + Lower + Send + Sync + 'static,
    R: ComponentNamedList + Lift + Send + Sync + 'static,
{
    accessor.with(|mut store| {
        let missing = || wasmtime::format_err!("the component does not export `{interface}#{function}`");
        let interface_index = instance
            .get_export_index(&mut store, None, interface)
            .ok_or_else(missing)?;
        let function_index = instance
            .get_export_index(&mut store, Some(&interface_index), function)
            .ok_or_else(missing)?;
        instance.get_typed_func(&mut store, function_index)
    })
}

/// Everything a hook's task needs.
pub(crate) struct Actor {
    pub(crate) engine: Engine,
    pub(crate) sandbox: Sandbox,
    pub(crate) pre: InstancePre<HookCtx>,
    pub(crate) services: Arc<Services>,
    pub(crate) inbox: Inbox,
}

/// An instance made before its hook's task started.
pub(crate) type Ready = (Store<HookCtx>, Instance);

/// Why [`serve`] returned without a trap.
enum Served {
    /// Every handle is gone.
    Closed,
    /// A re-creation was asked for, and no call is in flight.
    Recreate(Recreate),
}

impl Actor {
    /// Serves calls until every handle is dropped. Each instance lives until
    /// it traps, or until it is re-created with new config; the next call
    /// after a trap gets a fresh one.
    /// `ready`, if given, serves the first calls.
    pub(crate) async fn run(mut self, ready: Option<Ready>) {
        let mut live: Option<(Store<HookCtx>, Instance)> = ready;
        let mut first: Option<Job> = None;
        loop {
            if live.is_none() && first.is_none() {
                tokio::select! {
                    job = self.inbox.jobs.recv() => match job {
                        Some(job) => first = Some(job),
                        None => return,
                    },
                    Some(recreate) = self.inbox.control.recv() => {
                        if let Some(made) = self.recreate(recreate).await {
                            live = Some(made);
                        }
                        continue;
                    }
                }
            }
            let mut pending: Vec<Arc<dyn PendingReply>> = first.iter().map(|job| Arc::clone(&job.reply)).collect();
            let (mut store, instance) = match live.take() {
                Some(made) => made,
                None => match self.guarded(None).await {
                    Ok(made) => made,
                    Err(reason) => {
                        first = None;
                        self.fail(&pending, reason);
                        continue;
                    }
                },
            };
            let served = serve(&mut store, instance, first.take(), &mut self.inbox, &mut pending).await;
            match served {
                Ok(Served::Closed) => return,
                Ok(Served::Recreate(recreate)) => {
                    live = Some(self.recreate(recreate).await.unwrap_or((store, instance)));
                }
                Err(error) => {
                    let reason = failure_reason(&error, self.sandbox.limits());
                    self.fail(&pending, reason);
                }
            }
        }
    }

    /// Makes the hook's first instance now rather than at its first call,
    /// so a hook that cannot start is known before it joins a graph.
    pub(crate) async fn start(&self) -> Result<Ready, FailureReason> {
        self.instantiate(None).await
    }

    /// A new instance made while the session runs, if its guard allows it.
    async fn guarded(&self, config: Option<&[(String, String)]>) -> Result<(Store<HookCtx>, Instance), FailureReason> {
        self.sandbox
            .admitted(&self.services, config)
            .map_err(|why| FailureReason::Refused { why })?;
        self.instantiate(config).await
    }

    /// A new store and instance, with `config` or the sandbox's own.
    async fn instantiate(
        &self,
        config: Option<&[(String, String)]>,
    ) -> Result<(Store<HookCtx>, Instance), FailureReason> {
        let mut store = self
            .sandbox
            .store(&self.engine, Arc::clone(&self.services), config)
            .map_err(|error| FailureReason::Trap {
                detail: error.to_string(),
            })?;
        match self.pre.instantiate_async(&mut store).await {
            Ok(instance) => Ok((store, instance)),
            Err(error) => Err(failure_reason(&error, self.sandbox.limits())),
        }
    }

    /// Makes an instance with `recreate`'s config and, if that works, keeps
    /// the config for later instances and returns it. Answers the request
    /// either way; one nobody waits for any more is dropped.
    async fn recreate(&mut self, recreate: Recreate) -> Option<(Store<HookCtx>, Instance)> {
        if recreate.reply.is_closed() {
            return None;
        }
        match self.guarded(Some(&recreate.config)).await {
            Ok(made) => {
                self.sandbox.set_config(recreate.config);
                let _ = recreate.reply.send(Ok(()));
                Some(made)
            }
            Err(reason) => {
                let _ = recreate.reply.send(Err(reason));
                None
            }
        }
    }

    /// Fails the calls in `pending` and reports the failure.
    fn fail(&self, pending: &[Arc<dyn PendingReply>], reason: FailureReason) {
        let failure = HookFailure {
            hook: self.sandbox.hook().clone(),
            reason,
        };
        let mut record = LogRecord::new(LogLevel::Error, HOST, failure.to_string());
        if let FailureReason::Trap { detail } = &failure.reason {
            record.fields.insert("detail".to_string(), detail.clone().into());
        }
        self.services.log.write_to_file(&record);
        // Reported before the callers are answered, so one that looks at the
        // session's events as soon as its call fails finds the failure there.
        let _ = self.services.events.send(SessionEvent::HookFailed(failure.clone()));
        for reply in pending {
            reply.fail(&failure);
        }
    }
}

/// Runs calls concurrently in one instance until the inbox closes, a
/// re-creation is asked for and no call is in flight, or the instance traps.
async fn serve(
    store: &mut Store<HookCtx>,
    instance: Instance,
    first: Option<Job>,
    inbox: &mut Inbox,
    pending: &mut Vec<Arc<dyn PendingReply>>,
) -> wasmtime::Result<Served> {
    store
        .run_concurrent(async |accessor| {
            let mut running = FuturesUnordered::new();
            let mut next = first;
            let mut recreate: Option<Recreate> = None;
            loop {
                if let Some(Job { run, reply }) = next.take() {
                    pending.retain(|pending| !pending.is_done());
                    if !pending.iter().any(|pending| Arc::ptr_eq(pending, &reply)) {
                        pending.push(reply);
                    }
                    let call = accessor.with(|mut store| store.data_mut().budget.start_call());
                    running.push(Box::pin(async move {
                        let done = run(accessor, instance).await;
                        accessor.with(|mut store| store.data_mut().budget.end_call(call));
                        done
                    }) as JobFuture<'_>);
                }
                if running.is_empty()
                    && let Some(asked) = recreate.take()
                {
                    return Ok(Served::Recreate(asked));
                }
                tokio::select! {
                    job = inbox.jobs.recv() => match job {
                        Some(job) => next = Some(job),
                        None => break,
                    },
                    Some(asked) = inbox.control.recv(), if recreate.is_none() => recreate = Some(asked),
                    Some(done) = running.next(), if !running.is_empty() => done?,
                }
            }
            while let Some(done) = running.next().await {
                done?;
            }
            Ok(Served::Closed)
        })
        .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_hook_serves_a_call_from_when_it_is_sent_until_it_ends() {
        let hook = HookRef {
            name: "tools".to_string(),
            location: None,
        };
        let (handle, mut inbox) = HookHandle::new(hook, Contract::Current);
        assert_eq!(handle.serving(), 0);

        // Queued, not yet run: it already counts.
        let caller = handle.clone();
        let call = tokio::spawn(async move { caller.run(|_, _| Box::pin(async { Ok(()) })).await });
        let job = inbox.jobs.recv().await.expect("the call was sent");
        assert_eq!(handle.serving(), 1);

        // A call the hook never ran, because it stopped, no longer counts.
        drop(job);
        assert!(call.await.unwrap().is_err(), "the hook is gone");
        assert_eq!(handle.serving(), 0);

        // Nor does one whose hook is no longer there to take it.
        drop(inbox);
        assert!(handle.run(|_, _| Box::pin(async { Ok(()) })).await.is_err());
        assert_eq!(handle.serving(), 0);
    }
}
