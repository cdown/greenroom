# greenroom

greenroom is a small Rust library for running Windows programs on private
desktops.

It's useful for running UI tests and taking screenshots without having
windows pop up all over your desktop. The program still has the same
access to files and other resources.

Features

- Creating and opening desktops
- Sharing a desktop between UI tests
- Starting programs with their own working directory and environment
- Finding a process's windows and asking them to close
- Capturing windows as RGBA pixels

## Example

Here's how to run a UI test on a separate desktop. Attach the worker
thread before creating any windows or installing hooks.

```rust
use greenroom::TestDesktop;

fn main() -> greenroom::Result<()> {
    std::thread::spawn(|| {
        TestDesktop::shared()?.attach_current_thread()?;
        assert!(!greenroom::is_on_input_desktop()?);
        Ok(())
    })
    .join()
    .unwrap()
}
```

All the workers in a process share the same test desktop. If the test
runner reuses a worker, it's safe to call `attach_current_thread()` again.

## Running other programs

greenroom needs Windows 10 or later. If you want to start a program and
capture its windows, enable both of these features in `Cargo.toml`.

```toml
[dependencies]
greenroom = { version = "0.1", features = ["process", "capture"] }
```

With `process` you can start a program with `desktop.spawn(&command)?`.
Use `Desktop::create(name)?` for a private desktop or `Desktop::current()?`
for the calling thread's desktop. Another process can use
`Desktop::open(name)?` and `windows_for_process(pid)` to find the windows
later.

With `capture` you can use `window.capture()?` to get the pixels, screen
bounds and DPI. This needs Windows 10 version 1607 or later. Wait for the
program to finish painting first. `PrintWindow` can block until it responds.

You can enable either feature independently. Both are off by default.
