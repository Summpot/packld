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
    let mut paths = vec![Path::new(PACKLD).parent().unwrap().to_owned()];
    paths.extend(env::split_paths(&env::var_os("PATH").unwrap()));
    let path = env::join_paths(paths).unwrap();
    let cargo = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO"));
        for (key, _) in env::vars_os() {
            if key.to_string_lossy().starts_with("PACKLD_") {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(root)
            .arg("--offline")
            .args(args)
            .env("PATH", &path)
            .env("CARGO_TARGET_DIR", root.join("target"))
            .env("CARGO_BUILD_BUILD_DIR", root.join("build"))
            .env("RUSTC_WRAPPER", "")
            .env("PACKLD_ALGORITHM", codec)
            .env("PACKLD_JOBS", "3")
            .env("PACKLD_TRACE", "1")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove(format!(
                "CARGO_TARGET_{}_LINKER",
                target.to_uppercase().replace('-', "_")
            ));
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
