#![forbid(unsafe_code)]
mod args;
mod codec;
mod config;
mod driver;
mod image;
mod pack;
mod response;

use std::{env, process};

fn main() {
    let mut args = env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let args: Vec<_> = args.collect();
    if args.len() == 1 && args[0] == "--packld-cargo-config" {
        print!("{}", include_str!("../cargo-packld.toml"));
        return;
    }
    if args.len() == 1 && args[0] == "--packld-help" {
        println!(
            "packld {}\nUsage: packld [native linker arguments]\n\
            packld --packld-cargo-config  Print Cargo and cargo-zigbuild configuration\n\
            Target compiler drivers can be selected with CC_<target_triple>.\n\
            PACKLD_REAL_LINKER=program   PACKLD_FLAVOR=auto|cc|ld|msvc\n\
            PACKLD_ALGORITHM=plz         PACKLD_JOBS=number\n\
            PACKLD_EFFORT=fast|balanced|max (default balanced)\n\
            PACKLD_DECODE_JOBS=auto|1..8 (PE startup, including the entry thread)\n\
            PACKLD_BCJ=auto|on|off       Try block-local branch compression\n\
            PACKLD_SHUFFLE=1|0           Try delta and byte shuffle for read-only tables\n\
            PACKLD_CODE_PREFIX=bytes     Keep a native prefix of the code section\n\
            PACKLD_LAZY_CODE=off|on|prefetch (PLZ executables, default off)\n\
            PACKLD_CODE=auto|off         PACKLD_DATA=auto|marked|off\n\
            PACKLD_MIN_BYTES=number      PACKLD_DEBUG=auto|zlib|off\n\
            PACKLD_DETERMINISTIC=1       PACKLD_TRACE=1 PACKLD_DISABLE=1\n\
            Unset PACKLD_MIN_BYTES to group read-only tables by object (128 KiB).",
            env!("CARGO_PKG_VERSION")
        );
        return;
    }
    if args.len() == 1 && args[0] == "--packld-version" {
        println!("packld {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    match driver::run(argv0, args) {
        Ok(status) => {
            if let Some(code) = status.code() {
                process::exit(code);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                process::exit(128 + status.signal().unwrap_or(1));
            }
            #[cfg(not(unix))]
            process::exit(1);
        }
        Err(error) => {
            eprintln!("packld: {error:#}");
            process::exit(1);
        }
    }
}
