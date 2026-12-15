use object::{
    LittleEndian as LE, Object, ObjectSection, ObjectSymbol, elf::SHT_NOBITS, read::elf::ElfFile64,
};
use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn find_lld() -> PathBuf {
    if let Ok(output) = Command::new("rustc")
        .args(["--print", "target-libdir"])
        .output()
        && output.status.success()
    {
        let lib = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        if let Some(host) = lib.parent() {
            let candidate = host
                .join("bin")
                .join(format!("rust-lld{}", env::consts::EXE_SUFFIX));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(format!("ld.lld{}", env::consts::EXE_SUFFIX))
}

struct Toolchain<'a> {
    clang: &'a Path,
    lld: &'a Path,
    zstd: &'a Path,
}

#[allow(clippy::too_many_arguments)]
fn compile_unit(
    tc: &Toolchain<'_>,
    triple: &str,
    arch: &str,
    os: &str,
    src: &str,
    out_obj: &Path,
    extra_flags: &[&str],
    opt: &str,
) {
    let mut cc = Command::new(tc.clang);
    cc.arg(format!("--target={triple}"))
        .args([
            "-std=c11",
            "-c",
            "-ffreestanding",
            "-fno-ident",
            "-fno-stack-protector",
            "-fno-common",
            "-funwind-tables",
            "-DNDEBUG",
            "-Iruntime/include",
            "-I",
        ])
        .arg(tc.zstd)
        .args(extra_flags);
    if arch == "aarch64" {
        // Freestanding objects have no compiler runtime for outlined atomics.
        cc.arg("-mno-outline-atomics");
    }
    if os == "linux" {
        cc.args(["-fPIC", "-fvisibility=hidden", "-fno-plt"]);
        cc.arg(if arch == "aarch64" {
            "-mbranch-protection=standard"
        } else {
            "-fcf-protection=full"
        });
    }
    let status = cc
        .arg(opt)
        .arg(src)
        .arg("-o")
        .arg(out_obj)
        .status()
        .expect("Clang is required to build packld runtime objects");
    assert!(status.success(), "could not compile {src} for {triple}");
}

fn build_stub(
    tc: &Toolchain<'_>,
    out: &Path,
    arch: &str,
    os: &str,
    codec: &str,
) -> (Vec<u8>, usize, Option<usize>) {
    let triple = format!("{arch}-unknown-linux-gnu");
    let mut cflags = vec![
        "-fPIC",
        "-fvisibility=hidden",
        "-fno-builtin",
        "-fno-jump-tables",
        "-fno-asynchronous-unwind-tables",
        "-fno-unwind-tables",
        "-ffunction-sections",
        "-fdata-sections",
        "-DPACKLD_STUB_BUILD",
    ];
    // Both targets have baseline SIMD. The Windows entry helper and worker
    // use the Microsoft ABI to preserve nonvolatile vector registers.
    if codec == "zstd" {
        cflags.push("-DPACKLD_STUB_ZSTD");
    }
    if arch == "aarch64" {
        cflags.push("-ffixed-x18");
    } else if os == "windows" {
        cflags.push("-mno-red-zone");
    }

    let stub_src = if os == "windows" {
        "runtime/stub_pe.c"
    } else {
        "runtime/stub_elf.c"
    };
    let stub_obj = out.join(format!("{arch}-{os}-{codec}-stub.o"));
    let dec_obj = out.join(format!("{arch}-{os}-{codec}-dec.o"));
    let bcj_obj = out.join(format!("{arch}-{os}-{codec}-bcj.o"));
    let linked = out.join(format!("{arch}-{os}-{codec}-stub.elf"));

    // Keep the entry and scheduling code small. Decoder loops have their
    // own optimization levels and are linked into the same stub below.
    compile_unit(
        tc, &triple, arch, "stub", stub_src, &stub_obj, &cflags, "-Oz",
    );
    compile_unit(
        tc,
        &triple,
        arch,
        "stub",
        &format!("runtime/{codec}.c"),
        &dec_obj,
        &cflags,
        if codec == "misa77" { "-O2" } else { "-Os" },
    );

    compile_unit(
        tc,
        &triple,
        arch,
        "stub",
        "runtime/bcj.c",
        &bcj_obj,
        &cflags,
        "-O2",
    );

    let entry = if os == "windows" {
        "packld_pe_entry"
    } else {
        "packld_elf_entry"
    };
    let mut cmd = Command::new(tc.lld);
    cmd.args([
        "-flavor",
        "gnu",
        "-pie",
        "-Bsymbolic",
        "--no-undefined",
        "--gc-sections",
        "-e",
        entry,
    ]);
    if os == "windows" {
        cmd.args(["-u", "packld_pe_tls"]);
    }
    let status = cmd
        .args(["-T", "runtime/stub.ld"])
        .arg(&stub_obj)
        .arg(&dec_obj)
        .arg(&bcj_obj)
        .arg("-o")
        .arg(&linked)
        .status()
        .expect("rust-lld or ld.lld is required to link packld code stubs");
    assert!(status.success(), "could not link stub {arch}-{os}-{codec}");

    let elf_bytes = fs::read(&linked).unwrap();
    let elf = ElfFile64::<LE>::parse(elf_bytes.as_slice()).unwrap();

    for sec in elf.sections() {
        let name = sec.name().unwrap_or("");
        assert!(
            !matches!(
                name,
                ".rela.dyn" | ".rel.dyn" | ".got" | ".got.plt" | ".plt"
            ),
            "stub {arch}-{os}-{codec} has forbidden dynamic section {name}"
        );
        assert!(
            !sec.elf_section_header().sh_type.get(LE).eq(&SHT_NOBITS) || name.is_empty(),
            "stub {arch}-{os}-{codec} has forbidden NOBITS section {name}"
        );
        assert!(
            !matches!(name, ".data" | ".bss") && !name.starts_with(".data."),
            "stub {arch}-{os}-{codec} has writable section {name}"
        );
    }
    assert_eq!(
        elf.dynamic_relocations().map_or(0, |it| it.count()),
        0,
        "stub {arch}-{os}-{codec} must have zero dynamic relocations"
    );

    let text = elf
        .section_by_name(".text")
        .expect("missing .text in stub ELF");
    assert_eq!(text.address(), 0, "stub .text must start at vaddr 0");
    let text_data = text.data().unwrap();
    let mut blob = text_data.to_vec();
    if let Some(rodata) = elf.section_by_name(".rodata") {
        let ro_addr = rodata.address() as usize;
        assert!(ro_addr >= blob.len(), "stub .rodata overlaps .text");
        blob.resize(ro_addr, 0);
        blob.extend_from_slice(rodata.data().unwrap());
    }
    assert!(
        blob.len() >= 512,
        "stub {arch}-{os}-{codec} blob too small ({} bytes) - decoder likely stripped",
        blob.len()
    );

    let cfg_off = elf
        .symbols()
        .find(|s| s.name() == Ok("packld_stub_cfg"))
        .expect("missing packld_stub_cfg symbol")
        .address() as usize;
    let tls_off = if os == "windows" {
        Some(
            elf.symbols()
                .find(|s| s.name() == Ok("packld_pe_tls"))
                .expect("missing packld_pe_tls symbol")
                .address() as usize,
        )
    } else {
        None
    };

    (blob, cfg_off, tls_off)
}

fn main() {
    println!("cargo:rerun-if-changed=runtime");
    println!("cargo:rerun-if-env-changed=PACKLD_CLANG");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let zstd = PathBuf::from(env::var_os("DEP_ZSTD_INCLUDE").unwrap());
    assert!(
        zstd.join("decompress/zstd_decompress.c").is_file(),
        "packld requires the vendored zstd sources. Unset ZSTD_SYS_USE_PKG_CONFIG."
    );
    let clang = PathBuf::from(env::var_os("PACKLD_CLANG").unwrap_or_else(|| "clang".into()));
    let lld = find_lld();
    let tc = Toolchain {
        clang: &clang,
        lld: &lld,
        zstd: &zstd,
    };
    let mut bundle = Vec::new();
    let mut ranges = String::new();

    for arch in ["x86_64", "aarch64"] {
        for os in ["linux", "windows"] {
            let triple = format!("{arch}-unknown-{os}-gnu");
            for unit in ["init", "shared", "library", "zig_library", "zstd", "misa77"] {
                let shared = matches!(unit, "shared" | "library" | "zig_library");
                if shared && os == "windows" {
                    continue;
                }
                let file = out.join(format!("{arch}-{os}-{unit}.o"));
                let mut extra = Vec::new();
                if shared {
                    extra.push("-DPACKLD_SHARED");
                }
                if matches!(unit, "library" | "zig_library") {
                    extra.push("-DPACKLD_AOT_LIBRARY");
                }
                if unit == "zig_library" {
                    extra.push("-DPACKLD_AOT_ZIG");
                }
                let src = if shared { "init" } else { unit };
                compile_unit(
                    &tc,
                    &triple,
                    arch,
                    os,
                    &format!("runtime/{src}.c"),
                    &file,
                    &extra,
                    if unit == "zstd" { "-Os" } else { "-O2" },
                );
                let mut bytes = fs::read(&file).unwrap();
                if os == "windows" {
                    bytes[4..8].fill(0); // COFF TimeDateStamp
                }
                let name = format!("{arch}_{os}_{unit}").to_ascii_uppercase();
                let offset = bundle.len();
                bundle.extend_from_slice(&bytes);
                writeln!(
                    ranges,
                    "const {name}: std::ops::Range<usize> = {offset}..{};",
                    bundle.len()
                )
                .unwrap();
            }

            for codec in ["zstd", "misa77"] {
                let (blob, cfg_off, tls_off) = build_stub(&tc, &out, arch, os, codec);
                let name = format!("{arch}_{os}_{codec}_STUB").to_ascii_uppercase();
                let offset = bundle.len();
                bundle.extend_from_slice(&blob);
                writeln!(
                    ranges,
                    "const {name}: std::ops::Range<usize> = {offset}..{};",
                    bundle.len()
                )
                .unwrap();
                writeln!(ranges, "const {name}_CFG: usize = {cfg_off};").unwrap();
                if let Some(tls) = tls_off {
                    writeln!(ranges, "const {name}_TLS: usize = {tls};").unwrap();
                }
            }
        }
    }

    writeln!(ranges, "const BUNDLE_LEN: usize = {};", bundle.len()).unwrap();
    fs::write(out.join("runtime.bin"), bundle).unwrap();
    fs::write(out.join("ranges.rs"), ranges).unwrap();
}
