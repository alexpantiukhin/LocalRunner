//! Which handles of this process a process it starts inherits on Windows. Without a list a child
//! inherits every inheritable handle, also one that this process got from its own parent and does
//! not know of, and a background role would keep the pipe of a reader open.

use std::ffi::{OsStr, OsString};
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use windows_sys::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
    UpdateProcThreadAttribute, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

struct HandleList<'a> {
    memory: Vec<usize>,
    _handles: PhantomData<&'a [HANDLE]>,
}

impl<'a> HandleList<'a> {
    fn new(handles: &'a [HANDLE]) -> io::Result<Self> {
        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut bytes) };
        let mut memory = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let list = memory.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut made = Self {
            memory,
            _handles: PhantomData,
        };
        let set = unsafe {
            UpdateProcThreadAttribute(
                made.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(made)
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.memory.as_mut_ptr().cast()
    }
}

impl Drop for HandleList<'_> {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut out: Vec<u16> = text.encode_wide().collect();
    if out.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a NUL character in a command line",
        ));
    }
    out.push(0);
    Ok(out)
}

/// The command line of `exe` with `args`; the path of the program is taken as it is, also when it
/// is not valid UTF-16. A Windows path has no quotes, so it only needs them around it.
fn command_line(exe: &OsStr, args: &[String]) -> io::Result<Vec<u16>> {
    let mut line: Vec<u16> = exe.encode_wide().collect();
    let blank = |unit: &u16| [b' ', b'\t', b'\n'].map(u16::from).contains(unit);
    if line.is_empty() || line.iter().any(blank) {
        line.insert(0, u16::from(b'"'));
        line.push(u16::from(b'"'));
    }
    if !args.is_empty() {
        line.push(u16::from(b' '));
        line.extend(crate::os_service::quote::windows_command_line(args).encode_utf16());
    }
    wide(&OsString::from_wide(&line))
}

fn environment_block(
    vars: impl Iterator<Item = (OsString, OsString)>,
    own: (&str, &str),
) -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = vars
        .filter(|(name, _)| !name.eq_ignore_ascii_case(own.0))
        .chain([(own.0.into(), own.1.into())])
        .collect();
    vars.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in &vars {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// Starts `exe` with `args` in the background, without a window and in its own process group,
/// with the environment of this process and the variable `own`; its pid. Its standard streams
/// are `NUL`, the only handle it inherits.
pub(crate) fn spawn_detached(exe: &Path, args: &[String], own: (&str, &str)) -> io::Result<u32> {
    let nul = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(r"\\.\NUL")?;
    let handles: [HANDLE; 1] = [nul.as_raw_handle()];
    if unsafe { SetHandleInformation(handles[0], HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut list = HandleList::new(&handles)?;
    let program = wide(exe.as_os_str())?;
    let mut line = command_line(exe.as_os_str(), args)?;
    let environment = environment_block(std::env::vars_os(), own);
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[0];
    startup.StartupInfo.hStdError = handles[0];
    startup.lpAttributeList = list.as_ptr();
    let mut started: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let made = unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NEW_PROCESS_GROUP
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            std::ptr::null(),
            (&raw const startup).cast(),
            &mut started,
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    drop(unsafe { OwnedHandle::from_raw_handle(started.hThread) });
    drop(unsafe { OwnedHandle::from_raw_handle(started.hProcess) });
    Ok(started.dwProcessId)
}

/// Makes the standard handles of this process not inheritable: a child still gets its own copies
/// of those it is given, and no second one it does not know of.
pub(crate) fn keep_std_handles_from_children() {
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let handle = unsafe { GetStdHandle(id) };
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{command_line, environment_block};
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[test]
    fn the_path_of_the_program_reaches_the_command_line_without_loss() {
        let mut path: Vec<u16> = r"C:\a b\".encode_utf16().collect();
        path.push(0xD800);
        let line = command_line(&OsString::from_wide(&path), &["x y".into()]).unwrap();
        let mut expected: Vec<u16> = vec![u16::from(b'"')];
        expected.extend(&path);
        expected.extend("\" \"x y\"\0".encode_utf16());
        assert_eq!(line, expected);
    }

    #[test]
    fn the_variable_of_the_starter_replaces_the_inherited_one_and_the_rest_stays() {
        let vars = [("Path", r"C:\bin"), ("Owner_Pid", "1"), ("=C:", r"C:\work")]
            .map(|(name, value)| (name.into(), value.into()));
        let block = environment_block(vars.into_iter(), ("OWNER_PID", "2"));
        assert_eq!(
            String::from_utf16(&block).unwrap(),
            "=C:=C:\\work\0OWNER_PID=2\0Path=C:\\bin\0\0"
        );
    }
}
