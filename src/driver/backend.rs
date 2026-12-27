use crate::{
    args::{self, Plan},
    config::{Config, Flavor},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    path::Path,
    process::Command,
};

fn installed(name: &str) -> Option<Command> {
    let program = format!("{name}{}", env::consts::EXE_SUFFIX);
    env::split_paths(&env::var_os("PATH")?)
        .any(|dir| dir.join(&program).is_file())
        .then(|| Command::new(program))
}

fn zig_wrapper(program: &OsStr) -> bool {
    Path::new(program)
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|s| s.starts_with("zigcc-") || s.starts_with("zigcxx-"))
}

pub(super) fn is_zig(cmd: &Command) -> bool {
    zig_wrapper(cmd.get_program())
        || Path::new(cmd.get_program()).file_stem() == Some(OsStr::new("cargo-zigbuild"))
}

fn target_cc(triple: &str, get: impl Fn(&str) -> Option<OsString>) -> Option<OsString> {
    let key = triple.replace('-', "_");
    // A rustflags linker override leaves cargo-zigbuild's original driver
    // in the target linker variable. An explicit linker override leaves CC.
    get(&format!("CARGO_TARGET_{}_LINKER", key.to_ascii_uppercase()))
        .filter(|p| zig_wrapper(p))
        .or_else(|| get(&format!("CC_{triple}")).filter(|p| !p.is_empty()))
        .or_else(|| get(&format!("CC_{key}")).filter(|p| !p.is_empty()))
}

fn is_clang(program: &OsStr) -> bool {
    let Some(name) = Path::new(program).file_stem().and_then(OsStr::to_str) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    let (driver, version) = name.split_once('-').unwrap_or((&name, ""));
    matches!(driver, "clang" | "clang++") && version.bytes().all(|b| b.is_ascii_digit())
}

fn explicit_target(args: &[OsString]) -> bool {
    args.iter()
        .filter_map(|s| s.to_str())
        .any(|s| matches!(s, "-target" | "--target") || s.starts_with("--target="))
}

fn explicit_linker(args: &[OsString]) -> bool {
    args.iter()
        .filter_map(|s| s.to_str())
        .any(|s| s.starts_with("-fuse-ld=") || s.starts_with("--ld-path=") || s == "--ld-path")
}

// rustc's self-contained static musl link supplies every startup object and
// library. Only bypass the compiler driver for its known argument subset.
fn musl_ld_args(args: &[OsString]) -> Option<Vec<OsString>> {
    if !args.iter().any(|s| s == "-nodefaultlibs")
        || !args.iter().any(|s| s == "-static" || s == "-static-pie")
    {
        return None;
    }
    let mut out = Vec::with_capacity(args.len());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str()? {
            "-nostartfiles" | "-nodefaultlibs" | "-m64" | "-no-pie" | "-fuse-ld=lld" => {}
            "-static-pie" => out.extend(
                ["-static", "-pie", "--no-dynamic-linker", "-z", "text"].map(OsString::from),
            ),
            "-o" | "-L" | "-l" => out.extend([arg.clone(), args.next()?.clone()]),
            "-Xlinker" => out.push(args.next()?.clone()),
            s if s.starts_with("-Wl,") => out.extend(s[4..].split(',').map(OsString::from)),
            s if s == "-static"
                || s.starts_with("-L")
                || s.starts_with("-l")
                || !s.starts_with('-') =>
            {
                out.push(arg.clone())
            }
            _ => return None,
        }
    }
    Some(out)
}

// Resolve the self-contained fallback before indexing inputs for staging.
pub(super) fn rust_linker(
    plan: &mut Plan,
    config: &Config,
    args: &mut Vec<OsString>,
) -> Option<Command> {
    if plan.query || config.real.is_some() {
        return None;
    }
    let cmd = if plan.musl_crt && config.flavor.is_none() {
        let triple = plan.triple?;
        let prefix = triple.replace("-unknown", "");
        if explicit_target(args)
            || target_cc(triple, |name| env::var_os(name)).is_some()
            || installed(&format!("{prefix}-gcc")).is_some()
            || (installed("clang").is_some() && installed("ld.lld").is_some())
        {
            return None;
        }
        let cmd = installed("ld.lld").or_else(|| installed("rust-lld"))?;
        *args = musl_ld_args(args)?;
        *plan = Plan::parse(args, Flavor::Ld, config);
        cmd
    } else if plan.flavor == Flavor::Ld && args.first().is_some_and(|s| s == "-flavor") {
        installed("ld.lld").or_else(|| installed("rust-lld"))?
    } else {
        return None;
    };
    Some(cmd)
}

fn is_link_frontend(program: &OsStr) -> bool {
    matches!(
        args::unversioned_stem(program).as_str(),
        "link" | "mold-link" | "lld-link" | "radlink"
    )
}

pub(super) fn command(
    plan: &Plan,
    config: &Config,
    bitcode: bool,
    lib_alias: bool,
    args: &mut Vec<OsString>,
) -> Command {
    if plan.flavor == Flavor::Msvc {
        let arch = if plan.arm { "aarch64" } else { "x86_64" };
        let tool = find_msvc_tools::find_tool(arch, if lib_alias { "lib.exe" } else { "link.exe" });
        let cmd = if config.real.is_none()
            && !bitcode
            && let Some(msvc) = &tool
        {
            msvc.to_command()
        } else {
            let mut cmd = Command::new(
                config
                    .real
                    .as_deref()
                    .unwrap_or_else(|| OsStr::new("lld-link")),
            );
            if let Some(msvc) = tool {
                for (key, value) in msvc.env() {
                    if config.real.is_some() && key == "LIB" && env::var_os("LIB").is_some() {
                        continue;
                    }
                    cmd.env(key, value);
                }
            }
            cmd
        };
        if lib_alias
            && is_link_frontend(cmd.get_program())
            && !args.first().is_some_and(|s| {
                s.to_str().is_some_and(|a| {
                    a.strip_prefix(['/', '-'])
                        .is_some_and(|k| k.eq_ignore_ascii_case("lib"))
                })
            })
        {
            args.insert(0, OsString::from("/lib"));
        }
        return cmd;
    }
    if let Some(real) = &config.real {
        if cfg!(windows) && real == "ld.lld" {
            return Command::new("ld.lld.exe");
        }
        return Command::new(real);
    }
    let arch = if plan.arm { "aarch64" } else { "x86_64" };
    let same_cpu = arch == env::consts::ARCH;
    let native_linux = cfg!(target_os = "linux") && same_cpu;
    let triple = plan.triple.filter(|t| {
        t.starts_with(arch) && t.contains("-windows-") == plan.mingw && !t.ends_with("-msvc")
    });
    let musl = triple.is_some_and(|t| t.ends_with("-musl"));
    let abi = if musl { "musl" } else { "gnu" };
    let prefix = if plan.mingw {
        format!("{arch}-w64-mingw32")
    } else {
        format!("{arch}-linux-{abi}")
    };
    if plan.flavor == Flavor::Ld {
        let lld = args.first().is_some_and(|s| s == "-flavor");
        if lld || plan.mingw || bitcode || !native_linux {
            if !lld
                && !bitcode
                && !plan.mingw
                && let Some(ld) = installed(&format!("{prefix}-ld"))
            {
                return ld;
            }
            return installed("ld.lld")
                .or_else(|| installed("rust-lld"))
                .unwrap_or_else(|| Command::new(format!("ld.lld{}", env::consts::EXE_SUFFIX)));
        }
        return Command::new("ld");
    }
    let explicit_target = explicit_target(args);
    let cross = plan.mingw || !native_linux || musl;
    let clang = |mut cmd: Command, args: &mut Vec<OsString>| {
        if !explicit_target && plan.mingw {
            cmd.arg(format!("--target={arch}-w64-windows-gnu"));
        } else if !explicit_target && cross {
            cmd.arg(format!("--target={prefix}"));
        }
        if (bitcode || (cross && !plan.mingw)) && !explicit_linker(args) {
            cmd.arg("-fuse-ld=lld");
        }
        // Clang ignores -no-pie for a static link and warns on stderr.
        if plan.musl_crt && !config.disabled && args.iter().any(|s| s == "-static") {
            args.retain(|s| s != "-no-pie");
        }
        cmd
    };
    if let Some(cc) = triple.and_then(|t| target_cc(t, |name| env::var_os(name))) {
        return if is_clang(&cc) {
            clang(Command::new(cc), args)
        } else {
            Command::new(cc)
        };
    }
    if !explicit_target && cross {
        if triple.is_some_and(|t| t.ends_with("-gnullvm"))
            && let Some(cc) = installed(&format!("{prefix}-clang"))
        {
            return cc;
        }
        if (!bitcode || plan.mingw)
            && let Some(cc) = installed(&format!("{prefix}-gcc"))
        {
            return cc;
        }
        if plan.mingw
            && cfg!(windows)
            && same_cpu
            && let Some(cc) = installed("gcc")
        {
            return cc;
        }
        if plan.musl_crt
            && let Some(cmd) = installed("clang")
        {
            return clang(cmd, args);
        }
        // Use cargo-zigbuild's rustc argument translation for ordinary
        // cross builds without a matching GCC installation.
        if triple.is_some()
            && let Some(mut cmd) = installed("cargo-zigbuild")
        {
            let target = if plan.mingw {
                format!("{arch}-windows-gnu")
            } else {
                prefix
            };
            cmd.args([
                "zig",
                "cc",
                "--",
                "-g",
                "-fno-sanitize=all",
                "-target",
                &target,
            ]);
            return cmd;
        }
    }
    if explicit_target || plan.mingw || !native_linux || bitcode {
        return clang(Command::new("clang"), args);
    }
    Command::new("cc")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_musl_link_requires_static_rustc_arguments() {
        let mut args = [
            "-m64",
            "-nostartfiles",
            "a b.o",
            "-Wl,-z,relro,-z,now",
            "-L",
            "dir",
            "-Xlinker",
            "--gc-sections",
            "-lc",
            "-o",
            "app",
            "-nodefaultlibs",
        ]
        .map(OsString::from)
        .to_vec();
        assert!(musl_ld_args(&args).is_none());
        args.push("-static-pie".into());
        assert_eq!(
            musl_ld_args(&args).unwrap(),
            [
                "a b.o",
                "-z",
                "relro",
                "-z",
                "now",
                "-L",
                "dir",
                "--gc-sections",
                "-lc",
                "-o",
                "app",
                "-static",
                "-pie",
                "--no-dynamic-linker",
                "-z",
                "text"
            ]
        );
        args.push("-fsanitize=address".into());
        assert!(musl_ld_args(&args).is_none());
        for flag in ["-fuse-ld=mold", "-fuse-ld=wild", "--ld-path=wild"] {
            let mut custom = args[..args.len() - 1].to_vec();
            custom.push(flag.into());
            assert!(musl_ld_args(&custom).is_none(), "{flag}");
        }
    }

    #[test]
    fn explicit_linker_flags_prevent_forcing_lld() {
        for flag in [
            "-fuse-ld=mold",
            "-fuse-ld=wild",
            "-fuse-ld=gold",
            "--ld-path=/usr/bin/wild",
        ] {
            assert!(explicit_linker(&[OsString::from(flag)]), "{flag}");
        }
        assert!(explicit_linker(&[
            OsString::from("--ld-path"),
            OsString::from("/usr/bin/wild"),
        ]));
        assert!(!explicit_linker(&[
            OsString::from("-Wl,-z,relro"),
            OsString::from("-o"),
            OsString::from("app"),
        ]));
    }

    #[test]
    fn only_generic_clang_drivers_need_a_target() {
        for name in [
            "clang",
            "/usr/bin/clang-18",
            "LLVM/bin/clang.exe",
            "clang++",
        ] {
            assert!(is_clang(OsStr::new(name)));
        }
        for name in [
            "aarch64-w64-mingw32-clang",
            "clang-cl",
            "zigcc-aarch64-linux-gnu.sh",
        ] {
            assert!(!is_clang(OsStr::new(name)));
        }
    }

    #[test]
    fn only_the_matching_target_compiler_is_used() {
        let vars = [
            (
                "CC_aarch64_unknown_linux_gnu",
                "/opt/tools dir/aarch64-linux-gnu-gcc",
            ),
            ("CC_aarch64-unknown-linux-musl", "musl-gcc"),
            ("CC_aarch64_unknown_linux_musl", "other"),
            ("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER", "packld"),
            ("CC", "cc"),
        ];
        let get = |key: &str| {
            vars.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| OsString::from(v))
        };
        assert_eq!(
            target_cc("aarch64-unknown-linux-gnu", get).unwrap(),
            vars[0].1
        );
        assert_eq!(
            target_cc("aarch64-unknown-linux-musl", get).unwrap(),
            "musl-gcc"
        );
        assert!(target_cc("x86_64-unknown-linux-gnu", get).is_none());
    }

    #[test]
    fn lib_alias_prepends_lib_flag_only_for_link_frontends() {
        let mut cfg = Config {
            real: Some(OsString::from("mold-link.exe")),
            flavor: None,
            code: crate::config::Code::Auto,
            bcj: crate::config::Bcj::Auto,
            shuffle: true,
            data: crate::config::Data::Auto,
            min_bytes: None,
            jobs: 1,
            decode_jobs: 1,
            code_prefix: 0,
            deterministic: true,
            trace: false,
            disabled: false,
        };
        let mut args = vec![OsString::from("/out:a.lib"), OsString::from("a.obj")];
        let plan = Plan::parse(&args, Flavor::Msvc, &cfg);
        let cmd = command(&plan, &cfg, false, true, &mut args);
        assert_eq!(cmd.get_program(), "mold-link.exe");
        assert_eq!(args[0], "/lib");

        cfg.real = Some(OsString::from("mold-lib.exe"));
        let mut args = vec![OsString::from("/out:a.lib"), OsString::from("a.obj")];
        let cmd = command(&plan, &cfg, false, true, &mut args);
        assert_eq!(cmd.get_program(), "mold-lib.exe");
        assert_eq!(args[0], "/out:a.lib");
    }

    #[test]
    fn zigbuild_keeps_the_wrappers_selected_by_cargo() {
        let target = "x86_64-unknown-linux-gnu";
        let wrapper = "/tool chain/zigcc-x86_64-unknown-linux-gnu.2.28-ffff.sh";
        for (linker, cc) in [(wrapper, "other-cc"), ("packld.exe", wrapper)] {
            let found = target_cc(target, |name| match name {
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER" => Some(linker.into()),
                "CC_x86_64_unknown_linux_gnu" => Some(cc.into()),
                _ => None,
            })
            .unwrap();
            assert_eq!(found, wrapper);
            assert!(is_zig(&Command::new(found)));
        }
    }
}
