//! GNU driver and link.exe response file grammars differ on backslashes,
//! quoting and encoding. Keep OsString arguments outside response files intact.
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const MAX_BYTES: usize = 64 << 20;
const MAX_DEPTH: usize = 24;

fn split(text: &str, windows: bool) -> Result<Vec<OsString>> {
    let mut result = Vec::new();
    let mut arg = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quote.is_none() && c.is_ascii_whitespace() {
            if started {
                result.push(OsString::from(std::mem::take(&mut arg)));
                started = false;
            }
            continue;
        }
        started = true;
        match c {
            '\0' => bail!("NUL in response file"),
            '\\' if windows => {
                let mut n = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    n += 1;
                }
                if chars.peek() == Some(&'"') {
                    arg.extend(std::iter::repeat_n('\\', n / 2));
                    if n % 2 != 0 {
                        arg.push(chars.next().unwrap());
                    }
                } else {
                    arg.extend(std::iter::repeat_n('\\', n));
                }
            }
            '\\' => arg.push(chars.next().context("trailing escape in response file")?),
            '"' if windows && quote == Some('"') && chars.peek() == Some(&'"') => {
                chars.next();
                arg.push('"');
            }
            '"' | '\'' if c == '"' || !windows => match quote {
                Some(q) if q == c => quote = None,
                Some(_) => arg.push(c),
                None => quote = Some(c),
            },
            _ => arg.push(c),
        }
    }
    ensure!(quote.is_none(), "unterminated response file quote");
    if started {
        result.push(arg.into());
    }
    Ok(result)
}

fn read(path: &Path, windows: bool, budget: &mut usize) -> Result<Vec<OsString>> {
    let meta = fs::metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= *budget as u64,
        "invalid or oversized response file"
    );
    let input = fs::read(path)?;
    *budget = budget
        .checked_sub(input.len())
        .context("response files exceed 64 MiB")?;
    if let Some(wide) = input.strip_prefix(&[0xff, 0xfe]) {
        let (words, tail) = wide.as_chunks::<2>();
        ensure!(tail.is_empty(), "odd UTF-16LE byte length");
        let words = words
            .iter()
            .map(|w| u16::from_le_bytes(*w))
            .collect::<Vec<_>>();
        split(&String::from_utf16(&words)?, true)
    } else {
        let utf8 = input.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&input);
        // With just @linker-arguments on the command line the target is
        // still unknown. rustc's MSVC file always has the UTF-16 BOM above.
        let windows = windows && path.file_name() != Some(OsStr::new("linker-arguments"));
        split(std::str::from_utf8(utf8)?, windows)
    }
}

fn expand_into(
    args: &[OsString],
    windows: bool,
    stack: &mut Vec<PathBuf>,
    budget: &mut usize,
    out: &mut Vec<OsString>,
) -> Result<()> {
    for arg in args {
        if let Some(name) = arg
            .to_str()
            .and_then(|a| a.strip_prefix('@'))
            .filter(|s| !s.is_empty())
        {
            let file = Path::new(name);
            if file.is_file() {
                let full = file.canonicalize()?;
                ensure!(
                    stack.len() < MAX_DEPTH && !stack.contains(&full),
                    "recursive response file {name:?}"
                );
                stack.push(full);
                let nested = read(file, windows, budget)
                    .with_context(|| format!("reading response file {name:?}"))?;
                expand_into(&nested, windows, stack, budget, out)?;
                stack.pop();
                continue;
            }
        }
        out.push(arg.clone());
    }
    Ok(())
}

pub fn expand(args: &[OsString], windows: bool) -> Result<Vec<OsString>> {
    let mut out = Vec::new();
    let mut budget = MAX_BYTES;
    expand_into(args, windows, &mut vec![], &mut budget, &mut out)?;
    Ok(out)
}

fn quote(arg: &OsStr, windows: bool, dst: &mut String) -> Result<()> {
    let text = arg
        .to_str()
        .context("cannot encode non-Unicode argument in response file")?;
    dst.push('"');
    let mut slashes = 0;
    for c in text.chars() {
        if c == '\\' && windows {
            slashes += 1;
            continue;
        }
        dst.extend(std::iter::repeat_n('\\', slashes));
        if c == '"' || c == '\\' {
            dst.extend(std::iter::repeat_n('\\', slashes + 1));
        }
        slashes = 0;
        dst.push(c);
    }
    dst.extend(std::iter::repeat_n('\\', slashes * 2));
    dst.push_str("\"\n");
    Ok(())
}

pub fn needs_file(args: &[OsString], zig: bool) -> bool {
    let size = args.iter().map(|arg| arg.len() + 3).sum::<usize>();
    // The generated zigcc.bat runs through cmd.exe, with an 8191 character
    // limit including the wrapper's own command and target arguments.
    size > if !cfg!(windows) {
        512 * 1024
    } else if zig {
        6000
    } else {
        24_000
    }
}

pub fn attach(
    cmd: &mut Command,
    args: &[OsString],
    windows: bool,
    zig: bool,
    dir: &Path,
) -> Result<()> {
    // cargo-zigbuild applies its Rust argument translations only to this
    // filename, with one backslash-escaped argument per line.
    let file = dir.join(if zig { "linker-arguments" } else { "link.rsp" });
    let mut text = String::new();
    for arg in args {
        if zig && !windows {
            let arg = arg
                .to_str()
                .context("non-Unicode argument to cargo-zigbuild")?;
            ensure!(
                !arg.contains(['\r', '\n']),
                "newline in cargo-zigbuild argument"
            );
            for c in arg.chars() {
                if matches!(c, '\\' | ' ') {
                    text.push('\\');
                }
                text.push(c);
            }
            text.push('\n');
        } else {
            quote(arg, windows, &mut text)?;
        }
    }
    let data = if windows {
        std::iter::once(0xfeffu16)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect()
    } else {
        text.into_bytes()
    };
    fs::write(&file, data)?;
    let mut arg = OsString::from("@");
    arg.push(file);
    cmd.arg(arg);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_grammars_round_trip() {
        let args = [
            "",
            "中文 空格",
            "don't",
            r"C:\path\a.lib",
            "a\"b",
            "a\\\"b",
            "a \\",
            "\\\\",
            "\t",
        ];
        for windows in [true, false] {
            let mut text = String::new();
            for s in args {
                quote(OsStr::new(s), windows, &mut text).unwrap();
            }
            assert_eq!(split(&text, windows).unwrap(), args);
        }
        assert_eq!(split(r"foo\ bar 'a b'", false).unwrap(), ["foo bar", "a b"]);
        assert_eq!(
            split(r#"/out:"a b.exe" "C:\bin\a b.obj""#, true).unwrap(),
            ["/out:a b.exe", r"C:\bin\a b.obj"]
        );
    }

    #[test]
    fn zigbuild_receives_rustc_response_syntax_even_on_a_windows_host() {
        let dir = crate::temp::tempdir().unwrap();
        let mut cmd = Command::new("zigcc");
        let args: Vec<OsString> = [
            r"C:\Rust tools\lib\rustlib\aarch64-unknown-linux-gnu\lib\libstd.rlib",
            "-lgcc_s",
            "-Wl,--as-needed",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        attach(&mut cmd, &args, false, true, dir.path()).unwrap();
        let path = dir.path().join("linker-arguments");
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text.lines().next().unwrap(),
            r"C:\\Rust\ tools\\lib\\rustlib\\aarch64-unknown-linux-gnu\\lib\\libstd.rlib"
        );
        let file = cmd.get_args().next().unwrap().to_owned();
        assert_eq!(expand(&[file], true).unwrap(), args);
        if cfg!(windows) {
            let long = [OsString::from("x".repeat(9000))];
            assert!(needs_file(&long, true));
            assert!(!needs_file(&long, false));
        }
    }

    #[test]
    fn recursion_is_bounded() {
        let dir = crate::temp::tempdir().unwrap();
        let file = dir.path().join("loop.rsp");
        let mut arg = OsString::from("@");
        arg.push(file.as_os_str());
        let mut s = String::new();
        quote(&arg, false, &mut s).unwrap();
        fs::write(file, s).unwrap();
        assert!(
            expand(&[arg], false)
                .unwrap_err()
                .to_string()
                .contains("recursive")
        );
    }
}
