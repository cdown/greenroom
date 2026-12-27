#![doc = include_str!("../README.md")]

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::sync::{Arc, OnceLock};
use windows::Win32::Foundation::{HWND, RECT};

#[doc(no_inline)]
pub use windows::core::{Error, Result};

mod sys;

#[cfg(feature = "process")]
mod process;
#[cfg(feature = "process")]
pub use process::{Child, Command};

/// An open desktop on the current window station.
///
/// Clones share one handle, including across threads. The last clone closes the handle.
#[derive(Clone)]
pub struct Desktop {
    inner: Arc<sys::DesktopHandle>,
}

impl fmt::Debug for Desktop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Desktop")
            .field("handle", &*self.inner.handle)
            .finish()
    }
}

impl Desktop {
    /// Create a desktop or open an existing desktop with the same name.
    ///
    /// Names are case-insensitive and local to the process's window station. A desktop name
    /// must be nonempty and can't contain backslashes or NULs. This leaves the input desktop
    /// unchanged. To attach a UI test worker, see [`TestDesktop`].
    ///
    /// # Errors
    /// Returns an error for an invalid name or if Windows denies creation.
    pub fn create(name: impl AsRef<OsStr>) -> Result<Self> {
        sys::desktop(name.as_ref(), sys::DesktopMode::Create)
    }

    /// Open an existing desktop by name, eg. to find a window from a previous launch.
    /// See [`Desktop::create`] for the naming rules.
    ///
    /// # Errors
    /// Returns an error if the desktop doesn't exist or isn't accessible.
    pub fn open(name: impl AsRef<OsStr>) -> Result<Self> {
        sys::desktop(name.as_ref(), sys::DesktopMode::Open)
    }

    /// Open the calling thread's desktop. The returned handle stays valid if the thread exits
    /// or switches to a different desktop.
    ///
    /// # Errors
    /// Returns an error if Windows can't identify or open the desktop.
    pub fn current() -> Result<Self> {
        Self::open(sys::current_name()?)
    }

    /// List a process's top-level windows on this desktop, including hidden windows.
    ///
    /// An empty list can mean the process has exited or hasn't created any windows yet.
    ///
    /// # Errors
    /// Returns an error if Windows can't enumerate the desktop.
    pub fn windows_for_process(&self, process_id: u32) -> Result<Vec<Window>> {
        sys::windows(*self.inner.handle, process_id)
    }
}

/// A desktop shared by this process's UI test workers.
#[derive(Debug)]
pub struct TestDesktop {
    desktop: Desktop,
}

impl TestDesktop {
    /// Get the process's test desktop, creating it on the first call.
    ///
    /// Each worker must call [`attach_current_thread`](Self::attach_current_thread) separately.
    ///
    /// # Errors
    /// Returns the original creation error if initialisation failed.
    pub fn shared() -> Result<&'static Self> {
        // A worker may still be attached after its test finishes. Keep the handle until exit.
        static SHARED: OnceLock<Result<TestDesktop>> = OnceLock::new();
        SHARED
            .get_or_init(|| {
                let name = format!("greenroom-{}", std::process::id());
                Ok(Self {
                    desktop: sys::desktop(name.as_ref(), sys::DesktopMode::Test)?,
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Attach the calling thread to the shared test desktop.
    ///
    /// Call this before creating windows or installing hooks. The thread stays attached after
    /// the test returns. A reused worker can call this again.
    ///
    /// # Errors
    /// Windows can reject a switch if the thread already owns windows or hooks.
    pub fn attach_current_thread(&self) -> Result<()> {
        sys::attach(self)
    }
}

/// Whether the calling thread's desktop is currently receiving user input.
///
/// The input desktop can change, eg. when the user locks the screen.
///
/// # Errors
/// Returns an error if Windows can't identify or query the calling thread's desktop.
pub fn is_on_input_desktop() -> Result<bool> {
    sys::is_on_input_desktop()
}

/// A window observed during enumeration.
///
/// This doesn't keep the window alive. We check the process ID again before using the
/// window, but Windows can reuse a handle, even in the same process.
///
/// To work on another thread, send it the [`Desktop`] and process ID and enumerate there.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    handle: HWND,
    process_id: u32,
}

impl Window {
    /// Process ID observed during enumeration.
    #[must_use]
    pub const fn process_id(self) -> u32 {
        self.process_id
    }

    /// Whether the window and its ancestors have the `WS_VISIBLE` style.
    ///
    /// This can be true on a private desktop or when another window covers this one.
    /// Returns false if the window has gone away or changed process.
    #[must_use]
    pub fn is_visible(self) -> bool {
        sys::is_visible(self)
    }

    /// Read the registered class name, eg. `Button`, preserving the Windows string.
    ///
    /// # Errors
    /// Returns an error if the window disappeared or Windows can't read its class.
    pub fn class_name(self) -> Result<OsString> {
        sys::class_name(self)
    }

    /// Post `WM_CLOSE` without waiting for the window to close. The application can ignore it.
    ///
    /// # Errors
    /// Returns an error if the window changed owner or posting failed.
    pub fn request_close(self) -> Result<()> {
        sys::close(self)
    }

    /// Read the outer window rectangle in screen coordinates, including invisible resize
    /// borders. Windows may scale these coordinates for the calling thread.
    ///
    /// # Errors
    /// Returns an error if the window is no longer available.
    pub fn bounds(self) -> Result<RECT> {
        sys::bounds(self)
    }

    /// List the immediate children in window enumeration order. This excludes grandchildren.
    ///
    /// # Errors
    /// Returns an error if the parent is no longer available.
    pub fn children(self) -> Result<Vec<Self>> {
        sys::children(self)
    }

    /// Ask the window to paint into a bitmap and return its pixels. Requires the `capture` feature.
    ///
    /// `PrintWindow` can dispatch window procedures and block indefinitely. Wait for the
    /// application to finish painting before capturing. A successful call can still return a
    /// blank or incomplete image if the application doesn't handle the request.
    ///
    /// ```no_run
    /// fn capture_visible(desktop: &greenroom::Desktop, pid: u32) -> greenroom::Result<()> {
    ///     for window in desktop.windows_for_process(pid)? {
    ///         if window.is_visible() {
    ///             let image = window.capture()?;
    ///             let (width, height) = image.dimensions();
    ///             println!("{width}x{height} at {} DPI", image.dpi);
    ///         }
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    /// Returns an error for an invalid window, invalid dimensions or a failed capture.
    #[cfg(feature = "capture")]
    pub fn capture(self) -> Result<Capture> {
        sys::capture::capture(self)
    }
}

/// A top-down image returned by [`Window::capture`]. Requires the `capture` feature.
///
/// We crop invisible resize borders when the caller is per-monitor DPI aware and Windows
/// supplies a visible frame inside the window rectangle. Otherwise the image includes the
/// entire window rectangle.
#[cfg(feature = "capture")]
pub struct Capture {
    /// Screen coordinates covered by the image, in the caller's DPI context.
    pub bounds: RECT,
    /// DPI reported for the target window. A DPI-unaware window reports 96.
    pub dpi: u32,
    /// Tightly packed RGBA bytes, starting at the top left. Alpha is always 255.
    pub rgba: Vec<u8>,
}

#[cfg(feature = "capture")]
impl Capture {
    /// Width and height of the returned image in pixels, after cropping.
    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        (
            self.bounds.right.abs_diff(self.bounds.left),
            self.bounds.bottom.abs_diff(self.bounds.top),
        )
    }
}

#[cfg(feature = "capture")]
impl fmt::Debug for Capture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Capture")
            .field("bounds", &self.bounds)
            .field("dpi", &self.dpi)
            .finish_non_exhaustive()
    }
}
