//! Stops a command together with everything it started.

use tokio::process::Child;

/// A running command and its descendants. Dropping it, as happens when the
/// user cancels, stops them all.
pub struct Tree(Option<Group>);

impl Tree {
    pub fn new(child: &Child) -> Self {
        Tree(group(child))
    }

    pub fn kill(&mut self) {
        if let Some(group) = self.0.take() {
            stop(group);
        }
    }

    /// The command has ended. What it left running on purpose stays.
    pub fn release(&mut self) {
        self.0 = None;
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The process group, which the command was started as leader of.
#[cfg(unix)]
type Group = u32;

#[cfg(unix)]
fn group(child: &Child) -> Option<Group> {
    child.id()
}

#[cfg(unix)]
fn stop(group: Group) {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", "--", &format!("-{group}")])
        .stderr(std::process::Stdio::null())
        .status();
}

/// A job object. Following parent processes instead would miss programs
/// started by Git Bash, whose direct parents are gone right away.
#[cfg(windows)]
type Group = std::os::windows::io::OwnedHandle;

#[cfg(windows)]
fn group(child: &Child) -> Option<Group> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

    let process = child.raw_handle()?;
    // SAFETY: the pointers may be null, `process` is open as long as `child`
    // lives, and the new handle has no other owner.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let job = Group::from_raw_handle(job);
        (AssignProcessToJobObject(job.as_raw_handle(), process) != 0).then_some(job)
    }
}

#[cfg(windows)]
fn stop(group: Group) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;

    // SAFETY: the handle is open until the end of this function.
    unsafe {
        TerminateJobObject(group.as_raw_handle(), 1);
    }
}
