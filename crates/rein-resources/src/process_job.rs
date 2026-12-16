//! Windows job objects: a child and everything it starts, ended together.
//!
//! On Windows a process tree has no group to signal. `taskkill /T` walks the
//! parent links at the moment it runs, so once the leader is gone its
//! children are orphans it cannot find: an installer's `npm` and `node`, or a
//! CLI's helper, kept running after a cancel. A job object holds every
//! process started inside it, however deep, and ends them all at once.
//!
//! [`spawn_in_job`] starts the child suspended, puts it in a new job and only
//! then lets it run, so nothing it starts can escape the job. The daemon's
//! git runner (`process_tree`, ADR-099) and the harness probes, installers
//! and sign-ins (ADR-116) share it.
//!
//! On other platforms this module is empty: a process group does the same.

#[cfg(windows)]
pub(crate) use imp::resume;
#[cfg(windows)]
pub use imp::{Job, spawn_in_job};

#[cfg(windows)]
mod imp {
    use std::io;
    use std::os::windows::io::RawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };

    /// A job object that holds one child and everything it starts.
    ///
    /// With `kill_on_close`, closing the last handle (dropping this value, or
    /// the daemon exiting for any reason) ends every process still in it.
    pub struct Job(pub(crate) HANDLE);

    // SAFETY: a job handle is a kernel handle, usable from any thread.
    unsafe impl Send for Job {}
    // SAFETY: as above; TerminateJobObject is thread-safe.
    unsafe impl Sync for Job {}

    impl Job {
        /// A new, empty job; `None` when Windows would not make one.
        pub fn new(kill_on_close: bool) -> Option<Self> {
            // SAFETY: plain Win32 calls; the handle is owned by the result.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let job = Self(handle);
                if kill_on_close && !job.set_kill_on_close(true) {
                    return None;
                }
                Some(job)
            }
        }

        fn set_kill_on_close(&self, on: bool) -> bool {
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            if on {
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            // SAFETY: a valid job handle and a correctly sized, initialised
            // limit structure.
            unsafe {
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) != 0
            }
        }

        pub(crate) fn assign(&self, process: RawHandle) -> bool {
            // SAFETY: a valid job handle and a live process handle.
            unsafe { AssignProcessToJobObject(self.0, process as HANDLE) != 0 }
        }

        /// Ends every process in the job now.
        pub fn terminate(&self) {
            // SAFETY: a valid job handle this value owns.
            unsafe { TerminateJobObject(self.0, 1) };
        }

        /// Closes the job without ending what is still in it: a child that
        /// finished normally may have left a helper running on purpose.
        pub fn release(self) {
            self.set_kill_on_close(false);
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closed once, here. With kill-on-close set, this ends
            // whatever the job still holds.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// How many times a resume that found no thread is tried.
    const RESUME_ATTEMPTS: u32 = 3;

    /// Spawns a child inside a new [`Job`].
    ///
    /// `spawn` starts the child with the creation flags it is given (always
    /// `flags`, plus `CREATE_SUSPENDED` on the first try); `handle` gives a
    /// spawned child's process handle and id; `abandon` kills and reaps one.
    ///
    /// Standard Rust cannot create a process straight into a job
    /// (`PROC_THREAD_ATTRIBUTE_JOB_LIST` needs `raw_attribute`, which is not
    /// stable), hence the suspended start. The job is `None` when it could
    /// not be made or joined: the child then runs alone, and the caller
    /// falls back to killing it by id. A child that cannot be resumed never
    /// ran; it is abandoned and spawned again without a job, so the call
    /// still works.
    pub fn spawn_in_job<C>(
        kill_on_close: bool,
        flags: u32,
        spawn: &mut dyn FnMut(u32) -> io::Result<C>,
        handle: &dyn Fn(&C) -> Option<(RawHandle, u32)>,
        abandon: &mut dyn FnMut(&mut C),
    ) -> io::Result<(C, Option<Job>)> {
        let mut child = spawn(flags | CREATE_SUSPENDED)?;
        let Some((process, pid)) = handle(&child) else {
            abandon(&mut child);
            return Ok((spawn(flags)?, None));
        };
        let joined = Job::new(kill_on_close).filter(|job| job.assign(process));
        let mut resumed = resume(pid);
        for attempt in 1..RESUME_ATTEMPTS {
            if resumed.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10 * u64::from(attempt)));
            resumed = resume(pid);
        }
        if let Err(error) = resumed {
            tracing::warn!(%error, "could not start a child in its own job; running it without one");
            if let Some(job) = &joined {
                job.terminate();
            }
            abandon(&mut child);
            return Ok((spawn(flags)?, None));
        }
        Ok((child, joined))
    }

    /// Resumes the one thread of a process created suspended.
    ///
    /// Standard Rust does not hand out a child's main thread handle yet, so
    /// the thread is found by its owner in a snapshot. A process created
    /// suspended has exactly that one thread until it runs.
    pub(crate) fn resume(pid: u32) -> io::Result<()> {
        // SAFETY: a thread snapshot read into a zeroed, sized entry; every
        // handle opened here is closed here.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut resumed = 0;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        if ResumeThread(thread) != u32::MAX {
                            resumed += 1;
                        }
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            if resumed == 0 {
                return Err(io::Error::other("could not resume the new process"));
            }
            Ok(())
        }
    }
}
