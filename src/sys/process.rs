use std::cmp::Ordering;
use std::ffi::OsString;
use std::os::windows::io::{FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};
use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows::Win32::System::StationsAndDesktops::{DESKTOP_CONTROL_FLAGS, HDESK, OpenDesktopW};
use windows::Win32::System::SystemServices::MAXIMUM_ALLOWED;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTUPINFOEXW, STARTUPINFOW,
    UpdateProcThreadAttribute,
};
use windows::core::{Error, Owned, PCWSTR, PWSTR, Result};

use super::wide;
use crate::{Child, Command, Desktop};

fn inheritable_handle(desktop: &Desktop) -> Result<Owned<HDESK>> {
    // CreateProcessW can return before the child opens lpDesktop. Give the child its
    // own handle so the desktop survives even if the parent exits immediately.
    // SAFETY: Desktop holds a terminated name. The original handle stays non-inheritable.
    let handle = unsafe {
        OpenDesktopW(
            PCWSTR(desktop.inner.name.as_ptr()),
            DESKTOP_CONTROL_FLAGS(0),
            true,
            MAXIMUM_ALLOWED,
        )
    }?;
    // SAFETY: OpenDesktopW returns a new handle which we close after CreateProcessW.
    Ok(unsafe { Owned::new(handle) })
}

struct HandleList<'a> {
    // DeleteProcThreadAttributeList must run before we release the buffer or the handle.
    list: Owned<LPPROC_THREAD_ATTRIBUTE_LIST>,
    _storage: Vec<usize>,
    _desktop: &'a Owned<HDESK>,
}

fn handle_list(desktop: &Owned<HDESK>) -> Result<HandleList<'_>> {
    let mut size = 0;
    // SAFETY: The sizing call writes only size and always reports insufficient space.
    let query = unsafe { InitializeProcThreadAttributeList(None, 1, None, &raw mut size) };
    if size == 0 {
        query?;
        return Err(Error::new(E_FAIL, "empty process attribute list"));
    }
    let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
    // SAFETY: storage has at least size bytes and pointer alignment.
    unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &raw mut size) }?;
    // SAFETY: HandleList owns the initialised list and its backing storage in drop order.
    let list = unsafe { Owned::new(list) };
    // SAFETY: HDESK has the layout of a HANDLE. The list borrows the desktop until it
    // is deleted, so Windows can keep the address of this one-element array.
    unsafe {
        UpdateProcThreadAttribute(
            *list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some((&raw const **desktop).cast()),
            size_of::<HDESK>(),
            None,
            None,
        )
    }?;
    Ok(HandleList {
        list,
        _storage: storage,
        _desktop: desktop,
    })
}

pub(crate) fn spawn(desktop: &Desktop, command: &Command<'_>) -> Result<Child> {
    let executable = wide(command.executable.as_os_str(), "executable path")?;
    let mut line = wide(command.command_line, "command line")?;
    let directory = wide(command.working_directory.as_os_str(), "working directory")?;
    let environment = command.environment.map(environment_block).transpose()?;
    let mut name = desktop.inner.name.clone();
    let inherited = inheritable_handle(desktop)?;
    let attributes = handle_list(&inherited)?;
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: u32::try_from(size_of::<STARTUPINFOEXW>())
                .expect("BUG: STARTUPINFOEXW exceeds a DWORD"),
            lpDesktop: PWSTR(name.as_mut_ptr()),
            ..Default::default()
        },
        lpAttributeList: *attributes.list,
    };
    let mut result = PROCESS_INFORMATION::default();
    // SAFETY: The paths, writable command line and desktop name stay terminated. The
    // optional environment has two trailing NULs. The extended startup structure and
    // its handle list outlive the call. Windows writes to the local result.
    unsafe {
        CreateProcessW(
            PCWSTR(executable.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ref().map(|block| block.as_ptr().cast()),
            PCWSTR(directory.as_ptr()),
            (&raw const startup).cast(),
            &raw mut result,
        )
    }?;
    // SAFETY: CreateProcessW returned a new process handle with a single owner.
    let handle = unsafe { OwnedHandle::from_raw_handle(result.hProcess.0) };
    // SAFETY: The initial thread handle is newly owned and no longer needed.
    drop(unsafe { OwnedHandle::from_raw_handle(result.hThread.0) });
    Ok(Child {
        id: result.dwProcessId,
        handle,
        desktop: desktop.clone(),
    })
}

fn compare_names(a: &[u16], b: &[u16]) -> Ordering {
    // SAFETY: Both names are nonempty and fit in the signed lengths used by Windows.
    let order = unsafe { CompareStringOrdinal(a, b, true) };
    order.0.cmp(&CSTR_EQUAL.0)
}

fn environment_block(variables: &[(OsString, OsString)]) -> Result<Vec<u16>> {
    let mut sorted = Vec::with_capacity(variables.len());
    // Stable sort and dedup keep the first entry, so start with the last value supplied.
    for (name, value) in variables.iter().rev() {
        let mut name = wide(name, "environment variable name")?;
        name.pop();
        // Drive current directories use names such as "=C:".
        if name.is_empty()
            || name[1..].contains(&u16::from(b'='))
            || i32::try_from(name.len()).is_err()
        {
            return Err(Error::new(
                E_INVALIDARG,
                "invalid environment variable name",
            ));
        }
        sorted.push((name, wide(value, "environment variable value")?));
    }
    sorted.sort_by(|a, b| compare_names(&a.0, &b.0));
    sorted.dedup_by(|a, b| compare_names(&a.0, &b.0).is_eq());

    let mut block = Vec::new();
    for (name, value) in sorted {
        block.extend(name);
        block.push(u16::from(b'='));
        block.extend(value);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::environment_block;
    use proptest::prelude::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fmt::Write;
    use std::os::windows::ffi::OsStringExt;

    prop_compose! {
        fn variable()(
            name in "[A-Za-z_][A-Za-z0-9_]{0,6}",
            value in "[^\0]{0,8}",
        ) -> (OsString, OsString) {
            (name.into(), value.into())
        }
    }

    proptest! {
        #[test]
        fn environment_matches_case_insensitive_map(
            environment in prop::collection::vec(variable(), 0..6),
        ) {
            let sorted: BTreeMap<_, _> = environment.iter()
                .map(|(name, value)| (name.to_ascii_uppercase(), (name, value)))
                .collect();
            let mut text = String::new();
            for (name, value) in sorted.into_values() {
                write!(text, "{}={}\0", name.to_string_lossy(), value.to_string_lossy()).unwrap();
            }
            let expected: Vec<u16> = if text.is_empty() {
                vec![0, 0]
            } else {
                format!("{text}\0").encode_utf16().collect()
            };
            prop_assert_eq!(environment_block(&environment).unwrap(), expected);
        }
    }

    #[test]
    fn environment_sort_order_and_terminator() {
        let block = environment_block(&[
            ("b".into(), "2".into()),
            ("A".into(), "1".into()),
            ("Path".into(), "C:/x".into()),
        ])
        .unwrap();
        let expected: Vec<u16> = "A=1\0b=2\0Path=C:/x\0\0".encode_utf16().collect();
        assert_eq!(block, expected);
        assert_eq!(environment_block(&[]).unwrap(), [0, 0]);
    }

    #[test]
    fn environment_keeps_drive_directories_and_last_value() {
        let block = environment_block(&[
            ("páth".into(), "first".into()),
            ("=C:".into(), r"C:\games".into()),
            ("PÁTH".into(), "a=b".into()),
        ])
        .unwrap();
        assert_eq!(
            block,
            "=C:=C:\\games\0PÁTH=a=b\0\0"
                .encode_utf16()
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn environment_preserves_unpaired_surrogates() {
        let surrogate = OsString::from_wide(&[0xd800]);
        let private = OsString::from_wide(&[0xe000]);
        let block =
            environment_block(&[(private, surrogate.clone()), (surrogate, "".into())]).unwrap();
        let equals = u16::from(b'=');
        assert_eq!(block, [0xd800, equals, 0, 0xe000, equals, 0xd800, 0, 0]);
    }

    #[test]
    fn reject_invalid_environment_entries() {
        for (name, value) in [("a\0b", "1"), ("a", "1\0b=2"), ("a=b", "1"), ("", "")] {
            assert!(
                environment_block(&[(name.into(), value.into())]).is_err(),
                "accepted {name:?}={value:?}"
            );
        }
    }
}
