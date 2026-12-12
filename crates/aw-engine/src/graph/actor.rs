//! One task per hook. It owns the hook's store, keeps the store's event loop
//! running so streams and background tasks make progress, serves calls from
//! other hooks concurrently, and replaces the instance after a trap so the
//! session can go on.

use std::pin::Pin;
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
    /// Wraps `body`, returning the job and where its result arrives.
    fn new<T, F>(body: F) -> (Self, Reply<T>)
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<HookCtx>, Instance) -> BodyFuture<'a, T> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        let slot: Arc<ReplySlot<T>> = Arc::new(Mutex::new(Some(sender)));
        let reply = Arc::clone(&slot);
        let run: RunJob = Box::new(move |accessor, instance| {
            Box::pin(async move {
                let value = body(accessor, instance).await?;
                if let Some(sender) = lock(&slot).take() {
                    let _ = sender.send(Ok(value));
                }
                Ok(())
            })
        });
        (Self { run, reply }, receiver)
    }
}

/// A handle for calling into one hook. Cheap to clone.
#[derive(Clone)]
pub(crate) struct HookHandle {
    hook: HookRef,
    inbox: mpsc::UnboundedSender<Job>,
}

impl HookHandle {
    pub(crate) fn new(hook: HookRef) -> (Self, mpsc::UnboundedReceiver<Job>) {
        let (inbox, receiver) = mpsc::unbounded_channel();
        (Self { hook, inbox }, receiver)
    }

    /// Runs `body` in the hook's store and waits for its result.
    pub(crate) async fn run<T, F>(&self, body: F) -> Result<T, HookFailure>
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
        let (job, reply) = Job::new(body);
        self.inbox.send(job).map_err(|_| gone())?;
        reply.await.unwrap_or_else(|_| Err(gone()))
    }

    /// Calls `function` of the exported `interface` with `params`.
    pub(crate) async fn call<P, R>(&self, interface: &str, function: &'static str, params: P) -> Result<R, HookFailure>
    where
        P: ComponentNamedList + Lower + Send + Sync + 'static,
        R: ComponentNamedList + Lift + Send + Sync + 'static,
    {
        let interface = interface.to_string();
        self.run(move |accessor, instance| {
            Box::pin(async move {
                let func: TypedFunc<P, R> = export(accessor, instance, &interface, function)?;
                func.call_concurrent(accessor, params).await
            })
        })
        .await
    }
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
    pub(crate) inbox: mpsc::UnboundedReceiver<Job>,
}

impl Actor {
    /// Serves calls until every handle is dropped. Each instance lives until
    /// it traps; the next call gets a fresh one.
    pub(crate) async fn run(mut self) {
        while let Some(first) = self.inbox.recv().await {
            let mut pending = vec![Arc::clone(&first.reply)];
            let mut store = match self.sandbox.store(&self.engine, Arc::clone(&self.services)) {
                Ok(store) => store,
                Err(error) => {
                    let detail = error.to_string();
                    self.fail(&pending, FailureReason::Trap { detail });
                    continue;
                }
            };
            let served = match self.pre.instantiate_async(&mut store).await {
                Ok(instance) => serve(&mut store, instance, first, &mut self.inbox, &mut pending).await,
                Err(error) => Err(error),
            };
            match served {
                Ok(()) => return,
                Err(error) => {
                    let reason = failure_reason(&error, self.sandbox.limits());
                    self.fail(&pending, reason);
                }
            }
        }
    }

    /// Fails the calls in `pending` and reports the failure.
    fn fail(&self, pending: &[Arc<dyn PendingReply>], reason: FailureReason) {
        let failure = HookFailure {
            hook: self.sandbox.hook().clone(),
            reason,
        };
        for reply in pending {
            reply.fail(&failure);
        }
        let mut record = LogRecord::new(LogLevel::Error, HOST, failure.to_string());
        if let FailureReason::Trap { detail } = &failure.reason {
            record.fields.insert("detail".to_string(), detail.clone().into());
        }
        self.services.log.write_to_file(&record);
        let _ = self.services.events.send(SessionEvent::HookFailed(failure));
    }
}

/// Runs calls concurrently in one instance until the inbox closes or the
/// instance traps.
async fn serve(
    store: &mut Store<HookCtx>,
    instance: Instance,
    first: Job,
    inbox: &mut mpsc::UnboundedReceiver<Job>,
    pending: &mut Vec<Arc<dyn PendingReply>>,
) -> wasmtime::Result<()> {
    store
        .run_concurrent(async |accessor| {
            let mut running = FuturesUnordered::new();
            let mut next = Some(first);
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
                tokio::select! {
                    job = inbox.recv() => match job {
                        Some(job) => next = Some(job),
                        None => break,
                    },
                    Some(done) = running.next(), if !running.is_empty() => done?,
                }
            }
            while let Some(done) = running.next().await {
                done?;
            }
            Ok(())
        })
        .await?
}
