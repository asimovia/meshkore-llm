//! Host memory watch (POOL31): the node never saturates the machine it
//! lives on.
//!
//! When the host stays under memory pressure for [`PAUSE_AFTER`], the node
//! stops lending: its engine stops, its share is freed, and the hub replans
//! the copy on the other machines. It lends again only after the host has
//! been fine for [`RESUME_AFTER`], so reloading the model does not bring
//! the pressure straight back.
//!
//! Pressure:
//! - macOS: the kernel's pressure level only
//!   (`kern.memorystatus_vm_pressure_level` at critical). macOS keeps little
//!   memory free on purpose and counts the rest as inactive or purgeable, so
//!   "available" falls near 2 GB on a healthy machine (a false pause on the
//!   developer's Mac, 2026-11-25).
//! - Elsewhere: available memory under the larger of [`MIN_AVAILABLE`] and
//!   5 % of RAM.

use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const POLL_EVERY: Duration = Duration::from_secs(5);
pub const PAUSE_AFTER: Duration = Duration::from_secs(30);
pub const RESUME_AFTER: Duration = Duration::from_secs(10 * 60);
pub const MIN_AVAILABLE: u64 = 2 * 1024 * 1024 * 1024;

/// One reading of the host.
pub fn under_pressure_now() -> bool {
    if let Some(p) = fake() {
        return p;
    }
    platform::under_pressure()
}

/// Available memory under the larger of [`MIN_AVAILABLE`] and 5 % of RAM.
#[allow(dead_code)]
fn available_is_low() -> bool {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let floor = MIN_AVAILABLE.max(sys.total_memory() / 20);
    sys.available_memory() < floor
}

/// For tests: `HYVERK_FAKE_MEMORY_FILE` holds `pressure` or `ok`.
fn fake() -> Option<bool> {
    let path = std::env::var_os("HYVERK_FAKE_MEMORY_FILE")?;
    match std::fs::read_to_string(path).ok()?.trim() {
        "pressure" => Some(true),
        "ok" => Some(false),
        _ => None,
    }
}

/// Raw readings into the state the node acts on: pressure counts once it
/// lasted [`PAUSE_AFTER`], relief once it lasted [`RESUME_AFTER`].
#[derive(Debug)]
pub struct Hysteresis {
    pub state: bool,
    since: Option<Instant>,
    pause_after: Duration,
    resume_after: Duration,
}

impl Hysteresis {
    pub fn new(pause_after: Duration, resume_after: Duration) -> Self {
        Self { state: false, since: None, pause_after, resume_after }
    }

    pub fn step(&mut self, raw: bool, now: Instant) -> bool {
        if raw == self.state {
            self.since = None;
            return self.state;
        }
        let since = *self.since.get_or_insert(now);
        let wait = if raw { self.pause_after } else { self.resume_after };
        if now.duration_since(since) >= wait {
            self.state = raw;
            self.since = None;
        }
        self.state
    }
}

/// Poll the host into `tx` (true = under pressure) until `shutdown`.
pub async fn watch_memory(tx: &watch::Sender<bool>, shutdown: CancellationToken) {
    let mut h = Hysteresis::new(PAUSE_AFTER, RESUME_AFTER);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(POLL_EVERY) => {}
        }
        let raw = tokio::task::spawn_blocking(under_pressure_now).await.unwrap_or(false);
        let next = h.step(raw, Instant::now());
        tx.send_if_modified(|cur| {
            if *cur == next {
                return false;
            }
            if next {
                warn!("Host under memory pressure for {}s: lending pauses to protect it", PAUSE_AFTER.as_secs());
            } else {
                info!("Host memory fine for {} min: lending resumes", RESUME_AFTER.as_secs() / 60);
            }
            *cur = next;
            true
        });
    }
}

#[cfg(target_os = "macos")]
mod platform {
    /// `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning, 4 critical.
    pub fn under_pressure() -> bool {
        let mut level: i32 = 0;
        let mut size = std::mem::size_of::<i32>();
        // SAFETY: a read-only sysctl into a correctly sized i32.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&mut level as *mut i32).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        rc == 0 && level >= 4
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub fn under_pressure() -> bool {
        super::available_is_low()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_must_last_before_pausing_and_relief_longer_before_resuming() {
        let t0 = Instant::now();
        let s = |x: u64| t0 + Duration::from_secs(x);
        let mut h = Hysteresis::new(Duration::from_secs(30), Duration::from_secs(600));
        // A spike shorter than 30 s never pauses (negative control).
        assert!(!h.step(true, s(0)));
        assert!(!h.step(true, s(20)));
        assert!(!h.step(false, s(25)));
        assert!(!h.step(true, s(40)));
        // Sustained pressure pauses.
        assert!(h.step(true, s(70)));
        // Relief for less than 10 min keeps the pause; a new spike restarts the count.
        assert!(h.step(false, s(100)));
        assert!(h.step(false, s(600)));
        assert!(h.step(true, s(650)));
        assert!(h.step(false, s(660)));
        assert!(h.step(false, s(1200)), "only 540 s of relief since the last spike");
        assert!(!h.step(false, s(1260)), "10 min of relief resumes");
    }

    #[test]
    fn a_healthy_host_reads_as_no_pressure() {
        // The developer's Mac with ~2.6 GB "free" and pressure level 1 read
        // as pressure in 0.1.14; on a normal test host this must be false.
        assert!(!under_pressure_now());
    }
}
