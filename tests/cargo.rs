use std::{
    env, fs,
    path::Path,
    process::{Command, Output},
};

const PACKLD: &str = env!("CARGO_BIN_EXE_packld");

#[cfg(windows)]
#[path = "support/mingw.rs"]
mod mingw;

fn copy_sources(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let dest = if name == "Cargo.toml.in" {
            dst.join("Cargo.toml")
        } else {
            dst.join(&name)
        };
        if entry.file_type().unwrap().is_dir() {
            if name != "target" {
                copy_sources(&entry.path(), &dest);
            }
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn run(cmd: &mut Command) -> Output {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{cmd:?} exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn workspace_cargo(root: &Path, target: &str) -> Command {
    let mut paths = vec![Path::new(PACKLD).parent().unwrap().to_owned()];
    paths.extend(env::split_paths(&env::var_os("PATH").unwrap()));
    let mut cmd = Command::new(env!("CARGO"));
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("PACKLD_") {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(root)
        .env("PATH", env::join_paths(paths).unwrap())
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("CARGO_BUILD_BUILD_DIR", root.join("build"))
        .env("RUSTC_WRAPPER", "")
        .env("PACKLD_JOBS", "3")
        .env("PACKLD_TRACE", "1")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove(format!(
            "CARGO_TARGET_{}_LINKER",
            target.to_ascii_uppercase().replace('-', "_")
        ));
    cmd
}

fn test_workspace(codec: &str, profiles: &[&str]) {
    let dir = tempfile::Builder::new()
        .prefix("packld workspace ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    copy_sources(Path::new("tests/fixtures/workspace"), root);
    let version = run(Command::new("rustc").arg("-vV"));
    let version = String::from_utf8(version.stdout).unwrap();
    let host = version
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .unwrap();
    let target = env::var("PACKLD_TEST_TARGET").unwrap_or_else(|_| host.to_owned());
    let mut artifacts = root.join("target");
    if target != host {
        artifacts.push(&target);
    }
    fs::create_dir(root.join(".cargo")).unwrap();
    fs::write(
        root.join(".cargo/config.toml"),
        format!("[target.{target}]\nlinker = \"packld\"\n"),
    )
    .unwrap();
    let cargo = |args: &[&str]| {
        let mut cmd = workspace_cargo(root, &target);
        cmd.arg("--offline")
            .args(args)
            .env("PACKLD_ALGORITHM", codec);
        if target != host {
            cmd.arg("--target").arg(&target);
        }
        run(&mut cmd)
    };
    let first = cargo(&["build", "--workspace"]);
    let trace = String::from_utf8_lossy(&first.stderr);
    assert!(
        trace.lines().any(|s| s.contains("assets=1 ")
            && s.contains("members=")
            && !s.contains("members=0 ")),
        "no archived data compressed\n{trace}"
    );
    let out = cargo(&["run", "-p", "fixture_app", "--quiet"]);
    let answer = String::from_utf8(out.stdout).unwrap();
    let expected: u64 = answer
        .trim()
        .strip_prefix("verified ")
        .unwrap()
        .parse()
        .unwrap();
    let dll = artifacts
        .join("debug")
        .join(libloading::library_filename("bridge"));
    // The fixture exports check_catalog with a fixed C ABI and has no parameters.
    unsafe {
        let lib = libloading::Library::new(dll).unwrap();
        let read = lib
            .get::<unsafe extern "C" fn() -> u64>(b"check_catalog")
            .unwrap();
        assert_eq!(read(), expected);
    }
    cargo(&["test", "--workspace", "--all-targets"]);
    #[cfg(windows)]
    if target.ends_with("-windows-gnu") || target.ends_with("-windows-gnullvm") {
        mingw::exercise(root, &target, codec);
    }
    for profile in profiles {
        let out = cargo(&["run", "-p", "fixture_app", "--profile", profile]);
        assert_eq!(out.stdout, answer.as_bytes());
        let messages = String::from_utf8_lossy(&out.stderr);
        assert!(
            messages.contains("assets=1"),
            "missing packed {profile} data\n{messages}"
        );
    }
}

#[test]
fn workspace_proc_macro_cdylib_tests_and_lto() {
    test_workspace("zstd", &["thin", "fat"]);
}

#[test]
fn misa77_workspace() {
    test_workspace("misa77", &[]);
}

// CI runs the cross-linked binaries on an Arm64 host. Local tests can
// use qemu-aarch64 when its loader supports non-writable zero-fill segments.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn stage_arm64(binary: &Path, name: &str) -> bool {
    let Some(dir) = env::var_os("PACKLD_TEST_ARM64_DIR") else {
        return false;
    };
    fs::create_dir_all(&dir).unwrap();
    fs::copy(binary, Path::new(&dir).join(name)).unwrap();
    true
}

#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
#[test]
#[ignore = "requires the aarch64-unknown-linux-musl target"]
fn cross_linkers_rust_only() {
    let root = tempfile::tempdir().unwrap();
    let sysroot = run(Command::new("rustc").args(["--print", "sysroot"]));
    let bin = Path::new(String::from_utf8(sysroot.stdout).unwrap().trim()).join("bin");
    let output = root.path().join("app");
    let mut cmd = Command::new(bin.join(format!("rustc{}", env::consts::EXE_SUFFIX)));
    cmd.args(["tests/fixtures/plain.rs", "--edition=2024", "-Cdebuginfo=2"])
        .args(["--target", "aarch64-unknown-linux-musl"])
        .arg(format!("-Clinker={PACKLD}"))
        .arg("-o")
        .arg(&output)
        .env("PATH", &bin)
        .env_remove("CC_aarch64_unknown_linux_musl")
        .env_remove("CC_aarch64-unknown-linux-musl")
        .env_remove("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER");
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("PACKLD_") {
            cmd.env_remove(key);
        }
    }
    let link = run(cmd.env("PACKLD_TRACE", "1"));
    let trace = String::from_utf8_lossy(&link.stderr);
    assert!(
        trace.contains("rust-lld") && trace.contains("assets=1 dwarf=0"),
        "{trace}"
    );
    #[cfg(target_os = "linux")]
    if !stage_arm64(&output, "rust-lld-musl") {
        assert_eq!(
            run(Command::new("qemu-aarch64").arg(output)).stdout,
            b"524289 123\n"
        );
    }
}

#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
#[test]
#[ignore = "requires the cross targets and tools installed by the cross-link CI step"]
fn cross_linkers() {
    #[cfg(target_os = "linux")]
    let cases = [
        (
            "build",
            "aarch64-unknown-linux-gnu",
            "aarch64-linux-gnu-gcc",
        ),
        ("build", "aarch64-unknown-linux-musl", "clang"),
        (
            "zigbuild",
            "aarch64-unknown-linux-gnu.2.28",
            "zigcc-aarch64-unknown-linux-gnu.2.28",
        ),
        (
            "zigbuild",
            "aarch64-unknown-linux-musl",
            "zigcc-aarch64-unknown-linux-musl",
        ),
    ];
    #[cfg(windows)]
    let cases = [
        (
            "zigbuild",
            "x86_64-pc-windows-gnu",
            "zigcc-x86_64-pc-windows-gnu",
        ),
        (
            "zigbuild",
            "x86_64-pc-windows-gnullvm",
            "zigcc-x86_64-pc-windows-gnullvm",
        ),
    ];
    for (method, target, backend) in cases {
        let dir = tempfile::Builder::new()
            .prefix("packld cross ")
            .tempdir()
            .unwrap();
        let root = dir.path();
        copy_sources(Path::new("tests/fixtures/workspace"), root);
        fs::create_dir(root.join(".cargo")).unwrap();
        let triple = target.split('.').next().unwrap();
        let printed = run(Command::new(PACKLD).arg("--packld-cargo-config"));
        let mut config = String::from_utf8(printed.stdout).unwrap();
        if cfg!(windows) {
            // Exceed cmd.exe's command line limit using existing search directories.
            let search = format!(r#""-Clink-arg=-L{}", "#, "./".repeat(40)).repeat(112);
            config.push_str(&format!("\n[target.{triple}]\nrustflags = [{search}]\n"));
        }
        fs::write(root.join(".cargo/config.toml"), config).unwrap();
        let mut cmd = workspace_cargo(root, triple);
        cmd.args([
            method,
            "--offline",
            "--release",
            "--target",
            target,
            "-p",
            "fixture_app",
        ])
        .env_remove("SOURCE_DATE_EPOCH")
        .env_remove(format!("CC_{}", triple.replace('-', "_")))
        .env_remove(format!("CC_{triple}"));
        #[cfg(windows)]
        cmd.args(["-p", "bridge"]);
        let build = run(&mut cmd);
        let trace = String::from_utf8_lossy(&build.stderr);
        assert!(
            trace
                .lines()
                .any(|s| s.contains(backend) && s.contains("members=1 assets=1 ")),
            "{trace}"
        );
        let output = root.join("target").join(triple).join("release");
        #[cfg(target_os = "linux")]
        let app = {
            let binary = output.join("fixture_app");
            if stage_arm64(&binary, &format!("{method}-{triple}")) {
                continue;
            }
            run(Command::new("qemu-aarch64")
                .args(["-L", "/usr/aarch64-linux-gnu"])
                .arg(binary))
        };
        #[cfg(windows)]
        let app = run(&mut Command::new(output.join("fixture_app.exe")));
        let answer = String::from_utf8(app.stdout).unwrap();
        assert!(answer.starts_with("verified "), "{answer}");
        #[cfg(windows)]
        {
            let dll = output.join("bridge.dll");
            let bytes = fs::read(&dll).unwrap();
            let pe = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;
            assert_eq!(&bytes[pe + 8..pe + 12], &[0; 4]);
            // The fixture exposes one C ABI function returning a u64.
            unsafe {
                let lib = libloading::Library::new(dll).unwrap();
                let read = lib
                    .get::<unsafe extern "C" fn() -> u64>(b"check_catalog")
                    .unwrap();
                assert_eq!(format!("verified {}", read()), answer.trim());
                assert!(lib.get::<*const ()>(b"packld_decode_v1").is_err());
            }
        }
    }
}
