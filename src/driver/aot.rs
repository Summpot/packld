//! AotAnywhere invokes a Zig executable directly, including a second COFF
//! link when it needs flags that zig cc cannot forward.
use crate::config::Flavor;
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    path::Path,
    process::Command,
};

fn link_flavor(tool: &OsStr, args: &[OsString]) -> Option<Flavor> {
    match tool.to_str()? {
        "lld-link" => Some(Flavor::Msvc),
        "cc" => {
            // The Windows task replays the verbose link line after cc exits.
            // Its inputs must still exist then, so stage only the final pass.
            let replay = args.iter().any(|arg| arg == "-v")
                && args.iter().any(|arg| {
                    matches!(
                        arg.to_str(),
                        Some("--target=x86_64-windows-gnu" | "--target=aarch64-windows-gnu")
                    )
                });
            (!replay).then_some(Flavor::Cc)
        }
        _ => None,
    }
}

pub(super) enum Invocation {
    Default,
    Forward(Command),
    Link(Command, Flavor),
}

pub(super) fn invocation(argv0: &OsStr, args: &mut Vec<OsString>) -> Result<Invocation> {
    if Path::new(argv0).file_stem() != Some(OsStr::new("packld-zig")) {
        return Ok(Invocation::Default);
    }
    let file = env::current_exe()?.with_file_name("zig.path");
    let path = fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let path = path
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n']);
    ensure!(
        !path.is_empty() && !path.contains(['\r', '\n']),
        "invalid Zig path in {}",
        file.display()
    );
    let mut cmd = Command::new(path);
    if let Some(flavor) = args.first().and_then(|tool| link_flavor(tool, args)) {
        cmd.arg(args.remove(0));
        Ok(Invocation::Link(cmd, flavor))
    } else {
        cmd.args(args);
        Ok(Invocation::Forward(cmd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_only_the_final_zig_link() {
        let cc = OsStr::new("cc");
        for arch in ["x86_64", "aarch64"] {
            let target = OsString::from(format!("--target={arch}-windows-gnu"));
            assert_eq!(
                link_flavor(cc, std::slice::from_ref(&target)),
                Some(Flavor::Cc)
            );
            assert_eq!(link_flavor(cc, &[target, "-v".into()]), None);
        }
        assert_eq!(
            link_flavor(cc, &["--target=aarch64-linux-gnu".into(), "-v".into()]),
            Some(Flavor::Cc)
        );
        assert_eq!(link_flavor(OsStr::new("lld-link"), &[]), Some(Flavor::Msvc));
        assert_eq!(link_flavor(OsStr::new("version"), &[]), None);
    }
}
