use std::{
    ffi::OsStr,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    ptr,
};
use windows_sys::Win32::Globalization::{CP_OEMCP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};

pub(super) fn is_link(program: &OsStr) -> bool {
    Path::new(program).file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("link.exe") || name.eq_ignore_ascii_case("link")
    })
}

// LINK localizes "Creating library ... and object ...". Match the two
// indented, identically named outputs before interpreting any text encoding.
fn import_notice(line: &[u8]) -> bool {
    let Some(line) = line.strip_prefix(b"  ") else {
        return false;
    };
    let Some(body) = line.trim_ascii().strip_suffix(b".exp") else {
        return false;
    };
    if body.windows(2).any(|w| w == b": ")
        || body
            .windows(7)
            .any(|w| w.starts_with(b"LNK") && w[3..].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let Some(pos) = body
        .windows(5)
        .position(|w| w.eq_ignore_ascii_case(b".lib "))
    else {
        return false;
    };
    let lib = &body[..pos];
    let exp = &body[pos + 5..];
    // A shared suffix must include the space before the path. Both paths
    // may themselves contain spaces or non-UTF-8 bytes.
    let same = lib
        .iter()
        .rev()
        .zip(exp.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    same > 1 && lib[lib.len() - same..].contains(&b' ')
}

#[allow(unsafe_code)]
fn oem_to_utf8(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let needed = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    let written = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if written <= 0 || written as usize > wide.len() {
        return None;
    }
    wide.truncate(written as usize);
    String::from_utf16(&wide).ok()
}

fn forward(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        if !import_notice(&line) {
            if str::from_utf8(&line).is_err()
                && let Some(text) = oem_to_utf8(&line)
            {
                output.write_all(text.as_bytes())?;
            } else {
                output.write_all(&line)?;
            }
        }
        line.clear();
    }
    Ok(())
}

pub(super) fn run(cmd: &mut Command) -> io::Result<ExitStatus> {
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().expect("piped link.exe stdout");
    let forwarded = forward(BufReader::new(stdout), io::stdout().lock());
    let status = child.wait()?;
    forwarded?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_microsoft_link_is_filtered() {
        for name in ["link", r"C:\Program Files\MSVC\LINK.EXE"] {
            assert!(is_link(OsStr::new(name)));
        }
        for name in ["lld-link.exe", "rust-lld.exe", "mylink.exe", "link.cmd"] {
            assert!(!is_link(OsStr::new(name)));
        }
    }

    #[test]
    fn localized_import_notices_are_removed_before_decoding() {
        let lines: &[&[u8]] = &[
            b"   Creating library C:\\my libs\\a.LIB and object C:\\my libs\\a.exp\r\n",
            b"  \xd5\xfd\xd4\xda\xb4\xb4\xbd\xa8\xbf\xe2 difftool.lib \xba\xcd\xb6\xd4\xcf\xf3 difftool.exp\r\n",
            "  正在创建库 路径 示例.lib 和对象 路径 示例.exp\n".as_bytes(),
        ];
        let mut output = Vec::new();
        forward(lines.concat().as_slice(), &mut output).unwrap();
        assert!(output.is_empty());
    }

    #[test]
    fn surrounding_diagnostics_keep_their_contents_and_line_endings() {
        let warning = "LINK : warning LNK4044: 未知选项\r\n";
        let notice = "   Creating library a.lib and object a.exp\r\n";
        let error = "  LNK2001: a.lib and a.exp\nfatal error LNK1120: missing symbol";
        let log = format!("{warning}{notice}{error}");
        let mut output = Vec::new();
        forward(log.as_bytes(), &mut output).unwrap();
        assert_eq!(output, format!("{warning}{error}").as_bytes());
        for line in [
            "  warning: missing foo.lib and foo.exp",
            "  Creating library abc.lib and object bc.exp",
            "  Creating library x.lib and object y.exp",
            "  index x.lib and x.exp omitted",
            "x.lib x.exp",
        ] {
            assert!(!import_notice(line.as_bytes()), "{line}");
        }
    }
}
