//! The shared Wasmtime engine.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use wasmtime::{Config, Engine};

use crate::error::EngineError;

/// How often the engine's epoch advances. Deadlines are checked, and
/// long-running hooks yield, at this granularity.
pub(crate) const EPOCH_TICK: Duration = Duration::from_millis(10);

/// The WebAssembly engine shared by every component in the process.
///
/// It runs WASI 0.3 components with the component-model async ABI and
/// interrupts guests at every epoch tick, so deadlines can be enforced.
#[derive(Clone)]
pub struct Runtime {
    engine: Engine,
    _ticker: Arc<EpochTicker>,
}

impl Runtime {
    /// Creates the engine and starts its epoch ticker.
    pub fn new() -> Result<Self, EngineError> {
        let mut config = Config::new();
        config.wasm_component_model_async(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(EngineError::Runtime)?;
        let ticker = EpochTicker::start(engine.clone());
        Ok(Self {
            engine,
            _ticker: Arc::new(ticker),
        })
    }

    /// The Wasmtime engine.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// A hex fingerprint of the settings compiled code depends on, so cached
    /// artifacts are only reused by a compatible engine.
    pub fn engine_hash(&self) -> String {
        let mut hasher = DefaultHasher::new();
        self.engine.precompile_compatibility_hash().hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

/// Advances the engine's epoch on a background thread until dropped.
struct EpochTicker {
    stop: Arc<AtomicBool>,
}

impl EpochTicker {
    fn start(engine: Engine) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                thread::sleep(EPOCH_TICK);
                engine.increment_epoch();
            }
        });
        Self { stop }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
