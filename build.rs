use object::{
    LittleEndian as LE, Object, ObjectSection, ObjectSymbol, elf::SHT_NOBITS, read::elf::ElfFile64,
};
use std::{
    collections::HashMap,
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
}

fn compile_unit(
    tc: &Toolchain<'_>,
    triple: &str,
    arch: &str,
    os: &str,
    src: &str,
    out_obj: &Path,
    extra_flags: &[&str],
) {
    let mut cc = Command::new(tc.clang);
    if src.ends_with(".S") {
        let status = cc
            .arg(format!("--target={triple}"))
            .args(["-c", "-Iruntime"])
            .args(extra_flags)
            .arg(src)
            .arg("-o")
            .arg(out_obj)
            .status()
            .unwrap();
        assert!(status.success(), "could not assemble {src} for {triple}");
        return;
    }
    let plz = src == "runtime/plz.c";
    let assembly = out_obj.with_extension("s");
    cc.arg(format!("--target={triple}"))
        .args([
            "-Oz",
            "-std=c11",
            "-ffreestanding",
            "-fno-ident",
            "-fno-stack-protector",
            "-fno-common",
            "-funwind-tables",
            "-DNDEBUG",
            "-Iruntime/include",
        ])
        .args(extra_flags);
    if plz {
        cc.args(["-S", "-DPACKLD_PLZ_ASM"]);
    } else {
        cc.arg("-c");
    }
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
        .arg(src)
        .arg("-o")
        .arg(if plz { &assembly } else { out_obj })
        .status()
        .expect("Clang is required to build packld runtime objects");
    assert!(status.success(), "could not compile {src} for {triple}");
    if plz {
        // Stage A needs a single relocatable COFF or ELF unit. Assemble
        // the compiler output and the kernels into the same .text so the
        // entire early decoder stays inside the native executable prefix.
        let joined = out_obj.with_extension("asm.S");
        let file = assembly.file_name().unwrap().to_str().unwrap();
        fs::write(
            &joined,
            format!(".include \"{file}\"\n#include \"plz_{arch}.S\"\n"),
        )
        .unwrap();
        let status = Command::new(tc.clang)
            .arg(format!("--target={triple}"))
            .args(["-c", "-Iruntime", "-I"])
            .arg(out_obj.parent().unwrap())
            .args(extra_flags)
            .arg(joined)
            .arg("-o")
            .arg(out_obj)
            .status()
            .unwrap();
        assert!(status.success(), "could not assemble PLZ for {triple}");
    }
}

fn build_stub(
    tc: &Toolchain<'_>,
    out: &Path,
    arch: &str,
    os: &str,
    variant: &str,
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
    if os == "windows" {
        cflags.push("-DPACKLD_PLZ_PE");
    }
    match variant {
        "plz_single" => cflags.extend(["-DPACKLD_STUB_SINGLE", "-DPACKLD_PLZ_DIRECT"]),
        "plz_lazy" => cflags.push("-DPACKLD_PLZ_LAZY"),
        "plz" => {}
        _ => unreachable!(),
    }
    if arch == "aarch64" {
        cflags.push("-ffixed-x18");
    } else if os == "windows" {
        // Only the handwritten loops use XMM registers. This keeps the
        // Win64 callbacks from spilling XMM6..15 around every SysV call.
        cflags.extend(["-mno-red-zone", "-mgeneral-regs-only"]);
    }

    let compact = variant == "plz_single" && arch == "x86_64";
    let stub_src = if compact {
        "runtime/stub_pe_x86_64.S"
    } else if os == "windows" {
        "runtime/stub_pe.c"
    } else {
        "runtime/stub_elf.c"
    };
    let dec_src = if compact {
        "runtime/plz_x86_64.S"
    } else {
        "runtime/plz.c"
    };
    let stub_obj = out.join(format!("{arch}-{os}-{variant}-stub.o"));
    let dec_obj = out.join(format!("{arch}-{os}-{variant}-dec.o"));
    let bcj_obj = out.join(format!("{arch}-{os}-{variant}-bcj.o"));
    let linked = out.join(format!("{arch}-{os}-{variant}-stub.elf"));

    for (src, obj) in [(stub_src, &stub_obj), (dec_src, &dec_obj)] {
        compile_unit(tc, &triple, arch, "stub", src, obj, &cflags);
    }
    if !compact {
        compile_unit(
            tc,
            &triple,
            arch,
            "stub",
            if arch == "x86_64" {
                "runtime/bcj_x86_64.S"
            } else {
                "runtime/bcj.c"
            },
            &bcj_obj,
            &cflags,
        );
    }
    let entry = if os == "windows" {
        "packld_pe_entry"
    } else {
        "packld_elf_entry"
    };
    let mut cmd = Command::new(tc.lld);
    cmd.args([
        "-flavor",
        "gnu",
        if compact { "-static" } else { "-pie" },
        "-Bsymbolic",
        "--no-undefined",
        "--gc-sections",
        "-e",
        entry,
    ]);
    if os == "windows" {
        cmd.args(["-u", "packld_pe_tls"]);
    }
    if compact {
        // The compact image is a single .text section without ELF dynamic
        // metadata. Retain its link-time relocations to verify PIC below.
        cmd.arg("--emit-relocs");
    }
    cmd.args(["-T", "runtime/stub.ld"])
        .arg(&stub_obj)
        .arg(&dec_obj);
    if !compact {
        cmd.arg(&bcj_obj);
    }
    let status = cmd
        .arg("-o")
        .arg(&linked)
        .status()
        .expect("rust-lld or ld.lld is required to link packld code stubs");
    assert!(
        status.success(),
        "could not link stub {arch}-{os}-{variant}"
    );

    let elf_bytes = fs::read(&linked).unwrap();
    let elf = ElfFile64::<LE>::parse(elf_bytes.as_slice()).unwrap();

    for sec in elf.sections() {
        let name = sec.name().unwrap_or("");
        assert!(
            !matches!(
                name,
                ".rela.dyn" | ".rel.dyn" | ".got" | ".got.plt" | ".plt"
            ),
            "stub {arch}-{os}-{variant} has forbidden dynamic section {name}"
        );
        assert!(
            !sec.elf_section_header().sh_type.get(LE).eq(&SHT_NOBITS) || name.is_empty(),
            "stub {arch}-{os}-{variant} has forbidden NOBITS section {name}"
        );
        assert!(
            !matches!(name, ".data" | ".bss") && !name.starts_with(".data."),
            "stub {arch}-{os}-{variant} has writable section {name}"
        );
    }
    assert_eq!(
        elf.dynamic_relocations().map_or(0, |it| it.count()),
        0,
        "stub {arch}-{os}-{variant} must have zero dynamic relocations"
    );

    let text = elf
        .section_by_name(".text")
        .expect("missing .text in stub ELF");
    assert_eq!(text.address(), 0, "stub .text must start at vaddr 0");
    let text_data = text.data().unwrap();
    if compact {
        for (_, fixup) in text.relocations() {
            assert!(
                matches!(
                    fixup.kind(),
                    object::RelocationKind::Relative | object::RelocationKind::PltRelative
                ),
                "non-relative compact PE reference: {fixup:?}"
            );
        }
    }
    let mut blob = text_data.to_vec();
    if let Some(rodata) = elf.section_by_name(".rodata") {
        let ro_addr = rodata.address() as usize;
        assert!(ro_addr >= blob.len(), "stub .rodata overlaps .text");
        blob.resize(ro_addr, 0);
        blob.extend_from_slice(rodata.data().unwrap());
    }
    assert!(
        blob.len() >= 512,
        "stub {arch}-{os}-{variant} blob too small ({} bytes) - decoder likely stripped",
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

// Stubs stay contiguous for direct image patching. Relocatable objects
// can reuse byte ranges from earlier objects and stubs, including the
// same decoder kernels in ELF and COFF and the common initializer code.
const CHUNK: usize = 64;
#[derive(Default)]
struct Bundle {
    bytes: Vec<u8>,
    index: HashMap<[u8; CHUNK], usize>,
}

impl Bundle {
    fn append(&mut self, data: &[u8]) -> (usize, usize) {
        let start = self.bytes.len();
        for (i, key) in data.windows(CHUNK).enumerate().step_by(8) {
            self.index
                .entry(key.try_into().unwrap())
                .or_insert(start + i);
        }
        self.bytes.extend_from_slice(data);
        (start, self.bytes.len())
    }

    fn object(&mut self, data: &[u8]) -> Vec<(usize, usize)> {
        let mut pieces = Vec::new();
        let mut cursor = 0;
        let mut start = 0;
        while let Some(key) = data.get(cursor..cursor + CHUNK) {
            let Some(&offset) = self.index.get(key) else {
                cursor += 1;
                continue;
            };
            let len = CHUNK
                + self.bytes[offset + CHUNK..]
                    .iter()
                    .zip(&data[cursor + CHUNK..])
                    .take_while(|(a, b)| a == b)
                    .count();
            if start < cursor {
                pieces.push(self.append(&data[start..cursor]));
            }
            pieces.push((offset, offset + len));
            cursor += len;
            start = cursor;
        }
        if start < data.len() {
            pieces.push(self.append(&data[start..]));
        }
        pieces
    }
}

fn main() {
    println!("cargo:rerun-if-changed=runtime");
    println!("cargo:rerun-if-env-changed=PACKLD_CLANG");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let clang = PathBuf::from(env::var_os("PACKLD_CLANG").unwrap_or_else(|| "clang".into()));
    let lld = find_lld();
    let tc = Toolchain {
        clang: &clang,
        lld: &lld,
    };
    let mut bundle = Bundle::default();
    let mut ranges = String::new();

    for arch in ["x86_64", "aarch64"] {
        for os in ["linux", "windows"] {
            let triple = format!("{arch}-unknown-{os}-gnu");
            for unit in ["init", "shared", "library", "zig_library", "plz"] {
                let shared = matches!(unit, "shared" | "library" | "zig_library");
                if shared && os == "windows" {
                    continue;
                }
                let file = out.join(format!("{arch}-{os}-{unit}.o"));
                let mut extra = Vec::new();
                if unit == "plz" && os == "windows" {
                    extra.push("-DPACKLD_PLZ_PE");
                }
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
                );
                let mut bytes = fs::read(&file).unwrap();
                if os == "windows" {
                    bytes[4..8].fill(0); // COFF TimeDateStamp
                }
                let name = format!("{arch}_{os}_{unit}").to_ascii_uppercase();
                let pieces = bundle.object(&bytes);
                let rebuilt = pieces.iter().flat_map(|&(a, b)| &bundle.bytes[a..b]);
                assert!(rebuilt.eq(&bytes), "invalid runtime object {name}");
                writeln!(ranges, "const {name}: &[(usize, usize)] = &{pieces:?};").unwrap();
            }

            for variant in ["plz", "plz_single", "plz_lazy"] {
                if variant == "plz_single" && os != "windows" {
                    continue;
                }
                let (blob, cfg_off, tls_off) = build_stub(&tc, &out, arch, os, variant);
                let name = format!("{arch}_{os}_{variant}_STUB").to_ascii_uppercase();
                let (start, end) = bundle.append(&blob);
                writeln!(
                    ranges,
                    "const {name}: std::ops::Range<usize> = {start}..{end};"
                )
                .unwrap();
                writeln!(ranges, "const {name}_CFG: usize = {cfg_off};").unwrap();
                if let Some(tls) = tls_off {
                    writeln!(ranges, "const {name}_TLS: usize = {tls};").unwrap();
                }
            }
        }
    }

    writeln!(ranges, "const BUNDLE_LEN: usize = {};", bundle.bytes.len()).unwrap();
    fs::write(out.join("runtime.bin"), bundle.bytes).unwrap();
    fs::write(out.join("ranges.rs"), ranges).unwrap();
}
