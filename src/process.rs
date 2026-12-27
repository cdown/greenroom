use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::path::Path;
use windows::core::Result;

use crate::{Desktop, Window, sys};

/// A Windows command line and environment for [`Desktop::spawn`]. Requires the `process` feature.
///
/// All strings are passed to Windows as UTF-16. Embedded NULs are rejected.
#[derive(Clone, Copy)]
pub struct Command<'a> {
    /// Path to the executable, including the extension.
    ///
    /// Windows resolves relative paths in the parent's current directory. It doesn't search
    /// `PATH` or [`working_directory`](Self::working_directory).
    pub executable: &'a Path,
    /// Complete command line, including the program name and any quoting.
    /// Windows allows up to 32,767 UTF-16 code units including the NUL we append.
    pub command_line: &'a OsStr,
    /// Full path to the child's initial working directory.
    pub working_directory: &'a Path,
    /// Name and value pairs, as returned by [`std::env::vars_os`].
    ///
    /// `None` inherits the parent's environment. `Some` replaces it entirely, so
    /// `Some(&[])` passes an empty environment block. Names are case-insensitive.
    /// If a name occurs more than once the last value wins.
    ///
    /// Names must be nonempty. An `=` is only allowed at the start of a name, eg. `=C:`.
    pub environment: Option<&'a [(OsString, OsString)]>,
}

impl fmt::Debug for Command<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Arguments and environment variables can contain credentials.
        f.debug_struct("Command")
            .field("executable", &self.executable)
            .field("working_directory", &self.working_directory)
            .finish_non_exhaustive()
    }
}

/// A process started by [`Desktop::spawn`]. Requires the `process` feature.
///
/// Use [`AsHandle::as_handle`] to borrow the process handle for waiting or querying the exit
/// status. Dropping `Child` releases the parent's handles and leaves the process running.
#[derive(Debug)]
pub struct Child {
    pub(crate) id: u32,
    pub(crate) handle: OwnedHandle,
    pub(crate) desktop: Desktop,
}

impl Child {
    /// Process ID assigned at startup.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }

    /// List this process's top-level windows on its launch desktop, including hidden windows.
    /// The list can be empty, eg. during startup.
    ///
    /// # Errors
    /// Returns an error if Windows can't enumerate the desktop.
    pub fn windows(&self) -> Result<Vec<Window>> {
        self.desktop.windows_for_process(self.id)
    }
}

impl AsHandle for Child {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }
}

impl Desktop {
    /// Start a child on this desktop. Requires the `process` feature.
    ///
    /// This doesn't wait for the child to finish initialising. The child inherits a desktop
    /// handle so it can finish starting even if the parent exits. No other handles are in the
    /// inheritance list.
    ///
    /// If another thread launches a process outside greenroom while this call runs, restrict
    /// its handle inheritance too. Otherwise it can inherit the temporary desktop handle.
    ///
    /// ```no_run
    /// fn main() -> greenroom::Result<()> {
    ///     let desktop = greenroom::Desktop::create("preview")?;
    ///     let child = desktop.spawn(&greenroom::Command {
    ///         executable: r"C:\Tools\viewer.exe".as_ref(),
    ///         command_line: r#"viewer.exe "first page.png""#.as_ref(),
    ///         working_directory: r"C:\Tools".as_ref(),
    ///         environment: None,
    ///     })?;
    ///     println!("started process {}", child.id());
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    /// Returns an error for invalid strings or if Windows can't open the desktop for
    /// inheritance, prepare the handle list or create the process.
    pub fn spawn(&self, command: &Command<'_>) -> Result<Child> {
        sys::process::spawn(self, command)
    }
}
