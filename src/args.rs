use crate::config::{Code, Config, Data, Flavor};
use crate::pack::Policy;
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub struct Input {
    pub index: usize,
    pub separate_name: bool,
    pub path: PathBuf,
    pub prefix: String,
}

pub struct Plan {
    pub inputs: Vec<Input>,
    pub output: PathBuf,
    pub policy: Policy,
    pub flavor: Flavor,
    pub triple: Option<&'static str>,
    pub musl_crt: bool,
    pub mingw: bool,
    pub arm: bool,
    pub query: bool,
    pub plugin: bool,
    pub implicit_output: bool,
}

fn msvc_option(s: &str) -> Option<String> {
    s.strip_prefix(['-', '/']).map(str::to_ascii_lowercase)
}

fn unversioned(name: &str) -> &str {
    name.rsplit_once('-')
        .filter(|(_, version)| !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
        .map_or(name, |(base, _)| base)
}

fn msvc_backend(name: &str) -> bool {
    matches!(
        unversioned(name),
        "lld-link"
            | "link"
            | "lib"
            | "radlink"
            | "mold-link"
            | "mold-lib"
            | "packld-link"
            | "packld-lib"
    )
}

fn raw_backend(name: &str) -> bool {
    let base = unversioned(name);
    matches!(
        base,
        "ld" | "ld.bfd"
            | "ld.gold"
            | "ld.lld"
            | "ld.mold"
            | "ld.wild"
            | "ld.packld"
            | "packld-ld"
            | "packld-mingw"
            | "mingw"
            | "rust-lld"
            | "lld"
            | "mold"
            | "wild"
    ) || base.ends_with("-ld")
        || base.ends_with("-ld.bfd")
        || base.ends_with("-ld.gold")
        || base.ends_with("-ld.lld")
        || base.ends_with("-ld.mold")
        || base.ends_with("-ld.wild")
        || base.ends_with("-ld.packld")
}

pub fn stem(path: &OsStr) -> String {
    let name = Path::new(path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

pub fn unversioned_stem(path: &OsStr) -> String {
    let name = stem(path);
    unversioned(&name).to_owned()
}

pub fn is_lib_alias(argv0: &OsStr) -> bool {
    matches!(stem(argv0).as_str(), "lib" | "packld-lib")
}

pub fn apply_argv0_target(argv0: &OsStr, plan: &mut Plan) {
    let name = stem(argv0);
    let base = unversioned(&name);
    if matches!(base, "mingw" | "packld-mingw") {
        plan.mingw = true;
    } else if let Some(prefix) = base
        .strip_suffix("-ld.packld")
        .or_else(|| base.strip_suffix("-ld"))
    {
        if prefix.contains("-mingw32") || prefix.contains("-windows-") {
            plan.mingw = true;
        } else if prefix.contains("-linux-") {
            plan.mingw = false;
        }
        if prefix.starts_with("aarch64-") || prefix.starts_with("arm64-") {
            plan.arm = true;
        } else if prefix.starts_with("x86_64-") {
            plan.arm = false;
        }
    }
}

pub fn infer(argv0: &OsStr, args: &[OsString], config: &Config) -> Flavor {
    if let Some(flavor) = config.flavor {
        return flavor;
    }
    let program = stem(argv0);
    if msvc_backend(&program) {
        return Flavor::Msvc;
    }
    if raw_backend(&program) {
        return Flavor::Ld;
    }
    let backend = config.real.as_deref().map(stem).unwrap_or_default();
    if msvc_backend(&backend) {
        return Flavor::Msvc;
    }
    if args.iter().filter_map(|s| s.to_str()).any(|s| {
        msvc_option(s).is_some_and(|k| {
            [
                "out:",
                "libpath:",
                "machine:",
                "defaultlib:",
                "pdb:",
                "subsystem:",
                "implib:",
            ]
            .iter()
            .any(|p| k.starts_with(p))
                || matches!(k.as_str(), "nologo" | "dll" | "debug" | "lib" | "ltcg")
        })
    }) || args.windows(2).any(|w| w[0] == "-flavor" && w[1] == "link")
    {
        return Flavor::Msvc;
    }
    if raw_backend(&backend) {
        return Flavor::Ld;
    }
    if !backend.is_empty() {
        return Flavor::Cc;
    }
    if args.iter().filter_map(|s| s.to_str()).any(|s| {
        matches!(
            s,
            "-m" | "-dynamic-linker"
                | "--dynamic-linker"
                | "-plugin"
                | "--start-group"
                | "-flavor"
                | "--as-needed"
        ) || s.starts_with("--hash-style=")
            || s.starts_with("-plugin-opt=")
            || s.starts_with("--build-id")
    }) {
        return Flavor::Ld;
    }
    if cfg!(all(windows, target_env = "msvc"))
        && !args.iter().filter_map(|s| s.to_str()).any(|s| {
            s == "-o"
                || s.starts_with("-Wl,")
                || s.starts_with("-f")
                || s.starts_with("-L")
                || s.starts_with("-m")
        })
    {
        return Flavor::Msvc;
    }
    Flavor::Cc
}

/// A compiler driver passes each field of a -Wl list as one ld argument.
/// Split lists containing library paths or inputs so each can be replaced
/// independently while retaining its position inside groups and state changes.
pub fn expand_linker_lists(args: Vec<OsString>) -> Vec<OsString> {
    let mut expanded = Vec::with_capacity(args.len());
    for arg in args {
        if let Some(body) = arg.to_str().and_then(|arg| arg.strip_prefix("-Wl,"))
            && body.contains(',')
            && body.split(',').any(|s| {
                s.starts_with("-L")
                    || s.starts_with("-l")
                    || s.starts_with("--library")
                    || input_path(OsStr::new(s))
            })
        {
            expanded.extend(body.split(',').map(|s| OsString::from(format!("-Wl,{s}"))));
        } else {
            expanded.push(arg);
        }
    }
    expanded
}

fn operand(arg: &OsStr) -> &OsStr {
    arg.to_str()
        .and_then(|s| s.strip_prefix("-Wl,"))
        .filter(|s| !s.contains(','))
        .map_or(arg, OsStr::new)
}

fn custom_init(option: &str) -> bool {
    matches!(option.split('=').next(), Some("-init" | "--init"))
}

// The .NET 8 SDK emits g_requiredCpuFeatures with default visibility but
// localizes it in the library's version script. Only accept the SDK's
// explicit export list followed by a catch-all local clause.
fn local_cpu_features(args: &[OsString]) -> bool {
    let mut scripts = args
        .iter()
        .filter_map(|arg| operand(arg).to_str()?.strip_prefix("--version-script="));
    let Some(script) = scripts.next() else {
        return false;
    };
    if scripts.next().is_some() || !script.ends_with(".exports") {
        return false;
    }
    let Ok(script) = std::fs::read_to_string(script) else {
        return false;
    };
    let Some(exports) = script
        .trim()
        .strip_prefix("V1.0 {")
        .and_then(|s| s.strip_suffix("};"))
        .and_then(|s| s.trim().strip_suffix("local: *;"))
        .and_then(|s| s.trim().strip_prefix("global:"))
    else {
        return false;
    };
    exports.split(';').map(str::trim).all(|name| {
        name != "g_requiredCpuFeatures"
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn library_dirs(args: &[OsString], msvc: bool) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let Some(s) = operand(arg).to_str() else {
            continue;
        };
        if msvc && msvc_option(s).is_some_and(|v| v.starts_with("libpath:")) {
            paths.push(PathBuf::from(&s[9..]));
        } else if !msvc && (s == "-L" || s == "--library-path") {
            if let Some(next) = it.next() {
                paths.push(operand(next).into());
            }
        } else if !msvc
            && let Some(path) = s
                .strip_prefix("-L")
                .or_else(|| s.strip_prefix("--library-path="))
        {
            paths.push(path.into());
        }
    }
    paths
}

fn resolve_library(dirs: &[PathBuf], lib: &str, only_static: bool, mingw: bool) -> Option<PathBuf> {
    // The compiler may repeat these libraries during an archive rescan.
    // Runtime helpers and CRT tables can be read before constructors execute.
    if matches!(
        lib,
        "gcc"
            | "gcc_s"
            | "gcc_eh"
            | "c"
            | "c_nonshared"
            | "m"
            | "mvec"
            | "pthread"
            | "dl"
            | "rt"
            | "unwind"
            | "stdc++"
            | "c++"
            | "c++abi"
            | "atomic"
            | "msvcrt"
            | "ucrt"
            | "mingw32"
            | "mingwex"
            | "winpthread"
    ) || lib.starts_with("clang_rt.")
    {
        return None;
    }
    for dir in dirs {
        if let Some(file) = lib.strip_prefix(':') {
            let path = dir.join(file);
            if path.is_file() {
                return Some(path);
            }
            continue;
        }
        if !only_static {
            let dynamic = if mingw {
                vec![
                    format!("lib{lib}.dll.a"),
                    format!("{lib}.dll.a"),
                    format!("{lib}.dll"),
                    format!("lib{lib}.dll"),
                ]
            } else {
                vec![format!("lib{lib}.so")]
            };
            if dynamic.iter().any(|name| dir.join(name).is_file()) {
                return None;
            }
        }
        let path = dir.join(format!("lib{lib}.a"));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn input_path(arg: &OsStr) -> bool {
    Path::new(arg)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            ["o", "obj", "a", "lib", "rlib", "bc", "lo"]
                .iter()
                .any(|v| ext.eq_ignore_ascii_case(v))
        })
}

fn supported_triple(name: &str) -> Option<&'static str> {
    Some(match name {
        "x86_64-unknown-linux-gnu" | "x86_64-linux-gnu" => "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu" | "aarch64-linux-gnu" => "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl" | "x86_64-linux-musl" => "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl" | "aarch64-linux-musl" => "aarch64-unknown-linux-musl",
        "x86_64-pc-windows-gnu" | "x86_64-w64-mingw32" => "x86_64-pc-windows-gnu",
        "x86_64-pc-windows-gnullvm" => "x86_64-pc-windows-gnullvm",
        "aarch64-pc-windows-gnullvm" | "aarch64-w64-mingw32" => "aarch64-pc-windows-gnullvm",
        "x86_64-pc-windows-msvc" => "x86_64-pc-windows-msvc",
        "aarch64-pc-windows-msvc" => "aarch64-pc-windows-msvc",
        _ => return None,
    })
}

fn rustlib_target(arg: &str) -> Option<&'static str> {
    // Ignore host tools under rustlib/<host>/bin and unrelated output paths.
    let (_, path) = arg.rsplit_once("rustlib")?;
    let mut path = path.strip_prefix(['/', '\\'])?.split(['/', '\\']);
    let triple = supported_triple(path.next()?)?;
    (path.next()? == "lib").then_some(triple)
}

fn target_hints(args: &[OsString], msvc: bool) -> (bool, bool, Option<&'static str>) {
    // A rustup sysroot often contains both the host and the target triple.
    // Prefer the innermost triple, then let explicit machine settings win.
    let mut arm = cfg!(target_arch = "aarch64");
    let mut mingw = !msvc && cfg!(windows);
    let mut explicit_arm = None;
    let mut explicit_mingw = None;
    let mut rustlib = None;
    let mut explicit = None;
    let mut target_operand = false;
    for arg in args {
        let s = arg.to_string_lossy().to_ascii_lowercase();
        if rustlib.is_none() {
            rustlib = rustlib_target(&s);
        }
        let a = s.rfind("aarch64-").max(s.rfind("arm64-"));
        let x = s.rfind("x86_64-");
        if a.is_some() || x.is_some() {
            arm = a > x;
        }
        let w = s.rfind("-windows-").max(s.rfind("-mingw32"));
        let l = s.rfind("-linux-");
        if w.is_some() || l.is_some() {
            mingw = w > l;
        }
        if target_operand || s.starts_with("--target=") {
            explicit = Some(supported_triple(s.trim_start_matches("--target=")));
            explicit_arm = Some(arm);
            explicit_mingw = Some(mingw);
        }
        target_operand = matches!(s.as_str(), "-target" | "--target");
        match s.as_str() {
            "aarch64linux" | "elf_x86_64" | "arm64pe" | "i386pep" => {
                explicit_arm = Some(matches!(s.as_str(), "aarch64linux" | "arm64pe"));
                explicit_mingw = Some(matches!(s.as_str(), "arm64pe" | "i386pep"));
            }
            "/machine:arm64" | "-machine:arm64" => explicit_arm = Some(true),
            "/machine:x64" | "-machine:x64" => explicit_arm = Some(false),
            _ => {}
        }
    }
    let triple = explicit.unwrap_or(rustlib);
    if let Some(triple) = triple {
        arm = triple.starts_with("aarch64-");
        mingw = triple.contains("-windows-");
    }
    (
        explicit_arm.unwrap_or(arm),
        !msvc && explicit_mingw.unwrap_or(mingw),
        triple,
    )
}

// rustc passes -nostartfiles because it supplies musl's standard startup
// objects itself. A bare -nostartfiles must still disable data restoration.
fn musl_startup(inputs: &[Input], triple: &str) -> bool {
    let suffix = Path::new("rustlib").join(triple).join("lib/self-contained");
    inputs.iter().any(|input| {
        let Some(dir) = input.path.parent().filter(|p| p.ends_with(&suffix)) else {
            return false;
        };
        let (begin, end) = match input.path.file_name().and_then(OsStr::to_str) {
            Some("crt1.o") => ("crtbegin.o", "crtend.o"),
            Some("rcrt1.o" | "Scrt1.o") => ("crtbeginS.o", "crtendS.o"),
            _ => return false,
        };
        ["crti.o", begin, end, "crtn.o"].iter().all(|name| {
            let path = dir.join(name);
            inputs.iter().any(|i| i.path == path)
        })
    })
}

impl Plan {
    pub fn parse(args: &[OsString], flavor: Flavor, config: &Config) -> Self {
        Self::parse_link(args, flavor, config, false)
    }

    pub fn parse_link(
        args: &[OsString],
        flavor: Flavor,
        config: &Config,
        aot_anywhere: bool,
    ) -> Self {
        let msvc = flavor == Flavor::Msvc;
        let mut data = config.data;
        let mut query = args.is_empty();
        let mut plugin = false;
        let mut shared = false;
        let (arm, mingw, triple) = target_hints(args, msvc);
        let mut no_startfiles = false;
        let mut output = PathBuf::from(if msvc { "" } else { "a.out" });
        let mut custom = false;
        let mut windows_gui = false;
        let mut windows_console = false;
        let mut crt_entry = None;
        let mut zero_entry = false;
        let mut inputs = Vec::new();
        let dirs = library_dirs(args, msvc);
        let mut only_static = false;
        let mut states = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let arg = if flavor == Flavor::Cc {
                operand(&args[i])
            } else {
                args[i].as_os_str()
            };
            let forwarded = arg != args[i];
            let s = arg.to_str().unwrap_or("");
            let mut prefix = String::new();
            let mut path = PathBuf::from(arg);
            let mut consider = input_path(arg);
            let mut separate_name = false;
            if msvc {
                if let Some(opt) = msvc_option(s) {
                    if opt.starts_with("out:") {
                        output = PathBuf::from(&s[5..]);
                        consider = false;
                    } else if opt.starts_with("wholearchive:") {
                        prefix = s[..14].to_string();
                        path = PathBuf::from(&s[14..]);
                        consider = input_path(path.as_os_str());
                    } else if opt.contains(':') || !path.is_file() {
                        consider = false;
                    }
                    if matches!(opt.as_str(), "lib" | "?" | "help" | "dump") {
                        query = true;
                    }
                    if opt == "dll" {
                        shared = true;
                    }
                    if let Some(subsystem) = opt.strip_prefix("subsystem:") {
                        let name = subsystem.split(',').next();
                        windows_gui = name == Some("windows");
                        windows_console = name == Some("console");
                    }
                    if opt.starts_with("entry:") {
                        // The CRT symbol and section names are case sensitive.
                        if crt_entry.is_some() {
                            custom = true;
                        }
                        crt_entry = s.split_once(':').map(|(_, name)| name);
                    }
                    // Native AOT combines managed code and hydrated BSS without
                    // changing CRT initialization or the data restoration sections.
                    let custom_merge = opt.starts_with("merge:")
                        && !matches!(
                            s.split_once(':'),
                            Some((_, ".managedcode=.text" | "hydrated=.bss"))
                        );
                    if opt == "nodefaultlib"
                        || custom_merge
                        || opt.starts_with("align:")
                        || opt.starts_with("order:")
                        || opt == "noentry"
                        || opt == "driver"
                        || opt.starts_with("subsystem:native")
                    {
                        custom = true;
                    }
                }
                if consider
                    && !path.is_file()
                    && path
                        .extension()
                        .is_some_and(|v| v.eq_ignore_ascii_case("lib"))
                    && let Some(found) = dirs.iter().map(|d| d.join(&path)).find(|p| p.is_file())
                {
                    path = found;
                }
            } else {
                if s.starts_with('-') {
                    consider = false;
                }
                if s == "-o" || s == "--output" {
                    if let Some(next) = args.get(i + 1) {
                        output = operand(next).into();
                    }
                    i += 2;
                    continue;
                }
                if let Some(out) = s
                    .strip_prefix("--output=")
                    .or_else(|| s.strip_prefix("-o").filter(|s| !s.is_empty()))
                {
                    output = out.into();
                }
                if matches!(
                    s,
                    "--version"
                        | "--help"
                        | "-dumpmachine"
                        | "-dumpversion"
                        | "-print-search-dirs"
                        | "-###"
                ) || flavor == Flavor::Cc
                    && !forwarded
                    && matches!(s, "-c" | "-E" | "-S" | "-M" | "-MM")
                {
                    query = true;
                }
                if matches!(
                    s,
                    "-Xlinker"
                        | "-L"
                        | "--library-path"
                        | "-m"
                        | "-B"
                        | "-u"
                        | "-z"
                        | "--sysroot"
                        | "--target"
                        | "-target"
                        | "--ld-path"
                        | "--dynamic-linker"
                        | "-dynamic-linker"
                        | "-Map"
                        | "-rpath"
                        | "-rpath-link"
                        | "-plugin"
                        | "-plugin-opt"
                        | "-flavor"
                ) {
                    if s == "-plugin" {
                        plugin = true;
                    }
                    if s == "-Xlinker"
                        && let Some(next) = args.get(i + 1).and_then(|x| x.to_str())
                    {
                        if matches!(next, "-r" | "--relocatable" | "-e" | "--entry" | "--script")
                            || custom_init(next)
                            || next.starts_with("-T")
                            || next.starts_with("--entry=")
                            || next.starts_with("--script=")
                        {
                            custom = true;
                        }
                        if matches!(next, "-shared" | "--shared" | "-dll") {
                            shared = true;
                        }
                    }
                    i += 2;
                    continue;
                }
                // Native AOT explicitly requests an ELF library with no process entry.
                if matches!(s, "-Wl,-e,0x0" | "-e0x0") {
                    custom |= zero_entry;
                    zero_entry = true;
                    i += 1;
                    continue;
                }
                for opt in s.strip_prefix("-Wl,").unwrap_or(s).split(',') {
                    match opt {
                        "-shared" | "--shared" | "-dll" => shared = true,
                        "-static" | "--static" | "-Bstatic" | "-dn" => only_static = true,
                        "-Bdynamic" | "-dy" => only_static = false,
                        "--push-state" => states.push(only_static),
                        "--pop-state" => {
                            if let Some(state) = states.pop() {
                                only_static = state;
                            }
                        }
                        "-nostartfiles" if flavor == Flavor::Cc && !forwarded => {
                            no_startfiles = true
                        }
                        "-nostdlib" | "-nostartfiles" | "-e" | "--entry" | "-r"
                        | "--relocatable" | "-Ur" | "--script" | "--oformat" => custom = true,
                        _ if custom_init(opt)
                            || opt.starts_with("-T")
                            || opt.starts_with("--script=")
                            || opt.starts_with("--entry=")
                            || opt.starts_with("--oformat=") =>
                        {
                            custom = true
                        }
                        _ if opt.starts_with("-flto") || opt.starts_with("-plugin-opt") => {
                            plugin = true
                        }
                        _ => {}
                    }
                }
                let lib = if matches!(s, "-l" | "--library") {
                    separate_name = true;
                    args.get(i + 1).and_then(|a| operand(a).to_str())
                } else {
                    s.strip_prefix("-l")
                        .or_else(|| s.strip_prefix("--library="))
                };
                if let Some(lib) = lib.filter(|s| !s.is_empty())
                    && let Some(found) = resolve_library(&dirs, lib, only_static, mingw)
                {
                    path = found;
                    consider = input_path(path.as_os_str());
                }
            }
            if consider && path.is_file() {
                inputs.push(Input {
                    index: i,
                    separate_name,
                    path,
                    prefix,
                });
            }
            i += 1 + usize::from(separate_name);
        }
        let musl_crt = no_startfiles
            && !shared
            && triple.is_some_and(|t| t.ends_with("-linux-musl") && musl_startup(&inputs, t));
        custom |= no_startfiles && !musl_crt;
        let standard_startup = match crt_entry {
            None => true,
            Some("mainCRTStartup") => windows_gui && !shared,
            Some("wmainCRTStartup") => (windows_gui || windows_console) && !shared,
            _ => false,
        };
        let has_object = |name: &str| {
            inputs
                .iter()
                .any(|input| input.path.file_name() == Some(OsStr::new(name)))
        };
        // AotAnywhere's Windows task passes MSVC objects and archives to
        // LLD even in its single-pass zig cc mode. GNU archive roots would
        // force references to symbols in unselected library members.
        let msvc_inputs = msvc || (aot_anywhere && mingw);
        let native_aot = !custom
            && standard_startup
            && if msvc_inputs {
                // Older SDKs include DllMain in the runtime library.
                let runtime =
                    has_object("Runtime.WorkstationGC.lib") || has_object("Runtime.ServerGC.lib");
                if shared {
                    has_object("bootstrapperdll.obj") && (has_object("dllmain.obj") || runtime)
                } else {
                    has_object("bootstrapper.obj") && runtime
                }
            } else {
                flavor == Flavor::Cc
                    && !mingw
                    && if shared {
                        // AotAnywhere removes the SDK's null entry flag before zig cc.
                        (zero_entry || aot_anywhere) && has_object("libbootstrapperdll.o")
                    } else {
                        !zero_entry && has_object("libbootstrapper.o")
                    }
            };
        if custom || !standard_startup || (zero_entry && !native_aot) {
            data = Data::Off;
        }
        let implicit_output = msvc && output.as_os_str().is_empty();
        if implicit_output {
            let base = inputs
                .iter()
                .find_map(|i| {
                    let ext = i.path.extension()?;
                    (ext.eq_ignore_ascii_case("o") || ext.eq_ignore_ascii_case("obj"))
                        .then(|| i.path.file_name())
                        .flatten()
                })
                .unwrap_or_else(|| OsStr::new("a"));
            output = Path::new(base).with_extension(if shared { "dll" } else { "exe" });
        }
        // PE packing can encode small tables together in the linked image.
        let eager_pe = msvc_inputs && !shared && config.code != Code::Off;
        let policy = Policy {
            shuffle: config.shuffle,
            data,
            shared,
            native_aot,
            local_cpu_features: native_aot && shared && !msvc && local_cpu_features(args),
            min_bytes: config.min_bytes.unwrap_or(128 * 1024),
            group_readonly: config.min_bytes.is_none() && data == Data::Auto && !eager_pe,
            gnu: !msvc_inputs,
            input_index: 0,
            member_offset: 0,
        };
        Self {
            inputs,
            output,
            policy,
            flavor,
            triple,
            musl_crt,
            mingw,
            arm,
            query,
            plugin,
            implicit_output,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn config() -> Config {
        Config {
            real: None,
            flavor: None,
            bcj: crate::config::Bcj::Auto,
            shuffle: true,
            code: Code::Auto,
            data: Data::Auto,
            jobs: 1,
            decode_jobs: 1,
            code_prefix: 0,
            min_bytes: Some(4096),
            trace: false,
            deterministic: true,
            disabled: false,
        }
    }

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn target_architecture_and_flavor_follow_the_destination() {
        let sysroot =
            r"C:\rustup\stable-x86_64-pc-windows-msvc\lib\rustlib\aarch64-pc-windows-msvc\lib";
        let msvc = Some("aarch64-pc-windows-msvc");
        assert_eq!(target_hints(&args(&[sysroot]), true), (true, false, msvc));
        assert_eq!(
            target_hints(&args(&["/MACHINE:x64", sysroot]), true),
            (false, false, msvc)
        );
        assert_eq!(
            target_hints(&args(&["-m", "arm64pe", "x86_64-pc-linux-gnu"]), false),
            (true, true, None)
        );
        assert_eq!(
            target_hints(
                &args(&[
                    "--target=aarch64-unknown-linux-gnu",
                    "x86_64-pc-windows-gnu"
                ]),
                false
            ),
            (true, false, Some("aarch64-unknown-linux-gnu"))
        );
        for (list, expected) in [
            (&["-o", "app", "-Wl,--as-needed"][..], Flavor::Cc),
            (&["-m", "elf_x86_64", "--as-needed"], Flavor::Ld),
            (&["-flavor", "link", "/out:app.exe"], Flavor::Msvc),
            (&["-flavor", "gnu", "-o", "elf"], Flavor::Ld),
        ] {
            assert_eq!(
                infer(OsStr::new("packld"), &args(list), &config()),
                expected
            );
        }
        for (real, expected) in [
            ("mold", Flavor::Ld),
            ("/usr/bin/ld.mold", Flavor::Ld),
            ("wild", Flavor::Ld),
            ("/usr/local/bin/ld.wild", Flavor::Ld),
            ("ld.lld-19", Flavor::Ld),
            ("/usr/bin/lld-20", Flavor::Ld),
            ("aarch64-linux-gnu-ld.bfd", Flavor::Ld),
            ("aarch64-linux-gnu-ld.gold", Flavor::Ld),
            ("aarch64-linux-gnu-ld.lld-19", Flavor::Ld),
            ("aarch64-linux-gnu-ld.mold", Flavor::Ld),
            ("aarch64-linux-gnu-ld.wild", Flavor::Ld),
            ("lld-link", Flavor::Msvc),
            ("lld-link-19", Flavor::Msvc),
            ("mold-link", Flavor::Msvc),
            ("mold-lib.exe", Flavor::Msvc),
            ("packld-link.exe", Flavor::Msvc),
            ("packld-lib", Flavor::Msvc),
            ("lib.exe", Flavor::Msvc),
            (r"C:\tools\radlink.exe", Flavor::Msvc),
            ("clang", Flavor::Cc),
            ("clang-19", Flavor::Cc),
            ("gcc-14", Flavor::Cc),
        ] {
            let mut cfg = config();
            cfg.real = Some(OsString::from(real));
            assert_eq!(
                infer(OsStr::new("packld"), &args(&["-o", "app"]), &cfg),
                expected,
                "{real}"
            );
        }
        for (argv0, expected) in [
            ("link", Flavor::Msvc),
            ("link.exe", Flavor::Msvc),
            ("lib", Flavor::Msvc),
            ("packld-link", Flavor::Msvc),
            ("packld-link.exe", Flavor::Msvc),
            ("packld-lib", Flavor::Msvc),
            ("packld-lib.exe", Flavor::Msvc),
            ("ld.packld", Flavor::Ld),
            ("packld-ld", Flavor::Ld),
            ("packld-mingw", Flavor::Ld),
            ("mingw.exe", Flavor::Ld),
            ("x86_64-w64-mingw32-ld", Flavor::Ld),
            ("aarch64-linux-gnu-ld.packld", Flavor::Ld),
        ] {
            let mut cfg = config();
            // Explicit argv0 frontend aliases win over PACKLD_REAL_LINKER.
            cfg.real = Some(OsString::from(if expected == Flavor::Ld {
                "mold-link.exe"
            } else {
                "mold.exe"
            }));
            assert_eq!(
                infer(OsStr::new(argv0), &args(&[]), &cfg),
                expected,
                "{argv0}"
            );
            cfg.flavor = Some(Flavor::Cc);
            assert_eq!(infer(OsStr::new(argv0), &args(&[]), &cfg), Flavor::Cc);
        }
        assert!(is_lib_alias(OsStr::new("lib.exe")));
        assert!(is_lib_alias(OsStr::new(r"C:\bin\packld-lib.exe")));
        assert!(!is_lib_alias(OsStr::new("packld-link.exe")));
        for (argv0, arm, mingw) in [
            ("mingw", cfg!(target_arch = "aarch64"), true),
            ("packld-mingw.exe", cfg!(target_arch = "aarch64"), true),
            ("x86_64-w64-mingw32-ld", false, true),
            ("aarch64-w64-mingw32-ld.packld", true, true),
            ("x86_64-linux-gnu-ld", false, false),
            ("aarch64-linux-gnu-ld.packld", true, false),
        ] {
            let mut plan = Plan::parse(&args(&[]), Flavor::Ld, &config());
            apply_argv0_target(OsStr::new(argv0), &mut plan);
            assert_eq!((plan.arm, plan.mingw), (arm, mingw), "{argv0}");
        }
    }

    #[test]
    fn target_sysroot_wins_over_host_tools_and_output_directories() {
        let lib = r"C:\stable-x86_64-pc-windows-msvc\lib\rustlib\aarch64-unknown-linux-musl\lib\libstd.rlib";
        let tools = "-B/usr/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld";
        assert_eq!(
            target_hints(
                &args(&[tools, lib, "-o", "x86_64-pc-windows-gnu/app"]),
                false
            ),
            (true, false, Some("aarch64-unknown-linux-musl"))
        );
        for flag in ["-target", "--target"] {
            assert_eq!(
                target_hints(&args(&[flag, "x86_64-linux-gnu", lib]), false),
                (false, false, Some("x86_64-unknown-linux-gnu"))
            );
        }
        assert_eq!(rustlib_target(tools), None);
        assert_eq!(rustlib_target("/rustlib/aarch64-linux-android/lib"), None);
        assert_eq!(
            rustlib_target("-L/foo/rustlib/aarch64-pc-windows-gnullvm/lib"),
            Some("aarch64-pc-windows-gnullvm")
        );
    }

    #[test]
    fn self_contained_musl_requires_the_standard_crt_and_entry() {
        let root = crate::temp::tempdir().unwrap();
        let dir = root
            .path()
            .join("rustlib/aarch64-unknown-linux-musl/lib/self-contained");
        fs::create_dir_all(&dir).unwrap();
        let policy = |args: &[OsString]| Plan::parse(args, Flavor::Cc, &config()).policy.data;
        for (start, begin, end) in [
            ("crt1.o", "crtbegin.o", "crtend.o"),
            ("rcrt1.o", "crtbeginS.o", "crtendS.o"),
            ("Scrt1.o", "crtbeginS.o", "crtendS.o"),
        ] {
            let mut objects = args(&["-nostartfiles", "-nodefaultlibs", "-lc"]);
            for name in [start, "crti.o", begin, end, "crtn.o"] {
                let file = dir.join(name);
                fs::write(&file, []).unwrap();
                objects.push(file.into_os_string());
            }
            assert_eq!(policy(&objects), Data::Auto);
            for opt in [
                "-nostdlib",
                "-shared",
                "-Wl,--entry=custom",
                "-Wl,-T,script.ld",
                "--target=aarch64-unknown-linux-gnu",
            ] {
                objects.push(opt.into());
                assert_eq!(policy(&objects), Data::Off, "{opt}");
                objects.pop();
            }
            for i in 3..objects.len() {
                let mut missing = objects.clone();
                missing.remove(i);
                assert_eq!(policy(&missing), Data::Off);
            }
        }
    }

    #[test]
    fn preserve_library_search_and_push_pop_state() {
        let dir = crate::temp::tempdir().unwrap();
        for name in [
            "libboth.a",
            "libboth.so",
            "libboth.dll.a",
            "libonly.a",
            "libgcc.a",
        ] {
            fs::write(dir.path().join(name), []).unwrap();
        }
        let mut argv = args(&["-L"]);
        argv.push(dir.path().into());
        argv.extend(args(&[
            "-lgcc",
            "-lboth",
            "-Wl,--push-state,-Bstatic",
            "-l",
            "both",
            "-Wl,--pop-state",
            "-lboth",
            "--library=only",
            "-l:libonly.a",
            "-o",
            "output.a",
        ]));
        let plan = Plan::parse(&argv, Flavor::Cc, &config());
        assert_eq!(plan.output, Path::new("output.a"));
        assert_eq!(plan.inputs.len(), 3);
        assert_eq!(plan.inputs[0].index, 5);
        assert!(plan.inputs[0].separate_name);
        assert_eq!(plan.inputs[0].path, dir.path().join("libboth.a"));
        assert!(!plan.inputs[1].separate_name);
        assert_eq!(plan.inputs[2].path, dir.path().join("libonly.a"));
    }

    #[test]
    fn compiler_forwarded_libraries_keep_their_group_order() {
        let dir = crate::temp::tempdir().unwrap();
        let archive = dir.path().join("libexample.a");
        fs::write(&archive, []).unwrap();
        let forwarded = format!(
            "-Wl,--start-group,-L,{},-l,example,{},--end-group",
            dir.path().display(),
            archive.display()
        );
        let argv = expand_linker_lists(args(&["-Wl,-S", &forwarded]));
        let plan = Plan::parse(&argv, Flavor::Cc, &config());
        assert!(!plan.query);
        assert_eq!(plan.inputs.len(), 2);
        assert_eq!(plan.inputs[0].path, archive);
        assert_eq!(plan.inputs[0].index, 4);
        assert!(plan.inputs[0].separate_name);
        assert_eq!(plan.inputs[1].path, archive);
        assert_eq!(plan.inputs[1].index, 6);
        assert_eq!(argv[7], "-Wl,--end-group");
    }

    #[test]
    fn eager_pe_leaves_small_tables_for_the_image_pass() {
        let mut cfg = config();
        cfg.min_bytes = None;
        let policy =
            |cfg: &Config, argv: &[&str]| Plan::parse(&args(argv), Flavor::Msvc, cfg).policy;
        let eager = policy(&cfg, &[]);
        assert!(!eager.group_readonly);
        assert_eq!(eager.min_bytes, 128 * 1024);
        assert_eq!(eager.data, Data::Auto);
        assert!(policy(&cfg, &["/dll"]).group_readonly);
        assert!(Plan::parse(&[], Flavor::Cc, &cfg).policy.group_readonly);
        cfg.min_bytes = Some(16384);
        assert_eq!(policy(&cfg, &[]).min_bytes, 16384);
        cfg.min_bytes = None;
        cfg.code = Code::Off;
        assert!(policy(&cfg, &[]).group_readonly);
    }

    #[test]
    fn windows_gui_crt_startup_runs_data_initializers() {
        let gui = "/SUBSYSTEM:windows";
        let crt = "/ENTRY:mainCRTStartup";
        let policy = |argv: &[&str]| {
            Plan::parse(&args(argv), Flavor::Msvc, &config())
                .policy
                .data
        };
        assert_eq!(policy(&[gui, crt]), Data::Auto);
        assert_eq!(
            policy(&["-entry:mainCRTStartup", "-subsystem:WINDOWS,6.02"]),
            Data::Auto
        );
        assert_eq!(policy(&[crt]), Data::Off);
        assert_eq!(policy(&[gui, "/ENTRY:MainCRTStartup"]), Data::Off);
        for arg in [
            "/ENTRY:custom",
            "/NOENTRY",
            "/NODEFAULTLIB",
            "/DLL",
            "/MERGE:.x=.rdata",
        ] {
            assert_eq!(policy(&[gui, crt, arg]), Data::Off, "{arg}");
            assert_eq!(policy(&[arg, crt, gui]), Data::Off, "{arg}");
        }
    }

    #[test]
    fn native_aot_keeps_data_only_with_standard_crt_and_section_merges() {
        let policy = |argv: &[&str]| {
            Plan::parse(&args(argv), Flavor::Msvc, &config())
                .policy
                .data
        };
        let default_merges = ["/MERGE:.managedcode=.text", "/MERGE:hydrated=.bss"];
        for subsystem in ["/SUBSYSTEM:CONSOLE", "-subsystem:windows,6.02"] {
            let mut link = default_merges.to_vec();
            link.extend([
                subsystem,
                "/ENTRY:wmainCRTStartup",
                "/NODEFAULTLIB:libucrt.lib",
            ]);
            assert_eq!(policy(&link), Data::Auto);
            for opt in [
                "/DLL",
                "/NOENTRY",
                "/ENTRY:custom",
                "/MERGE:.rdata=.text",
                "/MERGE:hydrated=.data",
                "/MERGE:.ManagedCode=.text",
                "/NODEFAULTLIB",
            ] {
                link.push(opt);
                assert_eq!(policy(&link), Data::Off, "{opt}");
                link.pop();
            }
        }
        assert_eq!(
            policy(&["/DLL", default_merges[0], default_merges[1]]),
            Data::Auto
        );
        assert_eq!(policy(&["/ENTRY:wmainCRTStartup"]), Data::Off);
        assert_eq!(
            policy(&["/SUBSYSTEM:CONSOLE", "/ENTRY:WmainCRTStartup"]),
            Data::Off
        );
    }

    #[test]
    fn only_native_aot_library_bootstrappers_use_shared_code_compression() {
        let dir = crate::temp::tempdir().unwrap();
        let object = |name: &str| {
            let path = dir.path().join(name);
            fs::write(&path, []).unwrap();
            path.into_os_string()
        };
        let mut dll = args(&["/DLL"]);
        dll.push(object("bootstrapperdll.obj"));
        assert!(!Plan::parse(&dll, Flavor::Msvc, &config()).policy.native_aot);
        let mut legacy = dll.clone();
        legacy.push(object("Runtime.WorkstationGC.lib"));
        assert!(
            Plan::parse(&legacy, Flavor::Msvc, &config())
                .policy
                .native_aot
        );
        dll.push(object("dllmain.obj"));
        assert!(Plan::parse(&dll, Flavor::Msvc, &config()).policy.native_aot);
        dll.push("/NOENTRY".into());
        assert!(!Plan::parse(&dll, Flavor::Msvc, &config()).policy.native_aot);

        let mut linux = args(&["--target=x86_64-unknown-linux-gnu", "-shared", "-Wl,-e,0x0"]);
        let other = Plan::parse(&linux, Flavor::Cc, &config());
        assert!(!other.policy.native_aot);
        assert_eq!(other.policy.data, Data::Off);
        linux.push(object("libbootstrapperdll.o"));
        let library = Plan::parse(&linux, Flavor::Cc, &config());
        assert!(library.policy.native_aot);
        assert_eq!(library.policy.data, Data::Auto);
        let mut zig = args(&["--target=aarch64-linux-musl", "-shared"]);
        zig.push(object("libbootstrapperdll.o"));
        assert!(!Plan::parse(&zig, Flavor::Cc, &config()).policy.native_aot);
        assert!(
            Plan::parse_link(&zig, Flavor::Cc, &config(), true)
                .policy
                .native_aot
        );
        zig.push("-Wl,--init=custom".into());
        let custom = Plan::parse_link(&zig, Flavor::Cc, &config(), true);
        assert!(!custom.policy.native_aot);
        assert_eq!(custom.policy.data, Data::Off);

        let mut win = args(&["--target=x86_64-windows-gnu", "-shared"]);
        win.push(object("bootstrapperdll.obj"));
        win.push(object("Runtime.WorkstationGC.lib"));
        let single = Plan::parse_link(&win, Flavor::Cc, &config(), true);
        assert!(single.policy.native_aot && !single.policy.gnu);
        let mingw = Plan::parse(&win, Flavor::Cc, &config());
        assert!(!mingw.policy.native_aot && mingw.policy.gnu);
        let mut legacy = linux.clone();
        legacy[2] = "-Wl,-e0x0".into();
        assert!(
            Plan::parse(&legacy, Flavor::Cc, &config())
                .policy
                .native_aot
        );
        for extra in [
            &["-Wl,-init,custom"][..],
            &["-Wl,--init=custom"],
            &["-Xlinker", "-init=custom"],
            &["-Wl,-e,0x0"],
            &["-Wl,--entry=user"],
            &["-nostartfiles"],
        ] {
            let mut argv = linux.clone();
            argv.extend(args(extra));
            let plan = Plan::parse(&argv, Flavor::Cc, &config());
            assert!(!plan.policy.native_aot, "{extra:?}");
            assert_eq!(plan.policy.data, Data::Off, "{extra:?}");
        }
    }

    #[test]
    fn native_aot_cpu_features_must_be_private_in_the_final_library() {
        let dir = crate::temp::tempdir().unwrap();
        let bootstrap = dir.path().join("libbootstrapperdll.o");
        fs::write(&bootstrap, []).unwrap();
        let script = dir.path().join("library exports.exports");
        let option = format!("-Wl,--version-script={}", script.display());
        let mut link = args(&["--target=x86_64-linux-gnu", "-shared", "-Wl,-e0x0", &option]);
        link.push(bootstrap.into_os_string());
        let private = |link: &[OsString]| {
            Plan::parse(link, Flavor::Cc, &config())
                .policy
                .local_cpu_features
        };
        assert!(!private(&link));
        for (name, expected) in [
            ("verify_asset", true),
            ("g_requiredCpuFeatures", false),
            ("g_*", false),
            ("*", false),
        ] {
            fs::write(
                &script,
                format!("V1.0 {{\n global: _init; _fini;\n {name};\n local: *;\n}};\n"),
            )
            .unwrap();
            assert_eq!(private(&link), expected, "{name}");
        }
        fs::write(&script, "V1.0 { global: verify_asset; };").unwrap();
        assert!(!private(&link));
        fs::write(&script, "V1.0 { global: verify_asset; local: *; };").unwrap();
        link.push(option.into());
        assert!(!private(&link));
    }

    #[test]
    fn custom_entry_points_and_non_link_actions_do_not_get_a_runtime() {
        for opt in [
            "-nostdlib",
            "-nostartfiles",
            "-Wl,-e,start",
            "-Wl,-T,layout.ld",
            "-r",
            "--relocatable",
        ] {
            let plan = Plan::parse(&args(&[opt]), Flavor::Cc, &config());
            assert_eq!(plan.policy.data, Data::Off, "{opt}");
        }
        for opt in [
            "/NODEFAULTLIB",
            "/NOENTRY",
            "/ENTRY:Start",
            "/ALIGN:512",
            "/MERGE:.data=.text",
        ] {
            let plan = Plan::parse(&args(&[opt]), Flavor::Msvc, &config());
            assert_eq!(plan.policy.data, Data::Off, "{opt}");
        }
        assert!(Plan::parse(&args(&["-S"]), Flavor::Cc, &config()).query);
        assert!(!Plan::parse(&args(&["-S"]), Flavor::Ld, &config()).query);
    }
}
