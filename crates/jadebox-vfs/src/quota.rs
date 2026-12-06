//! Resource accounting, container-style.
//!
//! A [`Pool`] is a shared budget (e.g. sandbox memory, sandbox disk, inode
//! count). A [`Quota`] is what one drive is charged against: an optional pool
//! for bytes, an optional pool for inodes, a per-drive byte limit and a
//! maximum single-file size.

use crate::{VfsError, VfsResult};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// A shared budget. `limit == None` means unlimited (still tracked).
#[derive(Debug)]
pub struct Pool {
    pub name: String,
    pub limit: Option<u64>,
    used: AtomicU64,
    peak: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PoolStats {
    pub limit: Option<u64>,
    pub used: u64,
    pub peak: u64,
}

impl Pool {
    pub fn new(name: impl Into<String>, limit: Option<u64>) -> Arc<Self> {
        Arc::new(Pool { name: name.into(), limit, used: AtomicU64::new(0), peak: AtomicU64::new(0) })
    }

    /// Reserve `n` units or fail without changing anything.
    pub fn try_charge(&self, n: u64) -> Result<(), String> {
        if n == 0 {
            return Ok(());
        }
        let mut cur = self.used.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_add(n);
            if let Some(limit) = self.limit {
                if next > limit {
                    return Err(format!("{} limit {} reached", self.name, limit));
                }
            }
            match self.used.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => {
                    self.peak.fetch_max(next, Ordering::Relaxed);
                    return Ok(());
                }
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn release(&self, n: u64) {
        if n == 0 {
            return;
        }
        let mut cur = self.used.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(n);
            match self.used.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    pub fn stats(&self) -> PoolStats {
        PoolStats { limit: self.limit, used: self.used(), peak: self.peak.load(Ordering::Relaxed) }
    }
}

/// Limits applied to one drive.
#[derive(Debug, Clone, Default)]
pub struct Quota {
    /// Shared byte pool (sandbox memory for RAM drives, disk for persistent ones).
    pub bytes: Option<Arc<Pool>>,
    /// Shared inode pool (files + directories).
    pub inodes: Option<Arc<Pool>>,
    /// Limit for this drive alone.
    pub drive_limit: Option<u64>,
    /// Largest allowed single file.
    pub max_file_size: Option<u64>,
}

impl Quota {
    pub fn unlimited() -> Self {
        Quota::default()
    }

    /// Check and charge a growth of `delta` bytes, given the drive currently uses `drive_used`.
    pub(crate) fn charge_bytes(&self, path: &str, drive_used: u64, delta: u64) -> VfsResult<()> {
        if let Some(lim) = self.drive_limit {
            if drive_used.saturating_add(delta) > lim {
                return Err(VfsError::QuotaExceeded(path.into(), format!("drive size limit {} bytes", lim)));
            }
        }
        if let Some(pool) = &self.bytes {
            pool.try_charge(delta).map_err(|m| VfsError::QuotaExceeded(path.into(), m))?;
        }
        Ok(())
    }

    pub(crate) fn release_bytes(&self, n: u64) {
        if let Some(pool) = &self.bytes {
            pool.release(n)
        }
    }

    pub(crate) fn check_file_size(&self, path: &str, size: u64) -> VfsResult<()> {
        match self.max_file_size {
            Some(m) if size > m => Err(VfsError::QuotaExceeded(path.into(), format!("max file size {} bytes", m))),
            _ => Ok(()),
        }
    }

    pub(crate) fn charge_inode(&self, path: &str) -> VfsResult<()> {
        if let Some(pool) = &self.inodes {
            pool.try_charge(1).map_err(|m| VfsError::QuotaExceeded(path.into(), m))?;
        }
        Ok(())
    }

    pub(crate) fn release_inodes(&self, n: u64) {
        if let Some(pool) = &self.inodes {
            pool.release(n)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pool_limits() {
        let p = Pool::new("memory", Some(10));
        assert!(p.try_charge(6).is_ok());
        assert!(p.try_charge(5).is_err());
        assert_eq!(p.used(), 6);
        p.release(6);
        assert!(p.try_charge(10).is_ok());
        assert_eq!(p.stats().peak, 10);
    }
}
