//! Start in a fresh process so no earlier worker has attached to the test desktop.
#![expect(
    unsafe_code,
    reason = "create a window on the worker before attempting a switch"
)]
use greenroom::{Result, TestDesktop};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
};
use windows::core::w;

#[test]
fn reject_desktop_switch_after_creating_a_window() -> Result<()> {
    std::thread::spawn(|| {
        // SAFETY: Static class names stay terminated, with no creation parameters or callbacks.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                20,
                20,
                None,
                None,
                None,
                None,
            )
        }?;
        assert!(TestDesktop::shared()?.attach_current_thread().is_err());
        // SAFETY: The window was created on this worker and has no outstanding references.
        unsafe { DestroyWindow(window) }
    })
    .join()
    .unwrap()
}
