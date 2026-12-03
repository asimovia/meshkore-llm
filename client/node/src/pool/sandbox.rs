//! Confines an engine process (POOL68 phase 2).
//!
//! The engines parse input that comes from strangers: prompts, and on a
//! worker, tensors and RPC commands. If a bug in llama.cpp let that input
//! take over the process, the damage should stay inside it.
//!
//! - Windows: the engine runs in a Job Object that allows one process only
//!   (it cannot start a shell or any other program), dies with the job
//!   handle (so with the node, even when the node is killed hard), and
//!   cannot touch the clipboard, the desktop, global atoms, other
//!   processes' user handles or system settings.
//! - Elsewhere: nothing yet (macOS sandbox-exec is the next step).
//!
//! The engine is assigned right after it starts. It reads no outside input
//! before it has loaded and opened its port, so that gap is not reachable
//! from the network.

/// Keeps an engine confined while it is alive. Dropping it closes the job,
/// which kills the engine.
pub struct Jail {
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: a job handle is a kernel handle; it may be used and closed from
// any thread.
unsafe impl Send for Jail {}
unsafe impl Sync for Jail {}

impl Jail {
    /// Confine the process behind `process` (a handle with
    /// PROCESS_SET_QUOTA and PROCESS_TERMINATE, as `CreateProcess` returns).
    #[cfg(windows)]
    pub fn confine(process: std::os::windows::io::RawHandle) -> std::io::Result<Self> {
        use std::mem::{size_of, zeroed};
        use windows_sys::Win32::System::JobObjects::*;

        // SAFETY: plain Win32 calls on handles we own; the info structs are
        // plain data, zeroed and then filled.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let jail = Self { job };

            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const core::ffi::c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }

            let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | JOB_OBJECT_UILIMIT_GLOBALATOMS
                    | JOB_OBJECT_UILIMIT_HANDLES
                    | JOB_OBJECT_UILIMIT_READCLIPBOARD
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
            };
            if SetInformationJobObject(
                job,
                JobObjectBasicUIRestrictions,
                &ui as *const _ as *const core::ffi::c_void,
                size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }

            if AssignProcessToJobObject(job, process as _) == 0 {
                // `jail` closes the job on the way out.
                return Err(std::io::Error::last_os_error());
            }
            Ok(jail)
        }
    }

    /// Whether engines are confined on this platform.
    pub const SUPPORTED: bool = cfg!(windows);
}

#[cfg(windows)]
impl Drop for Jail {
    fn drop(&mut self) {
        // SAFETY: we own the handle and close it once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

/// Confine a freshly spawned engine. Failure is logged, not fatal: an
/// unconfined engine still serves, as it did before this existed.
pub fn confine_child(child: &tokio::process::Child, role: &str) -> Option<Jail> {
    #[cfg(windows)]
    {
        let handle = child.raw_handle()?;
        match Jail::confine(handle) {
            Ok(j) => {
                tracing::info!(role, "Engine confined (job object: one process, no UI access)");
                Some(j)
            }
            Err(e) => {
                tracing::warn!(role, error = %e, "Engine could not be confined; running without the job object");
                None
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (child, role);
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::process::Stdio;
    use tokio::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Run `cmd.exe /c <script>`, confined or not; returns the exit code
    /// and stdout.
    async fn run_confined(script: &str, confine: bool) -> (Option<i32>, String) {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.creation_flags(CREATE_NO_WINDOW);
        let child = cmd.spawn().unwrap();
        let jail = if confine { Some(Jail::confine(child.raw_handle().unwrap()).unwrap()) } else { None };
        let out = child.wait_with_output().await.unwrap();
        drop(jail);
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[tokio::test]
    async fn confined_engine_cannot_start_another_program() {
        // The script busy-waits with builtins only (so the job is in place
        // first), then tries to start a program.
        let script = "(for /l %i in (1,1,3000) do @cd .) & whoami";
        let (_, out) = run_confined(script, true).await;
        assert!(out.trim().is_empty(), "a confined process started a child: {out:?}");

        // Negative control: the same script, unconfined, does start it.
        let (_, out) = run_confined(script, false).await;
        assert!(!out.trim().is_empty(), "control: whoami should have printed the user");
    }

    #[tokio::test]
    async fn dropping_the_jail_kills_the_engine() {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "for /l %i in (1,1,2000000000) do @rem"]).stdin(Stdio::null());
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().unwrap();
        let jail = Jail::confine(child.raw_handle().unwrap()).unwrap();
        drop(jail);
        let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await;
        assert!(status.is_ok(), "the engine outlived its job");
    }
}
