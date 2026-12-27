#![expect(
    unsafe_code,
    reason = "Windows desktop handles and synchronous window enumeration"
)]

use crate::{Desktop, TestDesktop, Window};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, ERROR_SUCCESS, HANDLE, HWND, LPARAM, RECT, SetLastError,
    WPARAM,
};
use windows::Win32::System::StationsAndDesktops::{
    CreateDesktopW, DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEMENU, DESKTOP_CREATEWINDOW,
    DESKTOP_HOOKCONTROL, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, EnumDesktopWindows,
    GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenDesktopW, SetThreadDesktop, UOI_IO,
    UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GA_PARENT, GetAncestor, GetClassNameW, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, Error, Owned, PCWSTR, Result};

#[cfg(feature = "capture")]
pub(super) mod capture;
#[cfg(feature = "process")]
pub(super) mod process;

pub(super) struct DesktopHandle {
    pub(super) handle: Owned<HDESK>,
    #[cfg(feature = "process")]
    name: Vec<u16>,
}

// SAFETY: A desktop handle belongs to the process. CloseDesktop can run on any thread.
// Only the process-lifetime TestDesktop handle is ever assigned to a thread.
unsafe impl Send for DesktopHandle {}
// SAFETY: The handle and name are immutable. Windows allows concurrent enumeration
// and the last Arc is dropped only after all users have finished.
unsafe impl Sync for DesktopHandle {}

fn wide(value: &OsStr, field: &str) -> Result<Vec<u16>> {
    let mut result: Vec<_> = value.encode_wide().collect();
    if result.contains(&0) {
        return Err(Error::new(E_INVALIDARG, format!("embedded NUL in {field}")));
    }
    result.push(0);
    Ok(result)
}

fn create(name: &[u16], access: u32) -> Result<HDESK> {
    // Concurrent calls for the same name can fail with access denied.
    static CREATE: Mutex<()> = Mutex::new(());
    let _lock = CREATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: wide terminated the name. No device, security attributes or inheritance.
    unsafe {
        CreateDesktopW(
            PCWSTR(name.as_ptr()),
            None,
            None,
            DESKTOP_CONTROL_FLAGS(0),
            access,
            None,
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum DesktopMode {
    Open,
    Create,
    Test,
}

pub(super) fn desktop(name: &OsStr, mode: DesktopMode) -> Result<Desktop> {
    let name = wide(name, "desktop name")?;
    if name.len() == 1 || name.contains(&u16::from(b'\\')) {
        return Err(Error::new(
            E_INVALIDARG,
            "desktop name must be non-empty and contain no backslashes",
        ));
    }
    let raw = match mode {
        DesktopMode::Open => {
            // SAFETY: The name stays terminated throughout the call. The handle isn't inheritable.
            unsafe {
                OpenDesktopW(
                    PCWSTR(name.as_ptr()),
                    DESKTOP_CONTROL_FLAGS(0),
                    false,
                    DESKTOP_READOBJECTS.0,
                )
            }?
        }
        // CreateDesktopW itself creates a window. Only test threads use this handle for UI.
        DesktopMode::Create => create(&name, DESKTOP_CREATEWINDOW.0 | DESKTOP_READOBJECTS.0)?,
        DesktopMode::Test => create(
            &name,
            DESKTOP_CREATEWINDOW.0
                | DESKTOP_READOBJECTS.0
                | DESKTOP_WRITEOBJECTS.0
                | DESKTOP_CREATEMENU.0
                | DESKTOP_HOOKCONTROL.0,
        )?,
    };
    // SAFETY: Both CreateDesktopW and OpenDesktopW return a new handle for CloseDesktop.
    let handle = unsafe { Owned::new(raw) };
    Ok(Desktop {
        inner: Arc::new(DesktopHandle {
            handle,
            #[cfg(feature = "process")]
            name,
        }),
    })
}

fn thread_desktop() -> Result<HDESK> {
    // SAFETY: GetCurrentThreadId returns a numeric ID by value.
    let thread = unsafe { GetCurrentThreadId() };
    // SAFETY: The calling thread retains this borrowed handle.
    unsafe { GetThreadDesktop(thread) }
}

pub(super) fn current_name() -> Result<OsString> {
    let handle = HANDLE(thread_desktop()?.0);
    let mut bytes = 0;
    // SAFETY: A null buffer queries the required size into a local variable.
    let result =
        unsafe { GetUserObjectInformationW(handle, UOI_NAME, None, 0, Some(&raw mut bytes)) };
    if bytes == 0 {
        result?;
        return Err(Error::from_hresult(E_FAIL));
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(size_of::<u16>())];
    // SAFETY: UOI_NAME measures the buffer in bytes, including the terminator.
    // The buffer and the returned byte count are disjoint and writable.
    unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            bytes,
            Some(&raw mut bytes),
        )
    }?;
    let text = buffer
        .get(..bytes as usize / size_of::<u16>())
        .and_then(|s| s.strip_suffix(&[0]))
        .filter(|_| (bytes as usize).is_multiple_of(size_of::<u16>()))
        .ok_or_else(|| Error::from_hresult(E_FAIL))?;
    Ok(OsString::from_wide(text))
}

pub(super) fn is_on_input_desktop() -> Result<bool> {
    receives_input(thread_desktop()?)
}

fn receives_input(desktop: HDESK) -> Result<bool> {
    let mut active = BOOL::default();
    // SAFETY: Windows validates the desktop handle. UOI_IO writes a single BOOL.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_IO,
            Some((&raw mut active).cast()),
            u32::try_from(size_of::<BOOL>()).expect("BUG: BOOL size exceeds a DWORD"),
            None,
        )
    }?;
    Ok(active.as_bool())
}

pub(super) fn attach(test: &TestDesktop) -> Result<()> {
    let handle = *test.desktop.inner.handle;
    if thread_desktop()? == handle {
        return Ok(());
    }
    // SAFETY: The process-lifetime handle outlives the calling thread.
    unsafe { SetThreadDesktop(handle) }
}

fn window_process_id(handle: HWND) -> u32 {
    let mut id = 0;
    // SAFETY: Windows validates the window handle. The output is local.
    unsafe { GetWindowThreadProcessId(handle, Some(&raw mut id)) };
    id
}

fn checked_handle(window: Window) -> Result<HWND> {
    if window_process_id(window.handle) == window.process_id {
        Ok(window.handle)
    } else {
        Err(Error::new(
            E_FAIL,
            "window no longer belongs to the original process",
        ))
    }
}

#[derive(Default)]
struct WindowList {
    handles: Vec<HWND>,
    failed: bool,
}

/// # Safety
/// Only the synchronous Windows enumerators may call this with the original list pointer.
unsafe extern "system" fn collect(handle: HWND, data: LPARAM) -> BOOL {
    // SAFETY: The enumerating thread lent the callback exclusive access until it returns.
    let list = unsafe { &mut *(data.0 as *mut WindowList) };
    if list.handles.try_reserve(1).is_err() {
        list.failed = true;
        return BOOL(0);
    }
    list.handles.push(handle);
    BOOL(1)
}

impl WindowList {
    fn finish(self) -> Result<Vec<Window>> {
        if self.failed {
            return Err(Error::from_hresult(E_OUTOFMEMORY));
        }
        Ok(self
            .handles
            .into_iter()
            .filter_map(|handle| {
                let process_id = window_process_id(handle);
                (process_id != 0).then_some(Window { handle, process_id })
            })
            .collect())
    }
}

pub(super) fn windows(desktop: HDESK, process_id: u32) -> Result<Vec<Window>> {
    let mut list = WindowList::default();
    let data = LPARAM(&raw mut list as isize);
    // A new desktop with no windows returns false without setting an error.
    // SAFETY: SetLastError only writes the calling thread's error code.
    unsafe { SetLastError(ERROR_SUCCESS) };
    // SAFETY: The desktop and list stay live. Only collect accesses the list until return.
    if let Err(error) = unsafe { EnumDesktopWindows(Some(desktop), Some(collect), data) }
        && error.code().is_err()
    {
        return Err(error);
    }
    let mut windows = list.finish()?;
    windows.retain(|w| w.process_id == process_id);
    Ok(windows)
}

pub(super) fn children(window: Window) -> Result<Vec<Window>> {
    let parent = checked_handle(window)?;
    let mut list = WindowList::default();
    let data = LPARAM(&raw mut list as isize);
    // SAFETY: Only collect accesses the list during enumeration. EnumChildWindows doesn't
    // define a return value, so collect records allocation failures in the list itself.
    let _ = unsafe { EnumChildWindows(Some(parent), Some(collect), data) };
    let mut windows = list.finish()?;
    windows.retain(|w| {
        // SAFETY: Windows checks the handle and returns a borrowed parent.
        unsafe { GetAncestor(w.handle, GA_PARENT) == parent }
    });
    Ok(windows)
}

pub(super) fn is_visible(window: Window) -> bool {
    // SAFETY: IsWindowVisible only inspects the window handle.
    window_process_id(window.handle) == window.process_id
        && unsafe { IsWindowVisible(window.handle) }.as_bool()
}

pub(super) fn class_name(window: Window) -> Result<OsString> {
    const MAX_CLASS_NAME: usize = 256;
    let handle = checked_handle(window)?;
    let mut name = [0u16; MAX_CLASS_NAME + 1];
    // SAFETY: The slice supplies the size of the local output buffer.
    let length = unsafe { GetClassNameW(handle, &mut name) };
    if length == 0 {
        return Err(Error::from_thread());
    }
    let length = usize::try_from(length).expect("BUG: negative class name length");
    Ok(OsString::from_wide(&name[..length]))
}

pub(super) fn bounds(window: Window) -> Result<RECT> {
    let handle = checked_handle(window)?;
    let mut rect = RECT::default();
    // SAFETY: Windows writes a local rectangle and retains no pointers.
    unsafe { GetWindowRect(handle, &raw mut rect) }?;
    Ok(rect)
}

pub(super) fn close(window: Window) -> Result<()> {
    let handle = checked_handle(window)?;
    // SAFETY: WM_CLOSE carries no pointers or class-specific data.
    unsafe { PostMessageW(Some(handle), WM_CLOSE, WPARAM(0), LPARAM(0)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_invalid_desktop_when_querying_input() {
        assert!(receives_input(HDESK::default()).is_err());
    }
}
