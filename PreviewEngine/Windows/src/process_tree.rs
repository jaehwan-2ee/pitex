//! Keep each compiler invocation and all of its children owned by the helper.
use std::io;
use std::process::{Child, Command};

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    },
};

#[cfg(any(windows, test))]
fn resume_count(previous: u32, os_error: impl FnOnce() -> io::Error) -> io::Result<u32> {
    if previous == u32::MAX {
        Err(os_error())
    } else {
        Ok(previous)
    }
}

/// Accounts for `ResumeThread` results across every thread of a
/// `CREATE_SUSPENDED` child. Succeeds only if at least one thread was actually
/// suspended (prior suspend count `> 0`) so an injected non-suspended thread
/// cannot leave the primary thread suspended forever.
#[cfg(any(windows, test))]
#[derive(Default)]
struct ResumeOutcome {
    resumed_suspended: bool,
    error: Option<io::Error>,
}

#[cfg(any(windows, test))]
impl ResumeOutcome {
    fn record(&mut self, attempt: io::Result<u32>) {
        match attempt {
            Ok(previous) if previous > 0 => self.resumed_suspended = true,
            Ok(_) => {}
            Err(err) => {
                if self.error.is_none() {
                    self.error = Some(err);
                }
            }
        }
    }

    fn finish(self) -> io::Result<()> {
        if self.resumed_suspended {
            Ok(())
        } else {
            Err(self.error.unwrap_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "Suspended compiler thread not found",
                )
            }))
        }
    }
}

#[cfg(windows)]
fn resume(child: &Child) -> io::Result<()> {
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            },
            Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
        },
    };
    // std::process retains only the process handle. Enumerating every thread
    // of the child lets us use its native Unicode/environment/stdio setup while
    // still assigning the process to its job BEFORE it executes any code, even
    // if an injected non-suspended thread appears first in the snapshot.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry = THREADENTRY32::default();
    entry.dwSize = std::mem::size_of_val(&entry) as u32;
    let mut found = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    let mut outcome = ResumeOutcome::default();
    while found {
        if entry.th32OwnerProcessID == child.id() {
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            let attempt = if thread.is_null() {
                Err(io::Error::last_os_error())
            } else {
                let previous = unsafe { ResumeThread(thread) };
                let result = resume_count(previous, io::Error::last_os_error);
                unsafe { CloseHandle(thread) };
                result
            };
            outcome.record(attempt);
        }
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        found = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    outcome.finish()
}

pub struct ProcessTree {
    pub child: Child,
    #[cfg(windows)]
    job: HANDLE,
}

impl ProcessTree {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use std::os::windows::process::CommandExt;
            // A job owns compiler descendants (xdvipdfmx, package manager, etc.), and
            // its non-inherited handle closes even if the helper crashes.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&limits) as u32,
                )
            } == 0
            {
                let error = io::Error::last_os_error();
                unsafe { CloseHandle(job) };
                return Err(error);
            }
            command.creation_flags(0x0800_0004); // CREATE_NO_WINDOW | CREATE_SUSPENDED
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    unsafe { CloseHandle(job) };
                    return Err(error);
                }
            };
            let assigned = unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) } != 0;
            let resumed = if assigned {
                resume(&child)
            } else {
                Err(io::Error::last_os_error())
            };
            if let Err(error) = resumed {
                let _ = child.kill();
                let _ = child.wait();
                unsafe { CloseHandle(job) };
                return Err(error);
            }
            Ok(Self { child, job })
        }
        #[cfg(not(windows))]
        {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                command.process_group(0);
            }
            Ok(Self {
                child: command.spawn()?,
            })
        }
    }

    pub fn stop(&mut self) {
        #[cfg(windows)]
        if !self.job.is_null() {
            unsafe { TerminateJobObject(self.job, 1) };
        }
        #[cfg(unix)]
        {
            // Used by the portable backend's Linux regression tests too.
            unsafe extern "C" {
                fn kill(pid: i32, signal: i32) -> i32;
            }
            unsafe { kill(-(self.child.id() as i32), 9) };
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        #[cfg(windows)]
        if !self.job.is_null() {
            // TerminateJobObject schedules termination asynchronously. Wait
            // for descendants too before the next generation changes source
            // or output files (a closing xdvipdfmx may still hold them open).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
                let read = unsafe {
                    QueryInformationJobObject(
                        self.job,
                        JobObjectBasicAccountingInformation,
                        (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                        std::mem::size_of_val(&accounting) as u32,
                        std::ptr::null_mut(),
                    )
                } != 0;
                if !read || accounting.ActiveProcesses == 0 || std::time::Instant::now() >= deadline
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.stop();
        #[cfg(windows)]
        if !self.job.is_null() {
            unsafe { CloseHandle(self.job) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_requires_at_least_one_suspended_thread() {
        let empty = ResumeOutcome::default();
        assert_eq!(empty.finish().unwrap_err().kind(), io::ErrorKind::NotFound);

        let mut only_running = ResumeOutcome::default();
        only_running.record(resume_count(0, || io::Error::other("unused")));
        assert_eq!(
            only_running.finish().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        let mut injected_then_primary = ResumeOutcome::default();
        injected_then_primary.record(resume_count(0, || io::Error::other("unused")));
        injected_then_primary.record(resume_count(1, || io::Error::other("unused")));
        assert!(injected_then_primary.finish().is_ok());

        let mut error_then_primary = ResumeOutcome::default();
        error_then_primary.record(resume_count(u32::MAX, || {
            io::Error::new(io::ErrorKind::PermissionDenied, "denied")
        }));
        error_then_primary.record(resume_count(1, || io::Error::other("unused")));
        assert!(error_then_primary.finish().is_ok());

        let mut running_then_error = ResumeOutcome::default();
        running_then_error.record(resume_count(0, || io::Error::other("unused")));
        running_then_error.record(resume_count(u32::MAX, || {
            io::Error::new(io::ErrorKind::PermissionDenied, "denied")
        }));
        assert_eq!(
            running_then_error.finish().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
