//! Desktop lifetime and attachment on fresh and reused workers.

use std::thread;

use greenroom::{Desktop, Result, TestDesktop};

#[test]
fn attach_shared_desktop_twice_on_each_worker() -> Result<()> {
    let workers: Vec<_> = (0..4)
        .map(|_| {
            thread::spawn(|| -> Result<()> {
                let desktop = TestDesktop::shared()?;
                desktop.attach_current_thread()?;
                desktop.attach_current_thread()?;
                assert!(!greenroom::is_on_input_desktop()?);
                Desktop::current()?;
                Ok(())
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap()?;
    }
    Ok(())
}

#[test]
fn desktop_survives_until_last_handle_closes() -> Result<()> {
    let name = format!("greenroom-lifetime-{}", std::process::id());
    assert!(Desktop::open(&name).is_err());
    let original = Desktop::create(&name)?;
    let second = Desktop::open(&name)?;
    let shared = original.clone();
    drop(original);
    thread::spawn(move || -> Result<()> {
        assert!(shared.windows_for_process(std::process::id())?.is_empty());
        Ok(())
    })
    .join()
    .unwrap()?;
    assert!(second.windows_for_process(std::process::id())?.is_empty());
    drop(second);
    assert!(Desktop::open(&name).is_err());
    Ok(())
}

#[test]
fn reject_invalid_desktop_names() {
    for name in ["", "bad\0name", r"station\desktop"] {
        assert!(Desktop::create(name).is_err(), "created desktop {name:?}");
        assert!(Desktop::open(name).is_err(), "opened desktop {name:?}");
    }
}

#[cfg(feature = "process")]
#[test]
fn child_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<greenroom::Child>();
}
