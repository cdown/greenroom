//! Check the arguments, directory, environment and handles as seen by the child.
#![expect(unsafe_code, reason = "check event inheritance and wait for the child")]

use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::thread;

use greenroom::{Child, Command, Desktop};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Threading::{
    CreateEventW, GetExitCodeProcess, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
    WaitForSingleObject,
};
use windows::core::{HSTRING, Owned};

fn event(name: &str, inherit: bool) -> greenroom::Result<Owned<HANDLE>> {
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>().try_into()?,
        bInheritHandle: inherit.into(),
        ..Default::default()
    };
    // SAFETY: The attributes and terminated name stay live until CreateEventW returns.
    let raw = unsafe { CreateEventW(Some(&raw const attrs), true, false, &HSTRING::from(name)) }?;
    // SAFETY: CreateEventW transfers a new handle even when opening an existing event.
    Ok(unsafe { Owned::new(raw) })
}

fn check_handles(parent: &str) -> greenroom::Result<()> {
    let ready = event(&format!("greenroom-ready-{parent}"), false)?;
    // SAFETY: The local owner holds the event open throughout the wait.
    assert_eq!(unsafe { WaitForSingleObject(*ready, 5000) }, WAIT_OBJECT_0);

    // The parent has closed its copy. Only an inherited handle could keep this event alive.
    let name = HSTRING::from(format!("greenroom-unrelated-{parent}"));
    // SAFETY: The name is terminated and we only ask to wait on the event.
    match unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) } {
        Err(error) => assert_eq!(error.code(), ERROR_FILE_NOT_FOUND.to_hresult()),
        Ok(handle) => {
            // SAFETY: OpenEventW returned a new handle owned by this process.
            drop(unsafe { Owned::new(handle) });
            panic!("inherited an unrelated event");
        }
    }
    Ok(())
}

fn check_child(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    assert_eq!(args.len(), 6);
    assert_eq!(args[0], "test program");
    assert_eq!(args[3], "two words");
    assert_eq!(args[4], "");
    assert_eq!(args[5], "a\"b");
    assert_eq!(env::current_dir()?, env::current_exe()?.parent().unwrap());
    match args[2].to_str().unwrap() {
        "inherit" => assert!(env::var_os("PATH").is_some()),
        "empty" => assert!(env::var_os("PATH").is_none()),
        "replace" => {
            assert!(env::var_os("PATH").is_none());
            assert_eq!(env::var("GREENROOM_TEST")?, "snowman \u{2603}");
            assert_eq!(env::var("EMPTY")?, "");
            assert!(!greenroom::is_on_input_desktop()?);
            check_handles(&env::var("GREENROOM_PARENT")?)?;
        }
        other => panic!("unknown environment mode {other:?}"),
    }
    Ok(())
}

fn launch(kind: &str) -> Result<Child, Box<dyn Error>> {
    let exe = env::current_exe()?;
    let variables = [
        ("Greenroom_Test".into(), "old".into()),
        ("GREENROOM_TEST".into(), "snowman \u{2603}".into()),
        ("EMPTY".into(), "".into()),
        (
            "GREENROOM_PARENT".into(),
            std::process::id().to_string().into(),
        ),
    ];
    let line = format!(r#""test program" --child {kind} "two words" "" "a\"b""#);
    let command = Command {
        executable: &exe,
        command_line: line.as_ref(),
        working_directory: exe.parent().unwrap(),
        environment: match kind {
            "inherit" => None,
            "empty" => Some(&[]),
            "replace" => Some(&variables),
            _ => unreachable!(),
        },
    };
    let spawn = || {
        let desktop = if kind == "replace" {
            Desktop::create(format!("greenroom-process-{}", std::process::id()))?
        } else {
            Desktop::current()?
        };
        desktop.spawn(&command)
    };
    Ok(thread::scope(|scope| scope.spawn(spawn).join().unwrap())?)
}

fn check_exit(kind: &str, child: Child) -> Result<(), Box<dyn Error>> {
    let process = child.as_handle().try_clone_to_owned()?;
    // Drop the last parent-side reference to the desktop before waiting for startup.
    drop(child);
    let handle = HANDLE(process.as_raw_handle());
    // SAFETY: process keeps the duplicated handle open throughout the wait and query.
    assert_eq!(unsafe { WaitForSingleObject(handle, 5000) }, WAIT_OBJECT_0);
    let mut code = 0;
    // SAFETY: code is a writable local and the handle still refers to the same process.
    unsafe { GetExitCodeProcess(handle, &raw mut code) }?;
    assert_eq!(
        code, 0,
        "child exited with {code:#x} in environment mode {kind:?}"
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == "--child") {
        return check_child(&args);
    }
    for kind in ["inherit", "empty"] {
        check_exit(kind, launch(kind)?)?;
    }

    let pid = std::process::id();
    let ready = event(&format!("greenroom-ready-{pid}"), false)?;
    let unrelated = event(&format!("greenroom-unrelated-{pid}"), true)?;
    let child = launch("replace")?;
    drop(unrelated);
    // SAFETY: The event stays open until the child has finished checking its handles.
    unsafe { SetEvent(*ready) }?;
    check_exit("replace", child)
}
