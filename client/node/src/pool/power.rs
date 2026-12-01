//! Power source watch (POOL25).
//!
//! Serving a model drains a laptop battery fast, so with `pause_on_battery`
//! on (the default) the node stops lending while the machine runs on
//! battery or in a power-saving mode, and lends again once it is back on
//! mains power. Pausing is immediate; resuming waits until power has been
//! fine for [`RESUME_AFTER`], so a loose cable does not reload the model.
//!
//! Sources:
//! - macOS: IOKit's time-remaining estimate (unlimited means mains power)
//!   and `NSProcessInfo.isLowPowerModeEnabled`.
//! - Windows: `GetSystemPowerStatus` (AC line and battery saver).
//! - Linux: `/sys/class/power_supply` and `/sys/firmware/acpi/platform_profile`.
//!
//! A machine without a battery always reads as mains power.

use serde::Serialize;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::info;

const POLL_EVERY: Duration = Duration::from_secs(5);
pub const RESUME_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct PowerState {
    pub on_battery: bool,
    pub low_power: bool,
}

impl PowerState {
    /// Why lending would pause, as sent to the hub and shown to the owner.
    pub fn pause_reason(&self) -> Option<&'static str> {
        if self.on_battery {
            Some("on_battery")
        } else if self.low_power {
            Some("low_power")
        } else {
            None
        }
    }
}

/// Turns raw readings into the state the node acts on: a reason to pause
/// counts at once, a return to good power only after `resume_after`.
#[derive(Debug)]
pub struct Debounce {
    current: PowerState,
    good_since: Option<Instant>,
    resume_after: Duration,
}

impl Debounce {
    pub fn new(first: PowerState, resume_after: Duration) -> Self {
        Self { current: first, good_since: None, resume_after }
    }

    pub fn step(&mut self, raw: PowerState, now: Instant) -> PowerState {
        if raw.pause_reason().is_some() || self.current.pause_reason().is_none() {
            self.current = raw;
            self.good_since = None;
        } else {
            let since = *self.good_since.get_or_insert(now);
            if now.duration_since(since) >= self.resume_after {
                self.current = raw;
                self.good_since = None;
            }
        }
        self.current
    }
}

/// For tests: `HYVERK_FAKE_POWER_FILE` names a file holding `battery`,
/// `low_power` or `ac`. It is read on every poll and stands in for the real
/// source, so a test can flip the power of a running node.
fn fake() -> Option<PowerState> {
    let path = std::env::var_os("HYVERK_FAKE_POWER_FILE")?;
    match std::fs::read_to_string(path).ok()?.trim() {
        "battery" => Some(PowerState { on_battery: true, low_power: false }),
        "low_power" => Some(PowerState { on_battery: false, low_power: true }),
        "ac" => Some(PowerState::default()),
        _ => None,
    }
}

pub fn read() -> PowerState {
    fake().unwrap_or_else(platform::read)
}

/// Poll the power source into `tx` until `shutdown`.
pub async fn watch_power(tx: &watch::Sender<PowerState>, shutdown: CancellationToken) {
    let mut debounce = Debounce::new(*tx.borrow(), RESUME_AFTER);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(POLL_EVERY) => {}
        }
        let raw = tokio::task::spawn_blocking(read).await.unwrap_or_default();
        let next = debounce.step(raw, Instant::now());
        tx.send_if_modified(|cur| {
            if *cur == next {
                return false;
            }
            info!(on_battery = next.on_battery, low_power = next.low_power, "Power source changed");
            *cur = next;
            true
        });
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::PowerState;
    use std::ffi::{c_char, c_void};

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *const c_void;
        fn IOPSGetProvidingPowerSourceType(blob: *const c_void) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringGetCString(s: *const c_void, buf: *mut c_char, len: isize, encoding: u32) -> u8;
        fn CFRelease(cf: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100;

    /// The source the Mac draws from, as `pmset -g batt` names it: "AC
    /// Power", "Battery Power" or "UPS Power". POOL58: the time-remaining
    /// estimate read before this was "unknown" (-1) for a while after the
    /// cable went in, which counted as battery and kept lending paused.
    fn providing() -> Option<String> {
        // SAFETY: the blob is owned here and released once; the type string
        // is borrowed from it (Get rule) and copied out before the release.
        unsafe {
            let blob = IOPSCopyPowerSourcesInfo();
            if blob.is_null() {
                return None;
            }
            let t = IOPSGetProvidingPowerSourceType(blob);
            let mut buf = [0 as c_char; 64];
            let ok = !t.is_null() && CFStringGetCString(t, buf.as_mut_ptr(), buf.len() as isize, UTF8) != 0;
            let out = ok.then(|| std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
            CFRelease(blob);
            out
        }
    }

    /// Only "Battery Power" is battery; a Mac without a battery, or one the
    /// system cannot read, counts as mains power.
    pub(super) fn is_battery(source: Option<&str>) -> bool {
        source == Some("Battery Power")
    }

    #[link(name = "Foundation", kind = "framework")]
    extern "C" {}

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    fn low_power_mode() -> bool {
        // SAFETY: `processInfo` returns the shared NSProcessInfo singleton and
        // `isLowPowerModeEnabled` a BOOL; both take no arguments, so calling
        // objc_msgSend through these exact signatures is sound.
        unsafe {
            let class = objc_getClass(c"NSProcessInfo".as_ptr());
            if class.is_null() {
                return false;
            }
            let send_obj: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let info = send_obj(class, sel_registerName(c"processInfo".as_ptr()));
            if info.is_null() {
                return false;
            }
            let sel = sel_registerName(c"isLowPowerModeEnabled".as_ptr());
            let send_bool: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8 =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            send_bool(info, sel) != 0
        }
    }

    pub fn read() -> PowerState {
        PowerState { on_battery: is_battery(providing().as_deref()), low_power: low_power_mode() }
    }
}

#[cfg(windows)]
mod platform {
    use super::PowerState;
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    pub fn read() -> PowerState {
        // SAFETY: GetSystemPowerStatus fills the struct we pass.
        let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        if unsafe { GetSystemPowerStatus(&mut s) } == 0 {
            return PowerState::default();
        }
        // ACLineStatus: 0 offline, 1 online, 255 unknown.
        // SystemStatusFlag: 1 while battery saver is on.
        PowerState { on_battery: s.ACLineStatus == 0, low_power: s.SystemStatusFlag == 1 }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::PowerState;
    use std::path::Path;

    fn read_trim(p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
    }

    pub fn read() -> PowerState {
        let mut on_battery = false;
        if let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") {
            for e in dir.flatten() {
                let p = e.path();
                if read_trim(&p.join("type")).as_deref() == Some("Battery")
                    && read_trim(&p.join("status")).as_deref() == Some("Discharging")
                {
                    on_battery = true;
                }
            }
        }
        let low_power = read_trim(Path::new("/sys/firmware/acpi/platform_profile")).as_deref() == Some("low-power");
        PowerState { on_battery, low_power }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    pub fn read() -> super::PowerState {
        super::PowerState::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AC: PowerState = PowerState { on_battery: false, low_power: false };
    const BATT: PowerState = PowerState { on_battery: true, low_power: false };

    /// POOL58: only the battery source is battery; this Mac reads as it is.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reads_the_providing_source() {
        assert!(platform::is_battery(Some("Battery Power")));
        assert!(!platform::is_battery(Some("AC Power")), "negative control");
        assert!(!platform::is_battery(Some("UPS Power")));
        assert!(!platform::is_battery(None), "no battery or no answer: mains");
        let pmset = std::process::Command::new("pmset").args(["-g", "batt"]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        if let Ok(out) = pmset {
            assert_eq!(platform::read().on_battery, out.contains("'Battery Power'"), "agrees with pmset: {out}");
        }
    }
    const LOW: PowerState = PowerState { on_battery: false, low_power: true };

    #[test]
    fn reasons() {
        assert_eq!(AC.pause_reason(), None);
        assert_eq!(BATT.pause_reason(), Some("on_battery"));
        assert_eq!(LOW.pause_reason(), Some("low_power"));
        let both = PowerState { on_battery: true, low_power: true };
        assert_eq!(both.pause_reason(), Some("on_battery"));
    }

    #[test]
    fn pauses_at_once_resumes_after_a_while() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut d = Debounce::new(AC, s(30));
        assert_eq!(d.step(AC, t0), AC);
        assert_eq!(d.step(BATT, t0 + s(1)), BATT, "unplugging pauses at once");
        assert_eq!(d.step(AC, t0 + s(2)), BATT, "plugged in, still waiting");
        assert_eq!(d.step(BATT, t0 + s(10)), BATT, "unplugged again");
        assert_eq!(d.step(AC, t0 + s(11)), BATT, "the wait starts over");
        assert_eq!(d.step(AC, t0 + s(40)), BATT);
        assert_eq!(d.step(AC, t0 + s(41)), AC, "30 s of mains power resumes");
        assert_eq!(d.step(LOW, t0 + s(42)), LOW, "Low Power Mode pauses too");
        assert_eq!(d.step(BATT, t0 + s(43)), BATT, "one reason to another, still paused");
    }

    #[test]
    fn reading_the_real_source_does_not_crash() {
        let p = platform::read();
        eprintln!("power now: {p:?}");
    }
}
