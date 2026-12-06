use std::sync::atomic::{AtomicU64, Ordering};

/// Time source. Injected so that browsers (where `SystemTime` panics) and
/// reproducible builds (fixed timestamps) work.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// Wall clock. On `wasm32-unknown-unknown` this returns 0; inject a JS clock there.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        {
            0
        }
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        }
    }
}

/// A clock that always returns the same instant (settable), for deterministic snapshots.
#[derive(Debug, Default)]
pub struct FixedClock(pub AtomicU64);

impl FixedClock {
    pub fn new(ms: u64) -> Self {
        FixedClock(AtomicU64::new(ms))
    }
    pub fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::Relaxed)
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A clock backed by a closure (e.g. `Date.now()` in JS bindings).
pub struct FnClock<F: Fn() -> u64 + Send + Sync>(pub F);

impl<F: Fn() -> u64 + Send + Sync> Clock for FnClock<F> {
    fn now_ms(&self) -> u64 {
        (self.0)()
    }
}
