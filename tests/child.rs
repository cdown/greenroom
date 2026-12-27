//! Capture a window after dropping the parent's original desktop handle.
#![cfg(all(feature = "process", feature = "capture"))]
#![expect(
    unsafe_code,
    reason = "test windows, the child message loop and GDI object counts"
)]

use std::ffi::OsStr;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::thread;
use std::time::{Duration, Instant};

use greenroom::{Child, Command, Desktop, Result, Window};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow};
use windows::Win32::System::SystemServices::{SS_BLACKRECT, SS_WHITERECT};
use windows::Win32::System::Threading::{
    GR_GDIOBJECTS, GetCurrentProcess, GetExitCodeProcess, GetGuiResources, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, IsWindow, MSG, PM_REMOVE, PeekMessageW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_CHILD, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

const MARKER: &str = "GREENROOM_CHILD";

#[test]
fn paint_child_window() -> Result<()> {
    let Ok(value) = std::env::var(MARKER) else {
        return Ok(());
    };
    assert_eq!(value, "test \u{2603}");
    assert!(!greenroom::is_on_input_desktop()?);
    // SAFETY: STATIC is a system class. No pointers to test state are retained.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            None,
            WS_POPUP | WS_VISIBLE | WINDOW_STYLE(SS_WHITERECT.0),
            20,
            20,
            96,
            64,
            None,
            None,
            None,
            None,
        )
    }?;
    // SAFETY: The parent is a live window on this thread and owns the new child.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            None,
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_BLACKRECT.0),
            0,
            0,
            48,
            64,
            Some(hwnd),
            None,
            None,
            None,
        )
    }?;
    // Paint both controls before entering the message loop.
    // SAFETY: This worker owns the window and its child. A null region covers both.
    unsafe {
        RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        )
    }
    .ok()?;
    let start = Instant::now();
    let mut msg = MSG::default();
    // SAFETY: Windows checks this handle by value.
    let is_open = || unsafe { IsWindow(Some(hwnd)) }.as_bool();
    while is_open() {
        assert!(start.elapsed() < Duration::from_secs(20));
        // SAFETY: The local message buffer is writable throughout the call.
        if unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: The message was just taken from this thread's queue.
            unsafe { DispatchMessageW(&raw const msg) };
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}

fn resources() -> u32 {
    // SAFETY: The current process pseudo-handle needs no cleanup.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: The handle stays valid and the result is numeric.
    unsafe { GetGuiResources(process, GR_GDIOBJECTS) }
}

fn launch(name: &str) -> Result<Child> {
    let desktop = Desktop::create(name)?;
    let exe = std::env::current_exe()?;
    let mut vars: Vec<_> = std::env::vars_os().collect();
    vars.push((MARKER.into(), "test \u{2603}".into()));
    desktop.spawn(&Command {
        executable: &exe,
        command_line: r#""test program" --exact paint_child_window"#.as_ref(),
        working_directory: exe.parent().unwrap(),
        environment: Some(&vars),
    })
}

fn wait_for_window(child: &Child) -> Result<Window> {
    let start = Instant::now();
    loop {
        for window in child.windows()? {
            if window.is_visible()
                && window
                    .class_name()?
                    .eq_ignore_ascii_case(OsStr::new("static"))
                && !window.children()?.is_empty()
            {
                return Ok(window);
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for a window from process {}",
            child.id()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn samples(window: Window) -> Result<[[u8; 4]; 2]> {
    let image = window.capture()?;
    assert!(image.dpi > 0);
    let (width, height) = image.dimensions();
    let (width, height) = (width as usize, height as usize);
    assert!(width > 0 && height > 0);
    let (pixels, remainder) = image.rgba.as_chunks::<4>();
    assert_eq!(remainder, []);
    assert_eq!(pixels.len(), width * height);
    assert!(pixels.iter().all(|pixel| pixel[3] == 255));
    Ok([width / 4, width * 3 / 4].map(|x| pixels[height / 2 * width + x]))
}

fn check_pixels(window: Window) -> Result<()> {
    const NR_FRAMES: usize = 8;

    let children = window.children()?;
    let [control] = children.as_slice() else {
        panic!("expected one child window, got {children:?}");
    };
    assert_eq!(control.process_id(), window.process_id());

    // The other top-level window can expose this one again when it closes. PrintWindow
    // may catch the parent repainting before the child has filled the left half.
    let start = Instant::now();
    let mut expected = None;
    let mut consecutive = 0;
    while consecutive < NR_FRAMES {
        let [left, right] = samples(window)?;
        // Compare with the control itself since both colours depend on the theme.
        if left != right && samples(*control)? == [left; 2] {
            assert_eq!(*expected.get_or_insert([left, right]), [left, right]);
            consecutive += 1;
            continue;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "got {consecutive} of {NR_FRAMES} consecutive frames, last pixels {left:?} and {right:?}"
        );
        consecutive = 0;
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

struct CloseOnDrop(Window);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        // Also ask the child to exit if a capture assertion failed.
        let _ = self.0.request_close();
    }
}

fn check_child(name: &str) -> Result<()> {
    let child = launch(name)?;
    let window = wait_for_window(&child)?;
    let close = CloseOnDrop(window);
    assert_eq!(window.process_id(), child.id());
    assert!(
        Desktop::open(name)?
            .windows_for_process(child.id())?
            .into_iter()
            .any(Window::is_visible)
    );
    check_pixels(window)?;
    drop(close);

    let handle = HANDLE(child.as_handle().as_raw_handle());
    // SAFETY: The child owns this synchronisable process handle throughout the wait.
    assert_eq!(unsafe { WaitForSingleObject(handle, 5000) }, WAIT_OBJECT_0);
    let mut code = 0;
    // SAFETY: The child still owns the handle and code is a writable local.
    unsafe { GetExitCodeProcess(handle, &raw mut code) }?;
    assert_eq!(code, 0, "process {} exited with {code:#x}", child.id());
    assert!(!window.is_visible());
    assert!(window.bounds().is_err());
    assert!(window.children().is_err());
    assert!(window.class_name().is_err());
    assert!(window.request_close().is_err());
    assert!(window.capture().is_err());
    Ok(())
}

#[test]
fn capture_concurrent_children_on_one_desktop() -> Result<()> {
    let name = format!("greenroom-child-{}", std::process::id());
    let before = resources();
    thread::scope(|scope| {
        let first = scope.spawn(|| check_child(&name));
        let second = scope.spawn(|| check_child(&name));
        first.join().unwrap()?;
        second.join().unwrap()
    })?;
    assert_eq!(
        resources(),
        before,
        "GDI object count changed after capture"
    );
    Ok(())
}
