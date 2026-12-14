use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=runtime");
    println!("cargo:rerun-if-env-changed=PACKLD_CLANG");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let zstd = PathBuf::from(env::var_os("DEP_ZSTD_INCLUDE").unwrap());
    assert!(
        zstd.join("decompress/zstd_decompress.c").is_file(),
        "packld requires the vendored zstd sources. Unset ZSTD_SYS_USE_PKG_CONFIG."
    );
    let clang = env::var_os("PACKLD_CLANG").unwrap_or_else(|| "clang".into());
    for arch in ["x86_64", "aarch64"] {
        for os in ["linux", "windows"] {
            let triple = format!("{arch}-unknown-{os}-gnu");
            for unit in ["init", "shared", "zstd", "misa77"] {
                if unit == "shared" && os == "windows" {
                    continue;
                }
                let file = out.join(format!("{arch}-{os}-{unit}.o"));
                let mut cc = Command::new(&clang);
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
                    .arg(&zstd);
                if os == "linux" {
                    cc.args(["-fPIC", "-fvisibility=hidden"]);
                    cc.arg(if arch == "aarch64" {
                        "-mbranch-protection=standard"
                    } else {
                        "-fcf-protection=full"
                    });
                }
                if unit == "shared" {
                    cc.arg("-DPACKLD_SHARED");
                }
                let src = if unit == "shared" { "init" } else { unit };
                let status = cc
                    .arg(if unit == "zstd" { "-Os" } else { "-O2" })
                    .arg(format!("runtime/{src}.c"))
                    .arg("-o")
                    .arg(&file)
                    .status()
                    .expect("Clang is required to build packld's target data initializers");
                assert!(status.success(), "could not compile {unit} for {triple}");
                if os == "windows" {
                    let mut bytes = fs::read(&file).unwrap();
                    bytes[4..8].fill(0); // COFF TimeDateStamp
                    fs::write(file, bytes).unwrap();
                }
            }
        }
    }
}
