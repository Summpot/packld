//! Sender-side `argv[0]` dispatch for a single `mold` executable.
//!
//! `mold` chooses between its MSVC COFF, MinGW COFF, and ELF frontends from
//! `argv[0]` (and forces MinGW mode for `ld.mold.exe` on Windows). Launching
//! the real `mold` binary with an overridden `argv[0]` lets one `mold`
//! executable serve MSVC x64, MinGW x64, and ELF links without copies or
//! symlinks.

use crate::config::Flavor;
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

pub(super) fn is_mold(program: &OsStr) -> bool {
    let name = Path::new(program)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    stem == "mold"
}

pub(super) fn target_arg0(flavor: Flavor, mingw: bool, arm: bool) -> Option<&'static str> {
    match flavor {
        Flavor::Msvc if !arm => Some(if cfg!(windows) {
            "mold-link.exe"
        } else {
            "mold-link"
        }),
        Flavor::Ld if mingw && !arm => Some(if cfg!(windows) {
            "ld.mold.exe"
        } else {
            "ld.mold"
        }),
        Flavor::Ld if !mingw => Some(if cfg!(windows) { "mold.exe" } else { "mold" }),
        _ => None,
    }
}

pub(super) fn resolve_program(program: &OsStr) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    let candidate_names: Vec<OsString> = if cfg!(windows) && path.extension().is_none() {
        let mut with_exe = OsString::from(program);
        with_exe.push(".exe");
        vec![with_exe, OsString::from(program)]
    } else {
        vec![OsString::from(program)]
    };
    let paths = env::var_os("PATH")?;
    for dir in env::split_paths(&paths) {
        for name in &candidate_names {
            let full = dir.join(name);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

#[cfg(unix)]
pub(super) fn spawn(cmd: &Command, arg0: &str) -> io::Result<ExitStatus> {
    use std::os::unix::process::CommandExt;
    let mut proc = Command::new(cmd.get_program());
    proc.arg0(arg0).args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        proc.current_dir(dir);
    }
    for (key, value) in cmd.get_envs() {
        match value {
            Some(val) => {
                proc.env(key, val);
            }
            None => {
                proc.env_remove(key);
            }
        }
    }
    proc.status()
}

#[cfg(windows)]
fn push_quoted_arg(out: &mut Vec<u16>, arg: &OsStr) {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = arg.encode_wide().collect();
    let needs_quote = wide.is_empty()
        || wide
            .iter()
            .any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'"' as u16);
    if !needs_quote {
        out.extend_from_slice(&wide);
        return;
    }
    out.push(b'"' as u16);
    let mut backslashes = 0usize;
    for &ch in &wide {
        if ch == b'\\' as u16 {
            backslashes += 1;
            out.push(ch);
        } else if ch == b'"' as u16 {
            for _ in 0..backslashes {
                out.push(b'\\' as u16);
            }
            out.push(b'\\' as u16);
            out.push(ch);
            backslashes = 0;
        } else {
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..backslashes {
        out.push(b'\\' as u16);
    }
    out.push(b'"' as u16);
}

#[cfg(windows)]
fn build_command_line(arg0: &str, args: impl Iterator<Item = impl AsRef<OsStr>>) -> Vec<u16> {
    let mut cmd_line = Vec::new();
    push_quoted_arg(&mut cmd_line, OsStr::new(arg0));
    for arg in args {
        cmd_line.push(b' ' as u16);
        push_quoted_arg(&mut cmd_line, arg.as_ref());
    }
    cmd_line.push(0);
    cmd_line
}

#[cfg(windows)]
fn build_env_block(cmd: &Command) -> Vec<u16> {
    use std::{collections::BTreeMap, os::windows::ffi::OsStrExt};
    let mut vars: BTreeMap<Vec<u16>, (OsString, OsString)> = BTreeMap::new();
    let key_fold = |k: &OsStr| -> Vec<u16> {
        k.encode_wide()
            .map(|c| {
                if c <= 0x7f {
                    (c as u8).to_ascii_lowercase() as u16
                } else {
                    c
                }
            })
            .collect()
    };
    for (k, v) in env::vars_os() {
        vars.insert(key_fold(&k), (k, v));
    }
    for (k, v) in cmd.get_envs() {
        match v {
            Some(val) => {
                vars.insert(key_fold(k), (k.to_os_string(), val.to_os_string()));
            }
            None => {
                vars.remove(&key_fold(k));
            }
        }
    }
    let mut block = Vec::new();
    for (_, (k, v)) in vars {
        block.extend(k.encode_wide());
        block.push(b'=' as u16);
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(super) fn spawn(cmd: &Command, arg0: &str) -> io::Result<ExitStatus> {
    use std::{
        os::windows::{ffi::OsStrExt, process::ExitStatusExt},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, TRUE, WAIT_OBJECT_0},
        System::{
            Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
            Threading::{
                CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess, INFINITE,
                PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW, WaitForSingleObject,
            },
        },
    };

    let app = resolve_program(cmd.get_program()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("cannot find {:?}", cmd.get_program()),
        )
    })?;
    let app_wide: Vec<u16> = app.as_os_str().encode_wide().chain([0]).collect();
    let mut cmd_line = build_command_line(arg0, cmd.get_args());
    let env_block = build_env_block(cmd);
    let cwd_wide: Option<Vec<u16>> = cmd
        .get_current_dir()
        .map(|d| d.as_os_str().encode_wide().chain([0]).collect());

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    si.hStdOutput = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    si.hStdError = unsafe { GetStdHandle(STD_ERROR_HANDLE) };

    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        CreateProcessW(
            app_wide.as_ptr(),
            cmd_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            TRUE,
            CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr().cast(),
            cwd_wide.as_ref().map_or(ptr::null(), Vec::as_ptr),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe { CloseHandle(pi.hThread) };
    let wait = unsafe { WaitForSingleObject(pi.hProcess, INFINITE) };
    if wait != WAIT_OBJECT_0 {
        let err = io::Error::last_os_error();
        unsafe { CloseHandle(pi.hProcess) };
        return Err(err);
    }
    let mut code = 0u32;
    let got = unsafe { GetExitCodeProcess(pi.hProcess, &mut code) };
    unsafe { CloseHandle(pi.hProcess) };
    if got == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ExitStatus::from_raw(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_plain_mold_executable() {
        for name in ["mold", "mold.exe", r"C:\bin\mold.exe", "/usr/bin/mold"] {
            assert!(is_mold(OsStr::new(name)), "{name}");
        }
        for name in ["mold-link", "mold-link.exe", "mold-lib.exe", "ld.mold.exe"] {
            assert!(!is_mold(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn selects_expected_mold_arg0_per_target() {
        let msvc = if cfg!(windows) {
            "mold-link.exe"
        } else {
            "mold-link"
        };
        let mingw = if cfg!(windows) {
            "ld.mold.exe"
        } else {
            "ld.mold"
        };
        let elf = if cfg!(windows) { "mold.exe" } else { "mold" };
        assert_eq!(target_arg0(Flavor::Msvc, false, false), Some(msvc));
        assert_eq!(target_arg0(Flavor::Msvc, false, true), None);
        assert_eq!(target_arg0(Flavor::Ld, true, false), Some(mingw));
        assert_eq!(target_arg0(Flavor::Ld, true, true), None);
        assert_eq!(target_arg0(Flavor::Ld, false, false), Some(elf));
        assert_eq!(target_arg0(Flavor::Ld, false, true), Some(elf));
        assert_eq!(target_arg0(Flavor::Cc, false, false), None);
    }

    #[cfg(windows)]
    #[test]
    fn quotes_windows_command_line_arguments() {
        let line = build_command_line(
            "mold-link.exe",
            ["/out:my app.exe", r#"a\b"c"#, r"dir\", ""].iter(),
        );
        let text = String::from_utf16(&line[..line.len() - 1]).unwrap();
        assert_eq!(text, r#"mold-link.exe "/out:my app.exe" "a\b\"c" dir\ """#);
    }
}
