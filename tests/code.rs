#[cfg(windows)]
use object::{
    LittleEndian as LE,
    pe::{IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_WRITE},
    read::pe::PeFile64,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

fn packld() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_packld"))
}

#[cfg(all(target_env = "msvc", target_arch = "x86_64"))]
#[test]
fn plz_lazy_pe_faults_threads_tls_unwind_debugger_and_prefetch() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let cl = find_msvc_tools::find_tool("x86_64", "cl.exe").unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c/lazy_pe.c");
    assert!(
        Command::new(env::var_os("PACKLD_CLANG").unwrap_or_else(|| "clang".into()))
            .current_dir(root)
            .args(["--target=x86_64-pc-windows-msvc", "-c"])
            .arg(source.with_file_name("lazy_functions.S"))
            .args(["-o", "functions.obj"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        cl.to_command()
            .current_dir(root)
            .args(["/nologo", "/O2", "/MT", "/c"])
            .arg(source)
            .status()
            .unwrap()
            .success()
    );
    for mode in ["on", "prefetch"] {
        let mut cmd = Command::new(packld());
        for (key, value) in cl.env() {
            cmd.env(key, value);
        }
        let output = cmd
            .current_dir(root)
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_DATA", "off")
            .env("PACKLD_LAZY_CODE", mode)
            .args([
                "/nologo",
                "/guard:no",
                "/dynamicbase",
                "/opt:noref,noicf",
                "/out:lazy.exe",
                "lazy_pe.obj",
                "functions.obj",
                "kernel32.lib",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("lazy_code={mode} lazy_chunks=")),
            "{output:?}"
        );
        let exe = root.join("lazy.exe");
        assert_wx(&exe, true);
        for arg in if mode == "on" {
            &["on", "debug"][..]
        } else {
            &["prefetch"][..]
        } {
            let run = Command::new(&exe).arg(arg).output().unwrap();
            assert!(run.status.success(), "{arg}: {run:?}");
            assert_eq!(String::from_utf8(run.stdout).unwrap().trim(), *arg);
        }
    }
}

#[cfg(all(target_env = "msvc", target_arch = "x86_64"))]
#[test]
fn plz_lazy_pe_record_hot_and_bounded_prefetch() {
    use std::{io::Read, process::Stdio};
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let cl = find_msvc_tools::find_tool("x86_64", "cl.exe").unwrap();
    let command = |program: &std::ffi::OsStr| {
        let mut cmd = Command::new(program);
        cmd.current_dir(root);
        for (key, value) in cl.env() {
            if key != "PATH" {
                cmd.env(key, value);
            }
        }
        cmd
    };
    let clang = env::var_os("PACKLD_CLANG").unwrap_or_else(|| "clang".into());
    assert!(
        command(&clang)
            .args([
                "--target=x86_64-pc-windows-msvc",
                "-ffreestanding",
                "-O2",
                "-c"
            ])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c/lazy_profile.c"))
            .args(["-o", "profile.obj"])
            .status()
            .unwrap()
            .success()
    );
    let exe = root.join("profile.exe");
    assert!(
        cl.to_command()
            .current_dir(root)
            .args(["/nologo", "/O2", "/MT"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c/lazy_dump.c"))
            .status()
            .unwrap()
            .success()
    );
    let link = |mode: &str, jobs: &str, budget: Option<&str>, record: bool| {
        let mut cmd = command(packld().as_os_str());
        if record {
            cmd.env("PACKLD_RECORD_PROFILE", "1");
        } else {
            cmd.env("PACKLD_STARTUP_PROFILE", "order.txt")
                .env("PACKLD_HOT_EAGER", "128K");
        }
        if let Some(cap) = budget {
            cmd.env("PACKLD_PREFETCH_BUDGET", cap);
        }
        let output = cmd
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_LAZY_CODE", mode)
            .env("PACKLD_DECODE_JOBS", jobs)
            .args([
                "/nologo",
                "/entry:start",
                "/subsystem:console",
                "/nodefaultlib",
                "/guard:no",
                "/opt:noref,noicf",
                "/out:profile.exe",
                "profile.obj",
                "kernel32.lib",
            ])
            .output()
            .unwrap();
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success()
                && trace.contains(&format!(
                    "lazy_code={mode} lazy_chunks=128 lazy_entry_chunk=0 "
                ))
                && trace.contains(&format!("decode_jobs={jobs} ")),
            "{output:?}"
        );
        assert_wx(&exe, true);
        let bytes = fs::read(&exe).unwrap();
        let pe = PeFile64::parse(bytes.as_slice()).unwrap();
        for section in pe.section_table().iter() {
            let size = section.virtual_size.get(LE);
            match section.raw_name() {
                b".pkmeta" => assert_eq!(size, if record { 832 } else { 320 }),
                b".pkstub" => {
                    // Allow for compiler variation, but keep the stub within two pages.
                    eprintln!("x64 lazy stub {size} bytes");
                    assert!(size <= 8192);
                }
                _ => {}
            }
        }
    };
    let run = |arg| {
        let out = Command::new(&exe).arg(arg).output().unwrap();
        assert!(out.status.success(), "{arg}: {out:?}");
    };
    link("on", "1", None, true);
    let mut recording = Command::new(&exe)
        .arg("R")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0];
    recording
        .stdout
        .take()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(&ready, b"R");
    let dump = Command::new(root.join("lazy_dump.exe"))
        .arg(recording.id().to_string())
        .output()
        .unwrap();
    assert!(recording.wait().unwrap().success());
    assert!(dump.status.success(), "{dump:?}");
    let order = String::from_utf8(dump.stdout).unwrap();
    assert_eq!(
        order.lines().collect::<Vec<_>>(),
        ["119", "47", "98", "33", "102", "7", "65"]
    );
    fs::write(root.join("order.txt"), &order).unwrap();
    link("on", "1", None, false);
    run("H");
    fs::write(
        root.join("order.txt"),
        format!("# startup\n0\n128\nbad\n0xffffffff\n119 # duplicate\n{order}"),
    )
    .unwrap();
    link("prefetch", "4", Some("65537"), false);
    for _ in 0..5 {
        run("B");
    }
    link("prefetch", "4", None, false);
    run("F");
}

#[cfg(all(target_env = "msvc", target_arch = "x86_64"))]
#[test]
fn plz_lazy_pe_pool_prefetch_fault_budget_and_parallel_assets() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let cl = find_msvc_tools::find_tool("x86_64", "cl.exe").unwrap();
    let command = |program: &std::ffi::OsStr| {
        let mut cmd = Command::new(program);
        cmd.current_dir(root);
        for (key, value) in cl.env() {
            if key != "PATH" {
                cmd.env(key, value);
            }
        }
        cmd
    };
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c/lazy_stress.c");
    let clang = env::var_os("PACKLD_CLANG").unwrap_or_else(|| "clang".into());
    assert!(
        command(&clang)
            .args(["--target=x86_64-pc-windows-msvc", "-O2", "-c"])
            .arg(source)
            .args(["-o", "stress.obj"])
            .status()
            .unwrap()
            .success()
    );
    let mut baseline = 0;
    let mut fallback = 0;
    for mode in ["on", "prefetch"] {
        let exe = root.join(format!("{mode}.exe"));
        let link = command(packld().as_os_str())
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_LAZY_CODE", mode)
            .env("PACKLD_DECODE_JOBS", "4")
            .args([
                "/nologo",
                "/guard:no",
                "/defaultlib:libcmt",
                "/defaultlib:kernel32",
                "stress.obj",
            ])
            .arg(format!("/out:{mode}.exe"))
            .output()
            .unwrap();
        let trace = String::from_utf8_lossy(&link.stderr);
        assert!(
            link.status.success()
                && trace.contains(&format!("lazy_code={mode} "))
                && trace.contains("decode_jobs=4 ")
                && trace.contains("parallel_assets=26 "),
            "{link:?}"
        );
        assert_wx(&exe, true);
        for _ in 0..5 {
            let run = Command::new(&exe).arg(mode).output().unwrap();
            assert!(run.status.success(), "{mode}: {run:?}");
        }
        // Prefetch may finish before main. Use the identical on-demand
        // image's startup count as the baseline for both measurements.
        let measure = |arg| {
            let run = Command::new(&exe).args([mode, arg]).output().unwrap();
            assert!(run.status.success(), "{mode} {arg}: {run:?}");
            let counts = String::from_utf8(run.stdout).unwrap();
            let (before, after) = counts.trim().split_once(' ').unwrap();
            (
                before.parse::<u32>().unwrap(),
                after.parse::<u32>().unwrap(),
            )
        };
        let (before, total) = measure("measure");
        if mode == "on" {
            baseline = before;
            let (start, end) = measure("fallback");
            fallback = end - start;
        }
        let faults = total.saturating_sub(baseline);
        eprintln!("{mode} page faults above startup: {faults}, one-shot: {fallback}");
        // Eight destination pages per chunk plus generous startup noise.
        // Require at least eight fewer faults per chunk than one-shot.
        assert!(faults < 128 * 22 && faults + 128 * 8 < fallback);
    }
}

#[cfg(all(target_env = "msvc", target_arch = "x86_64"))]
#[test]
fn pe_sections_restore_pointers_unwind_and_page_protections() {
    use object::{Object, ObjectSection};
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let cl = find_msvc_tools::find_tool("x86_64", "cl.exe").unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c/pe_sections.c");
    assert!(
        cl.to_command()
            .current_dir(root)
            .args(["/nologo", "/O2", "/MT", "/c"])
            .arg(source)
            .status()
            .unwrap()
            .success()
    );
    for lazy in ["off", "on"] {
        let mut cmd = Command::new(packld());
        for (key, value) in cl.env() {
            cmd.env(key, value);
        }
        assert!(
            cmd.current_dir(root)
                .env("PACKLD_ALGORITHM", "plz")
                .env("PACKLD_LAZY_CODE", lazy)
                .env("PACKLD_DATA", "off")
                .args([
                    "/nologo",
                    "/guard:no",
                    "/dynamicbase",
                    "/out:sections.exe",
                    "pe_sections.obj",
                    "kernel32.lib"
                ])
                .status()
                .unwrap()
                .success()
        );
        let exe = root.join("sections.exe");
        assert_wx(&exe, true);
        let bytes = fs::read(&exe).unwrap();
        let file = object::File::parse(bytes.as_slice()).unwrap();
        for name in [".rdata", ".data", ".pdata"] {
            let section = file.section_by_name(name).unwrap();
            let backing = section.data().unwrap().len();
            if name == ".pdata" {
                assert_eq!(backing, 0);
            } else {
                assert!(
                    backing < 32768 && backing.is_multiple_of(4096),
                    "{name} {backing}"
                );
            }
        }
        let result = Command::new(exe).status().unwrap();
        assert!(result.success(), "restoration failed with {result}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn plz_lazy_elf_cold_pages_threads_and_prefetch() {
    let tmp = TempDir::new().unwrap();
    let exe = tmp.path().join("lazy");
    for mode in ["on", "prefetch"] {
        let link = Command::new(packld())
            .env("PACKLD_REAL_LINKER", "clang")
            .env("PACKLD_FLAVOR", "cc")
            .env("PACKLD_DATA", "off")
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_TRACE", "1")
            .env("PACKLD_LAZY_CODE", mode)
            .args([
                "-O2",
                "-fuse-ld=lld",
                "-Wl,-z,separate-code",
                "-pthread",
                "tests/fixtures/c/lazy_elf.c",
                "tests/fixtures/c/lazy_functions.S",
                "-o",
            ])
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            link.status.success()
                && String::from_utf8_lossy(&link.stderr)
                    .contains(&format!("lazy_code={mode} lazy_chunks=")),
            "{link:?}"
        );
        assert_wx(&exe, true);
        let run = Command::new(&exe).arg(mode).output().unwrap();
        assert!(run.status.success(), "{mode}: {run:?}");
        assert_eq!(run.stdout, b"ok\n");
        if mode == "on" {
            let debug = Command::new(&exe).arg("debug").output().unwrap();
            if debug.status.code() == Some(77) {
                eprintln!("ptrace unavailable, skipping traced child");
            } else {
                assert!(debug.status.success(), "{debug:?}");
                assert_eq!(debug.stdout, b"ok\n");
            }
        }
    }
}

#[cfg(windows)]
fn assert_wx(path: &Path, expect_packed: bool) {
    let bytes = fs::read(path).unwrap();
    let pe = PeFile64::parse(bytes.as_slice()).unwrap();
    let mut has_pkstub = false;
    let mut has_pkdata = false;
    let mut has_pkmeta = false;
    for sec in pe.section_table().iter() {
        let name = String::from_utf8_lossy(sec.raw_name());
        let chars = sec.characteristics.get(LE);
        let rwx = (chars & IMAGE_SCN_MEM_WRITE) != 0 && (chars & IMAGE_SCN_MEM_EXECUTE) != 0;
        assert!(
            !rwx,
            "{}: section {} is RWX ({:#x})",
            path.display(),
            name,
            chars
        );
        if name.starts_with(".pkstub") {
            has_pkstub = true;
            assert!((chars & IMAGE_SCN_MEM_EXECUTE) != 0);
            assert!((chars & IMAGE_SCN_MEM_WRITE) == 0);
        }
        if name.starts_with(".pkdata") {
            has_pkdata = true;
            assert!((chars & IMAGE_SCN_MEM_EXECUTE) == 0);
            assert!((chars & IMAGE_SCN_MEM_WRITE) == 0);
        }
        if name.starts_with(".pkmeta") {
            has_pkmeta = true;
            assert!((chars & IMAGE_SCN_MEM_EXECUTE) == 0);
            assert!((chars & IMAGE_SCN_MEM_WRITE) != 0);
        }
        if expect_packed && name.starts_with(".text") {
            assert_eq!(sec.size_of_raw_data.get(LE), 0);
            assert!((chars & IMAGE_SCN_MEM_EXECUTE) == 0);
            assert!((chars & IMAGE_SCN_MEM_WRITE) != 0);
        }
    }
    assert_eq!(has_pkstub, expect_packed);
    assert_eq!(has_pkdata, expect_packed);
    assert_eq!(has_pkmeta, expect_packed);
}

#[cfg(not(windows))]
fn assert_wx(path: &Path, _expect_packed: bool) {
    use object::{
        LittleEndian as LE,
        elf::{PF_W, PF_X, PT_LOAD},
        read::elf::{ElfFile64, ProgramHeader},
    };
    let bytes = fs::read(path).unwrap();
    let elf = ElfFile64::<LE>::parse(bytes.as_slice()).unwrap();
    for ph in elf.elf_program_headers() {
        if ph.p_type(LE) == PT_LOAD {
            let flags = ph.p_flags(LE);
            assert!(
                (flags & PF_W) == 0 || (flags & PF_X) == 0,
                "{}: PT_LOAD is RWX ({:#x})",
                path.display(),
                flags
            );
        }
    }
}

#[test]
fn pure_code_rust_threads_tls_unwind_and_lto_compress_with_wx() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("threads.rs");
    fs::write(
        &src,
        r#"
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

thread_local! {
    static TLS_VAL: Cell<u64> = const { Cell::new(17) };
}

struct DropCounter;
impl Drop for DropCounter {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

static DROPS: AtomicUsize = AtomicUsize::new(0);

fn main() {
    let mut handles = Vec::new();
    for i in 0..4u64 {
        handles.push(thread::spawn(move || {
            TLS_VAL.with(|c| c.set(c.get() + i * 10));
            let res = catch_unwind(AssertUnwindSafe(|| {
                let _guard = DropCounter;
                if i % 2 == 1 {
                    panic!("unwind test {}", i);
                }
                TLS_VAL.with(|c| c.get())
            }));
            res.unwrap_or_else(|_| TLS_VAL.with(|c| c.get() + 1000))
        }));
    }
    let mut sum = 0u64;
    for h in handles {
        sum += h.join().unwrap();
    }
    println!("sum={} drops={}", sum, DROPS.load(Ordering::SeqCst));
}

#[test]
fn threaded_program() {
    main();
}
"#,
    )
    .unwrap();

    let native = tmp.path().join("native.exe");
    let packed = tmp.path().join("packed.exe");
    let build = |out: &Path, code: &str, jobs: &str, lto: bool, harness: bool| {
        let mut cmd = Command::new("rustc");
        cmd.arg(&src)
            .args([
                "--edition=2024",
                "-Copt-level=2",
                "-Ccodegen-units=1",
                "-Cstrip=symbols",
                "-Cpanic=unwind",
            ])
            .arg(format!("-Clinker={}", packld().display()))
            .arg("-o")
            .arg(out)
            .env("PACKLD_CODE", code)
            .env("PACKLD_ALGORITHM", "plz")
            .env("PACKLD_JOBS", jobs);
        if lto {
            cmd.arg("-Clto=thin");
        }
        if harness {
            // LLD gives the harness a separate executable segment even on
            // hosts where the default linker puts unwind metadata after code
            // in the same load segment.
            cmd.arg("--test")
                .arg("-Clink-arg=-fuse-ld=lld")
                .env("PACKLD_REAL_LINKER", "clang");
        }
        let status = cmd.status().unwrap();
        assert!(status.success(), "rustc failed for {}", out.display());
    };

    let run = |p: &Path, harness: bool| {
        let mut cmd = Command::new(p);
        if harness {
            cmd.args(["--nocapture", "--test-threads=1"]);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{} failed: {:?}", p.display(), out);
        let stdout = String::from_utf8(out.stdout).unwrap();
        if harness {
            assert!(stdout.contains("sum=2128 drops=4"), "{stdout}");
            assert!(stdout.contains("1 passed"), "{stdout}");
        } else {
            assert_eq!(stdout.trim(), "sum=2128 drops=4");
        }
    };

    for (lto, minimum) in [(true, 8192), (false, 16384)] {
        // A 64 KiB-aligned ELF may lack a full page of savings or share the
        // code segment with loader metadata. Check the default link first,
        // then require savings on a larger, separately mapped libtest build.
        for harness in [false, true] {
            build(&native, "off", "1", lto, harness);
            build(&packed, "auto", "1", lto, harness);
            let first = fs::read(&packed).unwrap();
            build(&packed, "auto", "4", lto, harness);
            let second = fs::read(&packed).unwrap();
            assert_eq!(
                blake3::hash(&first),
                blake3::hash(&second),
                "PLZ worker count"
            );

            assert_wx(&native, false);
            assert_wx(&packed, true);
            run(&native, harness);
            run(&packed, harness);
            let original = fs::read(&native).unwrap();
            if !harness && original.len() == first.len() {
                use object::{Object, ObjectSegment};
                let file = object::File::parse(original.as_slice()).unwrap();
                assert_eq!(file.format(), object::BinaryFormat::Elf);
                assert!(file.segments().any(|s| s.align() == 65536));
                assert_eq!(
                    blake3::hash(&first),
                    blake3::hash(&original),
                    "PLZ fallback"
                );
                continue;
            }
            assert!(
                first.len() + minimum < original.len(),
                "expected PLZ ({}) to shrink well below native ({})",
                first.len(),
                original.len()
            );
            break;
        }
    }
}

#[test]
fn pure_code_cpp_exceptions_and_ctors_compress_with_wx() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("main.cpp");
    fs::write(
        &src,
        r#"
#include <cstdio>
#include <stdexcept>
#include <vector>

struct Global {
    int v;
    Global() : v(42) {}
    ~Global() { std::printf("dtor=%d\n", v); }
} g_obj;

int compute(int x) {
    if (x < 0) throw std::runtime_error("neg");
    return x * g_obj.v;
}

int main() {
    std::vector<int> xs = {1, 2, 3, -1, 4};
    int total = 0;
    for (int x : xs) {
        try {
            total += compute(x);
        } catch (const std::runtime_error &) {
            total += 7;
        }
    }
    std::printf("total=%d\n", total);
    return 0;
}
"#,
    )
    .unwrap();

    let Some(cl) = find_msvc_tools::find_tool("x86_64", "cl.exe") else {
        return;
    };
    let obj = tmp.path().join("main.obj");
    let mut compile = cl.to_command();
    let status = compile
        .args(["/nologo", "/EHsc", "/O2", "/MT", "/c"])
        .arg(&src)
        .arg(format!("/Fo{}", obj.display()))
        .status()
        .unwrap();
    assert!(status.success());

    let native = tmp.path().join("cpp-native.exe");
    let packed = tmp.path().join("cpp-packed.exe");
    let build = |out: &Path, code: &str| {
        let mut cmd = Command::new(packld());
        for (k, v) in cl.env() {
            cmd.env(k, v);
        }
        let status = cmd
            .arg("/NOLOGO")
            .arg("/GUARD:NO")
            .arg(format!("/OUT:{}", out.display()))
            .arg(&obj)
            .env("PACKLD_CODE", code)
            .status()
            .unwrap();
        assert!(status.success());
    };
    build(&native, "off");
    build(&packed, "auto");

    assert_wx(&native, false);
    assert_wx(&packed, true);
    assert!(fs::metadata(&packed).unwrap().len() < fs::metadata(&native).unwrap().len());

    let run = |p: &Path| {
        let out = Command::new(p).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let expected = run(&native);
    assert!(expected.contains("total=427"));
    assert!(expected.contains("dtor=42"));
    assert_eq!(run(&packed), expected);
}
