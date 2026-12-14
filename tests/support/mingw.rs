use super::{PACKLD, run};
use std::{env, path::Path, process::Command};

/// Runs on a Windows host of the same architecture as the selected GNU target.
pub fn exercise(root: &Path, target: &str, codec: &str) {
    let arch = target.split('-').next().unwrap();
    let compiler = format!("{arch}-w64-mingw32-gcc");
    let cxx = format!("{arch}-w64-mingw32-g++");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c");
    let command = |name: &str| {
        let mut cmd = Command::new(name);
        cmd.current_dir(root);
        for (key, _) in env::vars_os() {
            if key.to_string_lossy().starts_with("PACKLD_") {
                cmd.env_remove(key);
            }
        }
        cmd.env("PACKLD_ALGORITHM", codec)
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_DATA", "marked");
        cmd
    };

    // MinGW may place trailing address relocations in the same .rdata
    // contribution as the Rust array. The linked pointers must remain valid.
    let link = run(command("rustc")
        .arg(source.with_file_name("plain.rs"))
        .args([
            "--edition=2024",
            "--target",
            target,
            "-Copt-level=2",
            "-Cstrip=symbols",
        ])
        .arg(format!("-Clinker={PACKLD}"))
        .args(["-o", "plain.exe"])
        .env_remove("PACKLD_DATA"));
    let trace = String::from_utf8_lossy(&link.stderr);
    assert!(trace.contains("assets=1 "), "{trace}");
    let plain = run(&mut Command::new(root.join("plain.exe")));
    assert_eq!(String::from_utf8_lossy(&plain.stdout).trim(), "524289 123");

    for name in ["asset", "tail", "unused"] {
        run(command(&compiler)
            .args(["-O2", "-ffunction-sections", "-fdata-sections", "-c"])
            .arg(source.join(format!("{name}.c")))
            .arg("-o")
            .arg(format!("{name}.o")));
    }
    run(command("llvm-ar").args(["rcs", "libassets.a", "asset.o", "unused.o", "tail.o"]));
    run(command(&cxx)
        .args(["-std=c++17", "-O2", "-c"])
        .arg(source.join("main.cpp"))
        .args(["-o", "main.o"]));
    let log = run(command(PACKLD).env("PACKLD_REAL_LINKER", &cxx).args([
        "-static",
        "main.o",
        "-Wl,--gc-sections,--start-group,-L.,-lassets,--end-group",
        "-o",
        "main.exe",
    ]));
    let log = String::from_utf8_lossy(&log.stderr);
    assert!(log.contains("members=1 assets=1"), "{log}");
    let cpp = run(&mut Command::new(root.join("main.exe")));
    assert_eq!(
        String::from_utf8_lossy(&cpp.stdout).replace('\r', ""),
        "threads\ndestructor\n"
    );

    let link = run(command(PACKLD).env("PACKLD_REAL_LINKER", &compiler).args([
        "-shared",
        "-Wl,--gc-sections",
        "asset.o",
        "-o",
        "catalog.dll",
    ]));
    assert!(String::from_utf8_lossy(&link.stderr).contains("assets=1 "));
    // The C fixture returns the address of its exported, fixed-size array.
    unsafe {
        let dll = libloading::Library::new(root.join("catalog.dll")).unwrap();
        let read = dll
            .get::<unsafe extern "C" fn() -> *const u8>(b"get_catalog")
            .unwrap();
        assert_eq!(
            std::slice::from_raw_parts(read(), 4),
            [0x71, 0x82, 0x93, 0xa4]
        );
        assert!(dll.get::<*const ()>(b"packld_decode_v1").is_err());
    }

    if target.ends_with("-gnullvm") {
        run(command(&compiler)
            .args(["-O2", "-flto=thin", "-c"])
            .arg(source.join("plugin.c"))
            .args(["-o", "plugin.o"]));
        let link = run(command("rustc")
            .arg(source.join("plugin.rs"))
            .args([
                "--edition=2024",
                "--target",
                target,
                "-Clinker-plugin-lto",
                "-Copt-level=2",
            ])
            .arg(format!("-Clinker={PACKLD}"))
            .args([
                "-Clink-arg=plugin.o",
                "-Clink-arg=libassets.a",
                "-o",
                "plugin.exe",
            ])
            .env("PACKLD_REAL_LINKER", &compiler));
        let trace = String::from_utf8_lossy(&link.stderr);
        assert!(
            trace.contains("bitcode=true") && trace.contains("assets=1 "),
            "{trace}"
        );
        let result = run(&mut Command::new(root.join("plugin.exe")));
        assert_eq!(String::from_utf8_lossy(&result.stdout).trim(), "ffi-lto");
    }
}
