use object::{Object, ObjectSection, ObjectSegment, SegmentFlags, elf, pe};
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[path = "support/decode.rs"]
mod decode;
#[path = "support/plz.rs"]
mod plz_cases;
#[path = "support/temp.rs"]
mod tempfile;

const PACKLD: &str = env!("CARGO_BIN_EXE_packld");
const MSVC: bool = cfg!(target_env = "msvc");

fn digest(bytes: &[u8]) -> (usize, u128) {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    (bytes.len(), hash)
}

fn fill_noise(bytes: &mut [u8]) {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for chunk in bytes.chunks_mut(8) {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
    }
}

fn program(cmd: impl AsRef<std::ffi::OsStr>, cwd: &Path) -> Command {
    let mut command = Command::new(cmd);
    if MSVC && matches!(command.get_program().to_str(), Some("clang" | "clang++")) {
        command.arg(format!("--target={}-pc-windows-msvc", env::consts::ARCH));
    }
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("PACKLD_") {
            command.env_remove(key);
        }
    }
    let mut paths = vec![Path::new(PACKLD).parent().unwrap().to_path_buf()];
    paths.extend(env::split_paths(&env::var_os("PATH").unwrap()));
    command
        .current_dir(cwd)
        .env("PATH", env::join_paths(paths).unwrap());
    if MSVC && let Some(tool) = find_msvc_tools::find_tool(env::consts::ARCH, "cl.exe") {
        for (k, v) in tool.env() {
            if k != "PATH" {
                command.env(k, v);
            }
        }
    }
    command
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    assert!(
        out.status.success(),
        "{cmd:?} ({})\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn exe(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}{}", env::consts::EXE_SUFFIX))
}

fn source(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/c")
        .join(file)
}

fn archive(root: &Path) -> PathBuf {
    for name in ["asset", "unused", "tail"] {
        run(program("clang", root)
            .args(["-O2", "-ffunction-sections", "-fdata-sections", "-c"])
            .arg(source(&format!("{name}.c")))
            .arg("-o")
            .arg(format!("{name}.o")));
    }
    let lib = root.join(if MSVC { "assets.lib" } else { "libassets.a" });
    if MSVC {
        run(program("llvm-lib", root).args(["/out:assets.lib", "asset.o", "unused.o", "tail.o"]));
    } else {
        run(program("ar", root).args(["rcs", "libassets.a", "asset.o", "unused.o", "tail.o"]));
    }
    lib
}

fn assert_native_format(bytes: &[u8]) {
    let file = object::File::parse(bytes).unwrap();
    let name = if cfg!(windows) {
        ".pkld"
    } else {
        "packld_assets"
    };
    let packed = file.section_by_name(name).expect("missing compressed data");
    assert!(packed.size() > 32);
    for segment in file.segments() {
        let wx = match segment.flags() {
            SegmentFlags::Elf { p_flags } => p_flags & elf::PF_W != 0 && p_flags & elf::PF_X != 0,
            SegmentFlags::Coff { characteristics } => {
                characteristics & pe::IMAGE_SCN_MEM_WRITE != 0
                    && characteristics & pe::IMAGE_SCN_MEM_EXECUTE != 0
            }
            _ => false,
        };
        assert!(!wx, "writable executable mapping");
    }
}

fn cxx(root: &Path, output: &Path) -> Command {
    let mut driver = program("clang++", root);
    if !MSVC {
        driver.arg("-pthread");
    }
    driver.arg("main.o");
    if MSVC {
        driver.arg("assets.lib");
    } else {
        driver.args(["-L.", "-lassets", "-Wl,--gc-sections"]);
    }
    driver.arg("-o").arg(output);
    driver
}

#[test]
fn plz_rejects_unsupported_algorithms() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value, expected) in [
        ("PACKLD_ALGORITHM", "zstd", "expects plz"),
        ("PACKLD_ALGORITHM", "misa77", "expects plz"),
    ] {
        let out = program(PACKLD, dir.path())
            .env(key, value)
            .output()
            .unwrap();
        assert!(!out.status.success());
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(message.contains(&format!("{key} {expected}")), "{message}");
    }
}

#[test]
fn unmodified_rust_static_and_native_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plain.rs");
    let build = |name: &str| {
        let mut cmd = program("rustc", root);
        cmd.arg(&source)
            .args(["--edition=2024", "-Copt-level=2", "-Cstrip=symbols", "-o"])
            .arg(exe(root, name));
        cmd
    };
    run(&mut build("native"));
    let native = exe(root, "native");
    let expected = run(&mut program(&native, root)).stdout;
    assert_eq!(String::from_utf8_lossy(&expected).trim(), "524289 123");
    for mode in ["default", "marked", "disabled", "threshold"] {
        let mut cmd = build(mode);
        cmd.arg(format!("-Clinker={PACKLD}"))
            .env("PACKLD_TRACE", "1");
        match mode {
            "marked" => {
                cmd.env("PACKLD_DATA", "marked");
            }
            "disabled" => {
                cmd.env("PACKLD_DISABLE", "1")
                    .env("PACKLD_ALGORITHM", "invalid");
            }
            "threshold" => {
                cmd.env("PACKLD_MIN_BYTES", "1048576");
            }
            _ => {}
        }
        let link = run(&mut cmd);
        let log = String::from_utf8_lossy(&link.stderr);
        let output = exe(root, mode);
        let bytes = fs::read(&output).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let access = |file: &Path| file.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(access(&output), access(&native), "{mode}");
        }
        if mode == "default" {
            assert!(log.contains("assets=1 "), "{log}");
            assert_native_format(&bytes);
            assert!(bytes.len() as u64 + 300_000 < native.metadata().unwrap().len());
        } else {
            assert!(log.contains("assets=0 "), "{log}");
            let file = object::File::parse(bytes.as_slice()).unwrap();
            for name in [".pkld", "packld_assets"] {
                assert!(file.section_by_name(name).is_none());
            }
        }
        assert_eq!(run(&mut program(&output, root)).stdout, expected);
    }
}

#[test]
fn fuse_ld_static_archive_cpp_and_reproducibility() {
    let dir = tempfile::Builder::new()
        .prefix("C++ archive ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let lib = archive(root);
    let original = fs::read(&lib).unwrap();
    run(program("clang++", root)
        .args(["-std=c++17", "-O2", "-c"])
        .arg(source("main.cpp"))
        .args(["-o", "main.o"]));
    let native = exe(root, "native");
    run(&mut cxx(root, &native));
    let expected = run(&mut program(&native, root)).stdout;
    assert_eq!(
        String::from_utf8_lossy(&expected).replace('\r', ""),
        "threads\ndestructor\n"
    );
    #[cfg(target_os = "linux")]
    std::os::unix::fs::symlink(PACKLD, root.join("ld.packld")).unwrap();
    let output = exe(root, "plz");
    let mut baseline = None;
    for workers in ["1", "4"] {
        let mut cmd = cxx(root, &output);
        cmd.env("PACKLD_JOBS", workers)
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_DATA", "marked")
            .env("PACKLD_TRACE", "1");
        if MSVC {
            cmd.arg("-fuse-ld=packld");
        } else if cfg!(target_os = "linux") && workers == "4" {
            cmd.arg(format!("-B{}/", root.display()))
                .arg("-fuse-ld=packld");
        } else {
            cmd.arg(format!("-fuse-ld={PACKLD}"))
                .env("PACKLD_FLAVOR", "ld");
        }
        let log = run(&mut cmd);
        let messages = String::from_utf8_lossy(&log.stderr);
        assert!(
            messages.contains("assets=1 ")
                && messages.contains("members=")
                && !messages.contains("members=0 "),
            "{messages}"
        );
        let bytes = fs::read(&output).unwrap();
        assert_native_format(&bytes);
        assert!((bytes.len() as u64) + 1_000_000 < native.metadata().unwrap().len());
        let hash = digest(&bytes);
        assert_eq!(*baseline.get_or_insert(hash), hash);
    }
    assert_eq!(run(&mut program(&output, root)).stdout, expected);
    assert_eq!(digest(&fs::read(&lib).unwrap()), digest(&original));
    assert!(!fs::read_dir(root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".packld-")
    }));
}

#[test]
fn readonly_sections_share_an_object_budget_only_in_auto_mode() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (obj, caller) in [("group.o", false), ("main.o", true)] {
        let mut cmd = program("clang", root);
        cmd.args(["-std=c11", "-O2", "-c"]);
        if caller {
            cmd.arg("-DGROUP_MAIN");
        }
        run(cmd.arg(source("group.c")).args(["-o", obj]));
    }
    run(program("clang", root)
        .args(["-O2", "-DUNUSED_MIB=9", "-c"])
        .arg(source("unused.c"))
        .args(["-o", "unused.o"]));
    let lib = if MSVC {
        run(program("llvm-lib", root).args(["/out:group.lib", "unused.o", "group.o"]));
        "group.lib"
    } else {
        run(program("ar", root).args(["rcs", "libgroup.a", "unused.o", "group.o"]));
        "libgroup.a"
    };
    let hash = || digest(&fs::read(root.join(lib)).unwrap());
    let original = hash();
    let output = exe(root, "tables");
    let build = |mode: &str, min: Option<&str>, jobs: &str, count: usize| {
        let mut cmd = program("clang", root);
        cmd.args(["main.o", lib, "-o"])
            .arg(&output)
            .env("PACKLD_CODE", "off")
            .env("PACKLD_DATA", mode)
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_JOBS", jobs)
            .env("PACKLD_TRACE", "1");
        if let Some(min) = min {
            cmd.env("PACKLD_MIN_BYTES", min);
        }
        if MSVC {
            cmd.arg("-fuse-ld=packld");
        } else {
            cmd.arg(format!("-fuse-ld={PACKLD}"))
                .env("PACKLD_FLAVOR", "ld");
        }
        let link = run(&mut cmd);
        let trace = String::from_utf8_lossy(&link.stderr);
        let members = usize::from(count != 0);
        assert!(
            trace.contains(&format!("members={members} assets={count} ")),
            "{trace}"
        );
        run(&mut program(&output, root));
        fs::read(&output).unwrap()
    };
    let baseline = build("off", None, "1", 0);
    assert_eq!(build("marked", None, "1", 0), baseline);
    assert_eq!(build("auto", Some("131072"), "1", 0), baseline);
    let single = build("auto", None, "1", 8);
    assert_native_format(&single);
    assert!(single.len() + 128 * 1024 < baseline.len());
    assert_eq!(digest(&single), digest(&build("auto", None, "4", 8)));
    assert_eq!(hash(), original);
}

#[cfg(target_env = "msvc")]
#[test]
fn gui_crt_restores_readonly_tables_with_internal_and_external_pointers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let src = source("table.c");
    for (obj, caller) in [("table.obj", false), ("consumer.obj", true)] {
        let mut cc = program("clang", root);
        cc.args(["-std=c11", "-O2", "-fno-data-sections", "-c"]);
        if caller {
            cc.arg("-DTABLE_MAIN");
        }
        run(cc.arg(&src).args(["-o", obj]));
    }
    run(program("llvm-lib", root).args(["/out:tables.lib", "table.obj"]));
    let lib = root.join("tables.lib");
    let original = fs::read(&lib).unwrap();
    let out = exe(root, "gui");
    let build = |data: &str, jobs: &str| {
        let log = run(program(PACKLD, root)
            .env("PACKLD_CODE", "off")
            .env("PACKLD_DATA", data)
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_JOBS", jobs)
            .args([
                "/nologo",
                "/subsystem:windows",
                "/entry:mainCRTStartup",
                "/defaultlib:libcmt",
                "/defaultlib:kernel32",
                "/out:gui.exe",
                "consumer.obj",
                "tables.lib",
            ]));
        let trace = String::from_utf8_lossy(&log.stderr);
        let count = usize::from(data == "auto");
        assert!(
            trace.contains(&format!("members={count} assets={count} ")),
            "{trace}"
        );
        run(&mut program(&out, root));
        fs::read(&out).unwrap()
    };
    let native_size = build("off", "1").len();
    assert_eq!(build("marked", "1").len(), native_size);
    let bytes = build("auto", "1");
    assert_native_format(&bytes);
    assert!(bytes.len() + 1_000_000 < native_size);
    assert_eq!(digest(&bytes), digest(&build("auto", "4")));
    assert_eq!(fs::read(lib).unwrap(), original);
}

#[cfg(any(target_os = "linux", target_env = "msvc"))]
#[test]
fn dense_fields_keep_native_absolute_and_site_relative_values() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (file, obj) in [("fields.S", "fields.o"), ("fields.c", "main.o")] {
        run(program("clang", root)
            .args(["-O2", "-c"])
            .arg(source(file))
            .args(["-o", obj]));
    }
    run(program("clang", root)
        .args(["-c", "-DLARGE_FIRST_GAP"])
        .arg(source("fields.S"))
        .args(["-o", "mixed.o"]));
    let input = fs::read(root.join("fields.o")).unwrap();
    let output = exe(root, "rows");
    let mut baseline = 0;
    for (mode, minimum, count, obj) in [
        ("off", None, 0, "fields.o"),
        ("marked", None, 0, "fields.o"),
        ("auto", Some("131072"), 1, "fields.o"),
        ("auto", None, 2, "fields.o"),
        ("auto", None, 2, "mixed.o"),
    ] {
        let mut cmd = program(PACKLD, root);
        cmd.env("PACKLD_TRACE", "1")
            .env("PACKLD_CODE", "off")
            .env("PACKLD_DATA", mode);
        if let Some(value) = minimum {
            cmd.env("PACKLD_MIN_BYTES", value);
        }
        if MSVC {
            cmd.args([
                "/nologo",
                "/subsystem:console",
                "/defaultlib:libcmt",
                "/defaultlib:kernel32",
                "/out:rows.exe",
            ]);
        } else {
            cmd.args([
                "-pie",
                "-Wl,-z,relro,-z,now,-z,text,--gc-sections",
                "-o",
                "rows",
            ]);
        }
        let link = run(cmd.args(["main.o", obj]));
        let log = String::from_utf8_lossy(&link.stderr);
        let bytes = fs::read(&output).unwrap();
        assert!(log.contains(&format!("assets={count} ")), "{log}");
        if count == 0 {
            if mode == "off" {
                baseline = bytes.len();
            }
            assert_eq!(bytes.len(), baseline);
            assert!(log.contains("fixups=0 "), "{log}");
        } else {
            let fixups = (if MSVC { 8192 } else { 6144 }) + (count - 1) * 3;
            assert!(log.contains(&format!("fixups={fixups} ")), "{log}");
            assert_native_format(&bytes);
            assert!(bytes.len() + 65536 < baseline, "{log}");
        }
        run(&mut program(&output, root));
    }
    assert_eq!(input, fs::read(root.join("fields.o")).unwrap());
}

#[cfg(any(target_os = "linux", target_env = "msvc"))]
#[test]
fn block_local_filters_round_trip_calls_and_embedded_data() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Keep enough ordinary padding to pack even with BCJ off.
    let mut calls = vec![0x90; 1 << 20];
    // At least four 256 KiB blocks per worker for the automatic PE path.
    let mut step = 0u32;
    while calls.len() < 2 << 20 {
        let pos = calls.len() as u32;
        if cfg!(target_arch = "aarch64") {
            let bl = 0x9400_0000 | ((pos / 4).wrapping_neg() & 0x03ff_ffff);
            calls.extend_from_slice(&bl.to_le_bytes());
        } else {
            // Vary spacing and targets like real x86-64 code so raw
            // displacements lack a fixed stride while normalized targets repeat.
            let target = ((step.wrapping_mul(7) ^ (step >> 3)) & 15) * 0x100;
            calls.push(0xe8);
            calls.extend_from_slice(&target.wrapping_sub(pos + 5).to_le_bytes());
            let pad = (step % 5) as usize;
            calls.extend_from_slice(&[0x50, 0x58, 0x51, 0x59][..pad]);
        }
        step += 1;
    }
    // Straddle vector boundaries with nested E8 bytes, invalid high
    // bytes and values that wrap at both ends of the signed 25-bit range.
    for (i, page) in calls[1 << 20..]
        .as_chunks_mut::<4096>()
        .0
        .iter_mut()
        .enumerate()
    {
        let offset = 60 + (i % 9);
        page[offset..offset + 20].copy_from_slice(&[
            0xe8, 0xe8, 0xe8, 0xe8, 0x7f, 0xe8, 0xff, 0xff, 0xff, 0, 0xe8, 0, 0, 0, 0xff, 0xe8,
            0xe8, 0xe8, 0xe8, 0xff,
        ]);
    }
    calls.extend_from_slice(&[0xe8; 4]);
    let hash = calls
        .iter()
        .fold(0u32, |h, &b| h.wrapping_mul(31).wrapping_add(b.into()));
    fs::write(root.join("branches.bin"), &calls).unwrap();
    // Include wraparound, more than one data block and an incomplete tile.
    let count = 262_144 + 4119;
    let numbers = (0u32..count)
        .flat_map(|i| i.wrapping_mul(0x9e37_79b9).to_le_bytes())
        .collect::<Vec<_>>();
    fs::write(root.join("numbers.bin"), numbers).unwrap();
    run(program("clang", root)
        .args(["-O2", "-c"])
        .arg(format!("-DBRANCH_HASH={hash}u"))
        .arg(format!("-DBRANCH_LEN={}", calls.len()))
        .arg(format!("-DNUMBER_LEN={count}"))
        .arg(source("branches.c"))
        .args(["-o", "branches.o"]));
    for (mode, jobs, filtered) in [
        ("auto", "8", true),
        ("auto", "1", true),
        ("on", "1", true),
        ("off", "8", false),
    ] {
        let mut cmd = program(PACKLD, root);
        cmd.env("PACKLD_TRACE", "1")
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_DECODE_JOBS", jobs)
            .env("PACKLD_SHUFFLE", if mode == "off" { "0" } else { "1" })
            .env("PACKLD_BCJ", mode);
        if MSVC {
            // Include the 64 KiB uniform table in the parallel batch.
            cmd.env("PACKLD_MIN_BYTES", "65536");
            cmd.args([
                "/nologo",
                "/guard:no",
                "/defaultlib:libcmt",
                "/defaultlib:kernel32",
                "/out:branches.exe",
            ]);
        } else {
            cmd.args(["-pie", "-Wl,-z,separate-code", "-o", "branches"]);
        }
        let log = run(cmd.arg("branches.o"));
        let trace = String::from_utf8_lossy(&log.stderr);
        for field in [
            "finder_ms=",
            "initial_parse_ms=",
            "reparse_ms=",
            "rans_emit_ms=",
            "bcj_trial_ms=",
            "shuffle_trial_ms=",
        ] {
            assert_eq!(trace.matches(field).count(), 2, "{trace}");
        }
        assert!(trace.contains("bcj_blocks="), "{trace}");
        assert!(trace.contains("shuffle_saved="), "{trace}");
        assert_eq!(trace.contains("shuffle_saved=0 "), mode == "off", "{trace}");
        if MSVC && jobs == "8" && mode == "auto" {
            assert!(trace.contains("parallel_assets=2 "), "{trace}");
        }
        assert_eq!(
            trace.contains("bcj_blocks=0 bcj_saved=0 "),
            !filtered,
            "{trace}"
        );
        run(&mut program(exe(root, "branches"), root));
    }
}

#[cfg(all(target_env = "msvc", target_arch = "x86_64"))]
#[test]
fn pe_zero_fill_preserves_rip_relative_bcj_window() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // One interposed asset would put every LEA beyond the signed 25-bit
    // window. Keep .text native so we can inspect the linker's displacements.
    fs::write(
        root.join("layout.s"),
        r#"
        .text
        .globl main
        main: xorl %eax, %eax
              retq
        .ascii "BCJprobe"
        .rept 64
        leaq near_data(%rip), %rax
        .endr
        .section .rdata,"dr"
        near_data: .long 42
        .section .packld,"dr"
        .fill 16777216,1,0x42
    "#,
    )
    .unwrap();
    run(program("clang", root).args(["-c", "layout.s", "-o", "layout.obj"]));
    let link = find_msvc_tools::find_tool("x86_64", "link.exe").unwrap();
    for linker in [link.path(), Path::new("lld-link.exe")] {
        for mode in ["off", "auto"] {
            run(program(PACKLD, root)
                .env("PACKLD_REAL_LINKER", linker)
                .env("PACKLD_CODE", "off")
                .env("PACKLD_DATA", mode)
                .args([
                    "/nologo",
                    "/defaultlib:libcmt",
                    "/defaultlib:kernel32",
                    "/out:layout.exe",
                    "layout.obj",
                ]));
            let bytes = fs::read(root.join("layout.exe")).unwrap();
            let file = object::File::parse(bytes.as_slice()).unwrap();
            let text = file.section_by_name(".text").unwrap();
            let ro = file.section_by_name(".rdata").unwrap();
            assert_eq!(
                ro.address(),
                (text.address() + text.size()).next_multiple_of(4096)
            );
            if mode == "auto" {
                assert!(file.section_by_name(".pkld").unwrap().address() > ro.address());
                assert!(file.section_by_name(".data").unwrap().size() >= 1 << 24);
            }
            let code = text.data().unwrap();
            let start = code.windows(8).position(|w| w == b"BCJprobe").unwrap() + 8;
            let eligible = code[start..start + 64 * 7]
                .as_chunks::<7>()
                .0
                .iter()
                .filter(|op| {
                    assert_eq!(op[..3], [0x48, 0x8d, 0x05]);
                    let disp = i32::from_le_bytes(op[3..].try_into().unwrap());
                    (-(1 << 24)..1 << 24).contains(&disp)
                })
                .count();
            assert_eq!(eligible, 64, "{linker:?} {mode}");
        }
    }
}

#[cfg(all(target_env = "msvc", target_arch = "x86_64"))]
#[test]
fn eager_pe_mixed_assets_unwind_and_trim_sources() {
    use object::{LittleEndian as LE, read::pe::PeFile64};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut state = 17u32;
    let noise: Vec<_> = (0..32768)
        .map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        })
        .collect();
    fs::write(root.join("noise.bin"), noise).unwrap();
    run(program("clang", root)
        .args(["-O2", "-c"])
        .arg(source("eager_pe.c"))
        .args(["-o", "eager.obj"]));
    for (name, jobs, delay, backend) in [
        ("mixed", "2", false, None),
        ("mixed-lld", "2", false, Some("lld-link")),
        ("delay", "1", true, None),
        ("delay-lld", "1", true, Some("lld-link")),
    ] {
        let exe = format!("{name}.exe");
        let mut cmd = program(PACKLD, root);
        if let Some(real) = backend {
            cmd.env("PACKLD_REAL_LINKER", real);
        }
        cmd.env("PACKLD_TRACE", "1")
            .env("PACKLD_DATA", "marked")
            .env("PACKLD_DECODE_JOBS", jobs)
            .args([
                "/nologo",
                "/guard:no",
                "/dynamicbase",
                "/defaultlib:libcmt",
                "kernel32.lib",
                "version.lib",
                "psapi.lib",
                "eager.obj",
            ])
            .arg(format!("/out:{exe}"));
        if delay {
            cmd.args(["/delayload:version.dll", "delayimp.lib"]);
        }
        let log = run(&mut cmd);
        let trace = String::from_utf8_lossy(&log.stderr);
        let batch = if delay { 0 } else { 3 };
        assert!(
            trace.contains(&format!("parallel_assets={batch} ")),
            "{trace}"
        );
        let bytes = fs::read(root.join(&exe)).unwrap();
        let file = PeFile64::parse(bytes.as_slice()).unwrap();
        let section = |name| file.section_by_name(name).unwrap();
        assert_eq!(section(".pkld").data().unwrap()[0], u8::from(!delay));
        assert!(section(".text").data().unwrap().is_empty());
        assert_eq!(
            file.data_directory(pe::IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT)
                .is_some(),
            delay
        );
        if !delay {
            assert!(section(".pdata").data().unwrap().is_empty());
            assert!(section(".rdata").data().unwrap().len() < 256 * 1024);
        }
        let meta_sec = section(".pkmeta");
        let meta = meta_sec.data().unwrap();
        let meta_rva = meta_sec.address() - file.relative_address_base();
        let trim = u32::from_le_bytes(meta[4..8].try_into().unwrap());
        let imports = file
            .data_directory(pe::IMAGE_DIRECTORY_ENTRY_IMPORT)
            .unwrap();
        let data = section(".pkdata").address() - file.relative_address_base();
        assert_eq!(data + u64::from(trim), meta_rva);
        assert!(u64::from(imports.virtual_address.get(LE)) >= meta_rva);
        assert!(
            u64::from(imports.virtual_address.get(LE)) + u64::from(imports.size.get(LE))
                <= meta_rva + meta.len() as u64
        );
        run(&mut program(root.join(&exe), root));
    }
}

#[cfg(target_env = "msvc")]
#[test]
fn pe_decode_jobs_respect_tls_and_native_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Include an incompressible full block between compressed ones. The
    // decoder must copy stored bytes and claim the next output offset.
    let mut state = 17u32;
    let mut noise = vec![0u8; 2 * (1 << 20) + 7];
    for byte in &mut noise {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *byte = (state >> 24) as u8;
    }
    fs::write(root.join("noise.bin"), &noise).unwrap();
    for (obj, mode) in [("plain.obj", "-UWITH_TLS"), ("tls.obj", "-DWITH_TLS")] {
        run(program("clang", root)
            .args(["-O2", "-c", mode])
            .arg(format!("-DNOISE_LEN={}", noise.len()))
            .arg(source("pe_code.c"))
            .args(["-o", obj]));
    }
    for (obj, jobs, requested, prefix, cap, backend) in [
        ("plain.obj", "auto", "0", 0, 8, None),
        ("plain.obj", "auto", "0", 0, 8, Some("lld-link")),
        ("plain.obj", "2", "1048575", 1048576, 2, None),
        ("plain.obj", "1", "0", 0, 1, None),
        ("tls.obj", "8", "1048576", 1048576, 1, None),
        ("tls.obj", "8", "1048576", 1048576, 1, Some("lld-link")),
    ] {
        // Windows can still have the preceding executable mapped after it exits.
        let suffix = backend.map_or("", |_| "-lld");
        let exe = format!("rows-{obj}-{jobs}{suffix}.exe");
        let mut cmd = program(PACKLD, root);
        if let Some(real) = backend {
            cmd.env("PACKLD_REAL_LINKER", real);
        }
        let log = run(cmd
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_ALGORITHM", "plz")
            // Exercise both records, including the 131071-byte table.
            .env("PACKLD_MIN_BYTES", "65536")
            .env("PACKLD_DECODE_JOBS", jobs)
            .env("PACKLD_CODE_PREFIX", requested)
            .args([
                "/nologo",
                "/guard:no",
                "/defaultlib:libcmt",
                "/defaultlib:kernel32",
            ])
            .arg(format!("/out:{exe}"))
            .arg(obj));
        let trace = String::from_utf8_lossy(&log.stderr);
        assert!(
            trace.contains(&format!("code_prefix={prefix} decode_jobs={cap} ")),
            "{trace}"
        );
        let batch = if cap > 1 { 2 } else { 0 };
        assert!(trace.contains("assets=2 "), "{trace}");
        assert!(
            trace.contains(&format!("parallel_assets={batch} ")),
            "{trace}"
        );
        let bytes = fs::read(root.join(&exe)).unwrap();
        let file = object::File::parse(bytes.as_slice()).unwrap();
        let text = file.section_by_name(".text").unwrap();
        assert_eq!(text.data().unwrap().len(), prefix);
        assert!(
            matches!(text.flags(), object::SectionFlags::Coff { characteristics }
            if characteristics & pe::IMAGE_SCN_MEM_EXECUTE == 0)
        );
        let data = file.section_by_name(".pkdata").unwrap();
        let payload = data.data().unwrap();
        let mut pos = 0;
        let mut has_stored_block = false;
        // The 10 MiB section supplies two full 512 KiB blocks per job
        // at the eight-job cap, and 1 MiB blocks for one or two jobs.
        let block_size = if cap == 8 { 1 << 19 } else { 1 << 20 };
        while pos + 8 <= payload.len() {
            let word = |p| u32::from_le_bytes(payload[p..p + 4].try_into().unwrap()) as usize;
            let (stored, raw) = (word(pos) & 0x7fff_ffff, word(pos + 4));
            if stored == raw {
                assert_eq!(word(pos), raw, "raw block must not be filtered");
            }
            if raw != block_size {
                break;
            }
            has_stored_block |= raw == stored;
            pos += 8 + stored.next_multiple_of(8);
        }
        assert!(has_stored_block, "missing raw block for {jobs} jobs");
        // Resolve only the stub's IAT. The application can import its own
        // memory and thread functions independently.
        let meta_sec = file.section_by_name(".pkmeta").unwrap();
        let meta = meta_sec.data().unwrap();
        let meta_rva = meta_sec.address() - file.relative_address_base();
        let imports: Vec<_> = meta[8..]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|&slot| u64::from_le_bytes(slot))
            .take_while(|&rva| rva != 0)
            .map(|rva| {
                let name = &meta[(rva - meta_rva) as usize + 2..];
                std::ffi::CStr::from_bytes_until_nul(name)
                    .unwrap()
                    .to_str()
                    .unwrap()
            })
            .collect();
        let expected = [
            "VirtualProtect",
            "FlushInstructionCache",
            "VirtualUnlock",
            "VirtualAlloc",
            "VirtualFree",
            "CreateThread",
            "WaitForSingleObject",
            "CloseHandle",
            "GetProcessAffinityMask",
        ];
        assert_eq!(imports, &expected[..if cap > 1 { 9 } else { 5 }]);
        run(&mut program(root.join(&exe), root));
    }
}

#[cfg(target_os = "linux")]
fn find_on_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

#[cfg(target_os = "linux")]
struct ElfLinker {
    name: &'static str,
    driver: Option<&'static str>,
    flag: Option<OsString>,
    relr: bool,
}

#[cfg(target_os = "linux")]
fn linux_linkers(include_gold: bool) -> Vec<ElfLinker> {
    let mut linkers = vec![
        ElfLinker {
            name: "bfd",
            driver: None,
            flag: None,
            relr: false,
        },
        ElfLinker {
            name: "lld",
            driver: Some("clang"),
            flag: Some(OsString::from("-fuse-ld=lld")),
            relr: true,
        },
    ];
    if find_on_path("ld.mold").is_some() {
        linkers.push(ElfLinker {
            name: "mold",
            driver: Some("clang"),
            flag: Some(OsString::from("-fuse-ld=mold")),
            relr: true,
        });
    } else if let Some(mold) = find_on_path("mold") {
        let mut flag = OsString::from("--ld-path=");
        flag.push(mold);
        linkers.push(ElfLinker {
            name: "mold",
            driver: Some("clang"),
            flag: Some(flag),
            relr: true,
        });
    } else if env::var_os("CI").is_some() {
        panic!("expected mold on PATH in Linux CI");
    }
    if let Some(wild) = find_on_path("wild").or_else(|| find_on_path("ld.wild")) {
        let mut flag = OsString::from("--ld-path=");
        flag.push(wild);
        linkers.push(ElfLinker {
            name: "wild",
            driver: Some("clang"),
            flag: Some(flag),
            relr: false,
        });
    }
    if include_gold && find_on_path("ld.gold").is_some() {
        linkers.push(ElfLinker {
            name: "gold",
            driver: Some("clang"),
            flag: Some(OsString::from("-fuse-ld=gold")),
            relr: false,
        });
    }
    linkers
}

#[cfg(target_os = "linux")]
#[test]
fn only_packlds_own_preinitializer_allows_a_compressed_code_tail() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let src = source("table.c");
    for (name, mode) in [("table.o", "-fPIC"), ("main.o", "-DTABLE_MAIN")] {
        run(program("clang", root)
            .args(["-O2", "-c", mode])
            .arg(&src)
            .args(["-o", name]));
    }
    // Leave a large compressible area between the native initializer and
    // the real consumer. Exercise stripping, both linkers.
    fs::write(
        root.join("space.s"),
        ".text\n.space 524288\n.section .note.GNU-stack,\"\",%progbits\n",
    )
    .unwrap();
    run(program("clang", root).args(["-c", "space.s", "-o", "space.o"]));
    fs::write(
        root.join("other.c"),
        r#"
        static int ready;
        static void prepare(void) { ready = 1; }
        __attribute__((used,section(".preinit_array")))
        static void (*const callback)(void) = prepare;
        __attribute__((constructor)) static void check(void) {
            if (!ready) __builtin_trap();
        }
    "#,
    )
    .unwrap();
    run(program("clang", root).args(["-c", "other.c", "-o", "other.o"]));
    for linker in linux_linkers(false) {
        for other in [false, true] {
            let mut cmd = program(PACKLD, root);
            cmd.env("PACKLD_TRACE", "1")
                .env("PACKLD_ALGORITHM", "plz")
                .args(["-pie", "-Wl,-s,-z,separate-code,-z,text,-z,relro,-z,now"]);
            if let Some(driver) = linker.driver {
                cmd.env("PACKLD_REAL_LINKER", driver);
            }
            if let Some(flag) = &linker.flag {
                cmd.arg(flag);
            }
            if linker.relr && cfg!(target_env = "gnu") {
                cmd.arg("-Wl,-z,pack-relative-relocs");
            }
            if other {
                cmd.arg("other.o");
            }
            let log = run(cmd.args(["table.o", "space.o", "main.o", "-o", "both"]));
            let trace = String::from_utf8_lossy(&log.stderr);
            assert!(trace.contains("assets=1 "), "{}: {trace}", linker.name);
            assert_eq!(
                trace.contains("code_raw="),
                !other,
                "{}: {trace}",
                linker.name
            );
            let bytes = fs::read(root.join("both")).unwrap();
            assert_native_format(&bytes);
            let file = object::File::parse(bytes.as_slice()).unwrap();
            let preinit = file.section_by_name(".preinit_array").unwrap();
            assert_eq!(
                preinit.size(),
                if other { 16 } else { 8 },
                "{}",
                linker.name
            );
            if !other {
                let mark = file.section_by_name(".packld.early").unwrap();
                let init = mark.address().wrapping_add(u64::from_le_bytes(
                    mark.data().unwrap()[..8].try_into().unwrap(),
                ));
                assert!(init < file.entry(), "{}", linker.name);
                assert!(bytes.len() < 420_000, "{}: {trace}", linker.name);
            }
            run(&mut program(root.join("both"), root));
        }
    }

    // An unreferenced archive member contributes to the pre-link budget
    // without contributing any records to the final image.
    run(program("ar", root).args(["rcs", "unused.a", "table.o"]));
    fs::write(root.join("empty.c"), "int main(void) { return 0; }\n").unwrap();
    run(program("clang", root).args(["-c", "empty.c", "-o", "empty.o"]));
    let log = run(program(PACKLD, root).env("PACKLD_TRACE", "1").args([
        "-pie",
        "-Wl,-s,-z,separate-code",
        "space.o",
        "empty.o",
        "unused.a",
        "-o",
        "empty",
    ]));
    let trace = String::from_utf8_lossy(&log.stderr);
    assert!(
        trace.contains("assets=1 ") && trace.contains("code_raw="),
        "{trace}"
    );
    let bytes = fs::read(root.join("empty")).unwrap();
    let file = object::File::parse(bytes.as_slice()).unwrap();
    assert!(file.section_by_name("packld_assets").is_none());
    run(&mut program(root.join("empty"), root));
}

#[cfg(target_os = "linux")]
#[test]
fn elf_shared_tables_require_private_storage_and_supported_targets() {
    use object::ObjectSymbol;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let src = source("table.c");
    fs::write(root.join("weak.h"), "#pragma weak lookup\n").unwrap();
    fs::write(
        root.join("caller.c"),
        "extern int check_table(void); int main(void) { return check_table(); }\n",
    )
    .unwrap();
    run(program("clang", root)
        .args(["-O2", "-fPIC", "-DTABLE_MAIN", "-Dmain=check_table", "-c"])
        .arg(&src)
        .args(["-o", "check.o"]));
    for (hidden, weak) in [(false, false), (true, false), (true, true)] {
        let mut cc = program("clang", root);
        if hidden {
            cc.arg("-fvisibility=hidden");
        }
        if weak {
            cc.args(["-include", "weak.h"]);
        }
        run(cc
            .args(["-O2", "-fPIC", "-c"])
            .arg(&src)
            .args(["-o", "table.o"]));
        let log = run(program(PACKLD, root).env("PACKLD_TRACE", "1").args([
            "-shared",
            "-Wl,-z,relro,-z,now,-z,text,-z,defs",
            "table.o",
            "check.o",
            "-o",
            "libtables.so",
        ]));
        let trace = String::from_utf8_lossy(&log.stderr);
        assert!(
            trace.contains(&format!("assets={} ", usize::from(hidden && !weak))),
            "{trace}"
        );
        let bytes = fs::read(root.join("libtables.so")).unwrap();
        let file = object::File::parse(bytes.as_slice()).unwrap();
        assert_eq!(
            file.dynamic_symbols().any(|s| s.name() == Ok("table")),
            !hidden
        );
        assert!(!file.dynamic_symbols().any(|s| {
            s.name()
                .is_ok_and(|name| name.starts_with("__packld_slots_"))
        }));
        run(program("clang", root).args([
            "caller.c",
            "-L.",
            "-ltables",
            "-Wl,-rpath,$ORIGIN",
            "-o",
            "caller",
        ]));
        run(&mut program(root.join("caller"), root));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn elf_sparse_pointers_in_rodata_and_relro_work_in_archives() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let src = source("table.c");
    run(program("clang", root)
        .args(["-O2", "-DTABLE_MAIN", "-c"])
        .arg(&src)
        .args(["-o", "main.o"]));
    for (cc, link) in [("-fno-pic", "-no-pie"), ("-fPIC", "-pie")] {
        run(program("clang", root)
            .args(["-O2", cc, "-c"])
            .arg(&src)
            .args(["-o", "table.o"]));
        // Preparing the second member must not pull its undefined reference
        // into the final link or keep its slots alive.
        run(program("clang", root)
            .args(["-O2", cc, "-Dtable=unused", "-Dlookup=unavailable", "-c"])
            .arg(&src)
            .args(["-o", "unused.o"]));
        run(program("ar", root).args(["rcs", "tables.a", "table.o", "unused.o"]));
        let original = fs::read(root.join("tables.a")).unwrap();
        for linker in linux_linkers(true) {
            let mut cmd = program(PACKLD, root);
            if let Some(driver) = linker.driver {
                cmd.env("PACKLD_REAL_LINKER", driver);
            }
            if let Some(flag) = &linker.flag {
                cmd.arg(flag);
            }
            let log = run(cmd
                .env("PACKLD_TRACE", "1")
                .env("PACKLD_CODE", "off")
                .env("PACKLD_ALGORITHM", "plz")
                .args([
                    link,
                    "-Wl,--gc-sections,-z,relro,-z,now,-z,text",
                    "main.o",
                    "tables.a",
                    "-o",
                    "table",
                ]));
            let trace = String::from_utf8_lossy(&log.stderr);
            assert!(
                trace.contains("members=2 assets=2 "),
                "{}: {trace}",
                linker.name
            );
            assert!(trace.contains("fixups=8 "), "{}: {trace}", linker.name);
            let bytes = fs::read(root.join("table")).unwrap();
            assert!(bytes.len() < 400_000, "{}: {trace}", linker.name);
            assert_native_format(&bytes);
            use object::LittleEndian as LE;
            let file = object::read::elf::ElfFile64::<LE>::parse(bytes.as_slice()).unwrap();
            let slots = file
                .section_by_name(".data.rel.ro")
                .or_else(|| file.section_by_name(".data.rel.ro.packld"))
                .unwrap();
            assert!(slots.size() >= 32, "{}: {}", linker.name, slots.size());
            assert!(
                file.elf_program_headers().iter().any(|p| {
                    let start = p.p_vaddr.get(LE);
                    p.p_type.get(LE) == elf::PT_GNU_RELRO
                        && start <= slots.address()
                        && slots.address() + slots.size() <= start + p.p_memsz.get(LE)
                }),
                "{}",
                linker.name
            );
            let dyninfo = run(program("readelf", root).args(["-d", "table"]));
            assert!(
                !String::from_utf8_lossy(&dyninfo.stdout).contains("TEXTREL"),
                "{}",
                linker.name
            );
            run(&mut program(root.join("table"), root));
            assert_eq!(fs::read(root.join("tables.a")).unwrap(), original);
        }
    }
}

#[cfg(target_env = "msvc")]
#[test]
fn msvc_exports_are_quiet_and_linker_diagnostics_survive() {
    let dir = tempfile::Builder::new()
        .prefix("link output ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    fs::write(
        root.join("export.rs"),
        "#[unsafe(no_mangle)] pub extern \"C\" fn exported() -> u32 { 42 }\nfn main() {}\n",
    )
    .unwrap();
    let link = |extra: &[&str]| {
        let mut cmd = program("rustc", root);
        cmd.args(["export.rs", "--edition=2024", "-Clink-arg=/EXPORT:exported"])
            .arg(format!("-Clinker={PACKLD}"))
            .arg("-o")
            .arg(exe(root, "export test"))
            .args(extra);
        cmd
    };
    let clean = run(&mut link(&["-Dlinker-messages"]));
    assert!(
        clean.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );
    for ext in ["exe", "lib", "exp"] {
        assert!(root.join(format!("export test.{ext}")).is_file());
    }
    let warning = run(&mut link(&["-Clink-arg=/PACKLD_UNKNOWN_OPTION"]));
    let message = String::from_utf8(warning.stderr).unwrap();
    assert!(message.contains("LNK4044"), "{message}");
    assert!(!message.contains("Non-UTF-8 output"), "{message}");
    assert!(!message.contains("export test.exp"), "{message}");

    let failure = link(&["-Clink-arg=/INCLUDE:packld_missing_symbol"])
        .output()
        .unwrap();
    assert!(!failure.status.success());
    let message = String::from_utf8(failure.stderr).unwrap();
    assert!(message.contains("LNK2001"), "{message}");
    assert!(message.contains("packld_missing_symbol"), "{message}");
}

#[cfg(target_env = "msvc")]
#[test]
fn repeated_debug_links_and_large_utf16_response() {
    let dir = tempfile::Builder::new()
        .prefix("link test ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let lib = archive(root);
    run(program("clang", root)
        .args(["-c", "-g"])
        .arg(source("plugin.c"))
        .args(["-o", "plugin.o"]));
    let search = (0..700)
        .map(|i| format!("/LIBPATH:\"directory with spaces number {i}\"\n"))
        .collect::<String>();
    assert!(search.len() > 24000);
    rsp(&root.join("paths.rsp"), &search);
    let sysroot = run(program("rustc", root).args(["--print", "sysroot"]));
    let host = format!("{}-pc-windows-msvc", env::consts::ARCH);
    let lld = Path::new(std::str::from_utf8(&sysroot.stdout).unwrap().trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin/rust-lld.exe");
    for (name, backend) in [("application", None), ("application-lld", Some(&lld))] {
        let output = exe(root, name);
        let pdb = output.with_extension("pdb");
        let mut hash = None;
        for jobs in ["1", "4"] {
            let mut link = rust_link(root, &output, &lib, "plugin.o");
            link.arg("-Cdebuginfo=2")
                .arg("-Clink-arg=@paths.rsp")
                .env("PACKLD_JOBS", jobs);
            if let Some(program) = backend {
                link.env("PACKLD_REAL_LINKER", program);
            }
            run(&mut link);
            let bytes = fs::read(&output).unwrap();
            assert_native_format(&bytes);
            assert_eq!(*hash.get_or_insert_with(|| digest(&bytes)), digest(&bytes));
            assert!(pdb.metadata().unwrap().len() > 1024);
        }
        run(&mut program(&output, root));
        let before = digest(&fs::read(&pdb).unwrap());
        let bad = program(PACKLD, root)
            .args([
                "/nologo",
                "/debug",
                "/out:broken.exe",
                &format!("/pdb:{name}.pdb"),
                "missing.obj",
            ])
            .output()
            .unwrap();
        assert!(!bad.status.success());
        assert_eq!(before, digest(&fs::read(&pdb).unwrap()));
    }
}

#[test]
fn thin_archive_keeps_relative_members_and_lazy_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    archive(root);
    fs::create_dir(root.join("nested")).unwrap();
    let name = if MSVC {
        "nested/thin.lib"
    } else {
        "nested/libthin.a"
    };
    run(program("llvm-ar", root).args(["crsT", name, "asset.o", "unused.o", "tail.o"]));
    let lib = root.join(name);
    let original = fs::read(&lib).unwrap();
    assert!(original.starts_with(b"!<thin>\n"));
    let asset = fs::read(root.join("asset.o")).unwrap();
    run(program("clang", root)
        .arg("-c")
        .arg(source("plugin.c"))
        .args(["-o", "plugin.o"]));
    let output = exe(root, "from_thin");
    let mut cmd = rust_link(root, &output, &lib, "plugin.o");
    if MSVC {
        cmd.env("PACKLD_REAL_LINKER", "lld-link");
    }
    let log = run(cmd.env("PACKLD_TRACE", "1").env("PACKLD_DATA", "marked"));
    let trace = String::from_utf8_lossy(&log.stderr);
    assert!(trace.contains("assets=1 "), "{trace}");
    assert_native_format(&fs::read(&output).unwrap());
    assert_eq!(
        String::from_utf8_lossy(&run(&mut program(&output, root)).stdout).trim(),
        "ffi-lto"
    );
    assert_eq!(fs::read(lib).unwrap(), original);
    assert_eq!(fs::read(root.join("asset.o")).unwrap(), asset);
}

#[test]
fn elf_threshold_preserves_debug_sections() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Two 64 KiB tables qualify together. An explicit per-section
    // threshold excludes them while leaving DWARF sections untouched.
    let mut noise = vec![0u8; 48 * 1024];
    fill_noise(&mut noise);
    let init = format!("{noise:?}");
    let init = &init[1..init.len() - 1];
    let fields = (0..1800)
        .map(|i| format!("int f{i};\n"))
        .collect::<String>();
    let tables = ["a", "b"].map(|name| format!(
        "__attribute__((section(\".rodata.{name}\"))) const unsigned char {name}[65536] = {{ {init} }};\n"
    )).concat();
    fs::write(
        root.join("budget.c"),
        format!("struct Record {{ {fields} }} value;\n{tables}"),
    )
    .unwrap();
    for (target, emulation) in [
        ("x86_64-unknown-linux-gnu", "elf_x86_64"),
        ("aarch64-unknown-linux-gnu", "aarch64linux"),
    ] {
        run(program("clang", root)
            .arg(format!("--target={target}"))
            .args([
                "-g",
                "-fPIC",
                "-fvisibility=hidden",
                "-c",
                "budget.c",
                "-o",
                "budget.o",
            ]));
        for (threshold, count) in [("131072", 0), ("65536", 2)] {
            let link = run(program(PACKLD, root)
                .env("PACKLD_CODE", "off")
                .env("PACKLD_MIN_BYTES", threshold)
                .env("PACKLD_FLAVOR", "ld")
                .env("PACKLD_REAL_LINKER", "ld.lld")
                .env("PACKLD_TRACE", "1")
                .args(["-m", emulation, "-shared", "budget.o", "-o", "budget.so"]));
            let trace = String::from_utf8_lossy(&link.stderr);
            assert!(trace.contains(&format!("assets={count} ")), "{trace}");
            let bytes = fs::read(root.join("budget.so")).unwrap();
            let file = object::File::parse(bytes.as_slice()).unwrap();
            let debug = file.section_by_name(".debug_info").unwrap();
            let object::SectionFlags::Elf { sh_flags } = debug.flags() else {
                panic!("expected ELF")
            };
            assert_eq!(sh_flags & u64::from(object::elf::SHF_COMPRESSED), 0);
            assert!(debug.size() > 0);
            assert_eq!(file.section_by_name("packld_assets").is_some(), count != 0);
            if count == 0 {
                let data = file.section_by_name(".rodata").unwrap().data().unwrap();
                assert_eq!(&data[..noise.len()], noise);
                assert_eq!(&data[65536..65536 + noise.len()], noise);
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn elf_dwarf_and_user_supplied_linker_options() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let members = (0..1800)
        .map(|i| format!("int member_{i};\n"))
        .collect::<String>();
    fs::write(
        root.join("types.c"),
        format!(
            "struct Record {{ {members} }} value;\nint main(void) {{ return value.member_1799; }}\n"
        ),
    )
    .unwrap();
    run(program("clang", root).args(["-g", "-c", "types.c", "-o", "types.o"]));
    let original = fs::read(root.join("types.o")).unwrap();
    for compress in [false, true] {
        let mut cmd = program(PACKLD, root);
        cmd.args(["types.o", "-o", "types"])
            .env("PACKLD_TRACE", "1");
        if compress {
            cmd.arg("-Wl,--compress-debug-sections=zlib");
        }
        run(&mut cmd);
        let binary = fs::read(root.join("types")).unwrap();
        let file = object::File::parse(binary.as_slice()).unwrap();
        let info = file.section_by_name(".debug_info").unwrap();
        let object::SectionFlags::Elf { sh_flags } = info.flags() else {
            panic!("expected ELF")
        };
        assert_eq!(sh_flags & u64::from(elf::SHF_COMPRESSED) != 0, compress);
        if compress {
            let tag = u32::from_le_bytes(info.data().unwrap()[..4].try_into().unwrap());
            assert_eq!(tag, elf::ELFCOMPRESS_ZLIB);
        }
        let dump = run(program("readelf", root).args(["--debug-dump=info", "types"]));
        assert!(String::from_utf8_lossy(&dump.stdout).contains("member_1799"));
        run(&mut program(root.join("types"), root));
    }
    assert_eq!(fs::read(root.join("types.o")).unwrap(), original);
}

fn rust_link(root: &Path, output: &Path, lib: &Path, plugin: &str) -> Command {
    let mut cmd = program("rustc", root);
    let mut linker = OsString::from("-Clinker=");
    linker.push(PACKLD);
    let mut library = OsString::from("-Clink-arg=");
    library.push(lib);
    cmd.arg(source("plugin.rs"))
        .args(["--edition=2024", "-Copt-level=2"])
        .arg(linker)
        .arg(format!("-Clink-arg={plugin}"))
        .arg(library)
        .arg("-o")
        .arg(output);
    cmd
}

fn rust_lld(root: &Path, cmd: &mut Command) {
    let sysroot = run(program("rustc", root).args(["--print", "sysroot"]));
    let info = run(program("rustc", root).arg("-vV"));
    let info = std::str::from_utf8(&info.stdout).unwrap();
    let host = info
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .unwrap();
    let bin = Path::new(std::str::from_utf8(&sysroot.stdout).unwrap().trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin/gcc-ld");
    let lld = exe(&bin, if MSVC { "lld-link" } else { "ld.lld" });
    if MSVC {
        if lld.is_file() {
            cmd.env("PACKLD_REAL_LINKER", lld);
        }
    } else {
        cmd.env("PACKLD_REAL_LINKER", "clang")
            .arg("-Clink-arg=-fuse-ld=lld");
        if lld.is_file() {
            let mut path = OsString::from("-Clink-arg=-B");
            path.push(bin);
            cmd.arg(path);
        }
    }
}

#[test]
fn rust_c_ffi_and_plugin_lto() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lib = archive(root);
    for (plugin, archived) in [(false, false), (true, false), (false, true)] {
        let output = exe(root, &format!("ffi-{plugin}-{archived}"));
        let mut cc = program("clang", root);
        if plugin || archived {
            cc.arg("-flto=thin");
        }
        run(cc
            .arg("-O2")
            .arg("-c")
            .arg(source("plugin.c"))
            .args(["-o", "plugin.o"]));
        let input = if !archived {
            "plugin.o"
        } else if MSVC {
            run(program("llvm-lib", root).args(["/out:plugin.lib", "plugin.o"]));
            "plugin.lib"
        } else {
            run(program("llvm-ar", root).args(["rcs", "libplugin.a", "plugin.o"]));
            "libplugin.a"
        };
        let mut cmd = rust_link(root, &output, &lib, input);
        if plugin {
            cmd.arg("-Clinker-plugin-lto");
        }
        if plugin || archived {
            rust_lld(root, &mut cmd);
        }
        cmd.env("PACKLD_TRACE", "1");
        let link = run(&mut cmd);
        if plugin || archived {
            assert!(String::from_utf8_lossy(&link.stderr).contains("bitcode=true"));
        }
        let first = fs::read(&output).unwrap();
        assert_native_format(&first);
        run(cmd.env("PACKLD_JOBS", "1"));
        assert_eq!(digest(&first), digest(&fs::read(&output).unwrap()));
        assert_eq!(
            String::from_utf8_lossy(&run(&mut program(&output, root)).stdout).trim(),
            "ffi-lto"
        );
    }
}

fn rsp(path: &Path, content: &str) {
    let bytes = if MSVC {
        std::iter::once(0xfeffu16)
            .chain(content.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect()
    } else {
        content.as_bytes().to_vec()
    };
    fs::write(path, bytes).unwrap();
}

#[test]
fn mutable_data_marked_only_and_nested_responses() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(program("clang", root)
        .args(["-O2", "-c"])
        .arg(source("state.c"))
        .args(["-o", "mutable data.o"]));
    rsp(&root.join("data.rsp"), "\"mutable data.o\"");
    rsp(&root.join("nested.rsp"), "@data.rsp");
    let input = fs::read(root.join("mutable data.o")).unwrap();
    for (mode, count) in [("marked", 1), ("auto", 2), ("off", 0)] {
        let output = exe(root, &format!("catalog-{mode}"));
        let mut cmd = program("rustc", root);
        cmd.arg(source("state.rs"))
            .args(["--edition=2024", "-Copt-level=1", "-Clink-arg=@nested.rsp"])
            .arg(format!("-Clinker={PACKLD}"))
            .arg("-o")
            .arg(&output)
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_DATA", mode);
        let log = run(&mut cmd);
        let log = String::from_utf8_lossy(&log.stderr);
        assert!(log.contains(&format!("assets={count} ")), "{mode}\n{log}");
        assert_eq!(
            String::from_utf8_lossy(&run(&mut program(&output, root)).stdout).trim(),
            "read-write"
        );
        if count > 0 {
            assert_native_format(&fs::read(&output).unwrap());
        }
    }
    assert_eq!(fs::read(root.join("mutable data.o")).unwrap(), input);
}

#[test]
fn response_files_and_failed_links() {
    let dir = tempfile::Builder::new()
        .prefix("link input ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let lib = archive(root);
    let output = exe(root, "bad link");
    let native = if MSVC { "lld-link" } else { "cc" };
    let content = if MSVC {
        format!(
            "/NOLOGO /OUT:\"{}\" /SUBSYSTEM:CONSOLE \"{}\" missing.obj",
            output.display(),
            lib.display()
        )
    } else {
        format!(
            "-o \"{}\" \"{}\" missing.o",
            output.display(),
            lib.display()
        )
    };
    rsp(&root.join("inputs.rsp"), &content);
    let actual = program(PACKLD, root)
        .arg("@inputs.rsp")
        .env("PACKLD_REAL_LINKER", native)
        .env("PACKLD_TRACE", "1")
        .output()
        .unwrap();
    let reference = program(native, root).arg("@inputs.rsp").output().unwrap();
    assert!(!actual.status.success());
    assert_eq!(actual.status.code(), reference.status.code());
    let stderr = String::from_utf8_lossy(&actual.stderr);
    assert!(
        stderr.contains("assets=1") && stderr.contains("missing.o"),
        "{stderr}"
    );
    assert!(!output.exists());
    assert!(!fs::read_dir(root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".packld-")
    }));
}
