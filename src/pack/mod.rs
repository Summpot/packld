pub mod archive;
mod coff;
mod elf;

use crate::config::{Codec, Data, DebugFormat};
use anyhow::{Result, ensure};

include!(concat!(env!("OUT_DIR"), "/ranges.rs"));
const _: usize = BUNDLE_LEN;
static TEMPLATES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime.bin"));
pub use archive::materialize as materialize_thin;

/// Enough for ELF identification, regular COFF and the complete BigObj header.
pub const PROBE_BYTES: usize = size_of::<::object::pe::AnonObjectHeaderBigobj>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    LinuxX64,
    LinuxArm64,
    WindowsX64,
    WindowsArm64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Executable,
    Shared,
    NativeAotLibrary,
    ZigAotLibrary,
}

impl Target {
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x7fELF\x02\x01") && bytes.get(16..18)? == [1, 0] {
            match bytes.get(18..20)? {
                [62, 0] => Some(Self::LinuxX64),
                [183, 0] => Some(Self::LinuxArm64),
                _ => None,
            }
        } else {
            coff::target(bytes)
        }
    }

    pub fn windows(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::WindowsArm64)
    }

    pub fn arm(self) -> bool {
        matches!(self, Self::LinuxArm64 | Self::WindowsArm64)
    }

    pub fn runtime(self, codec: Codec, runtime: Runtime) -> [&'static [u8]; 2] {
        let (init, zstd, misa77) = match self {
            Self::WindowsX64 => (
                X86_64_WINDOWS_INIT,
                X86_64_WINDOWS_ZSTD,
                X86_64_WINDOWS_MISA77,
            ),
            Self::WindowsArm64 => (
                AARCH64_WINDOWS_INIT,
                AARCH64_WINDOWS_ZSTD,
                AARCH64_WINDOWS_MISA77,
            ),
            Self::LinuxX64 => (
                match runtime {
                    Runtime::Executable => X86_64_LINUX_INIT,
                    Runtime::Shared => X86_64_LINUX_SHARED,
                    Runtime::NativeAotLibrary => X86_64_LINUX_LIBRARY,
                    Runtime::ZigAotLibrary => X86_64_LINUX_ZIG_LIBRARY,
                },
                X86_64_LINUX_ZSTD,
                X86_64_LINUX_MISA77,
            ),
            Self::LinuxArm64 => (
                match runtime {
                    Runtime::Executable => AARCH64_LINUX_INIT,
                    Runtime::Shared => AARCH64_LINUX_SHARED,
                    Runtime::NativeAotLibrary => AARCH64_LINUX_LIBRARY,
                    Runtime::ZigAotLibrary => AARCH64_LINUX_ZIG_LIBRARY,
                },
                AARCH64_LINUX_ZSTD,
                AARCH64_LINUX_MISA77,
            ),
        };
        let decoder = match codec {
            Codec::Zstd(_) => zstd,
            Codec::Misa77(_) => misa77,
        };
        [&TEMPLATES[init], &TEMPLATES[decoder]]
    }

    pub fn stub(self, codec: Codec) -> Stub {
        let (range, cfg_offset, tls_offset) = match (self, codec) {
            (Self::WindowsX64, Codec::Zstd(_)) => (
                X86_64_WINDOWS_ZSTD_STUB,
                X86_64_WINDOWS_ZSTD_STUB_CFG,
                Some(X86_64_WINDOWS_ZSTD_STUB_TLS),
            ),
            (Self::WindowsX64, Codec::Misa77(_)) => (
                X86_64_WINDOWS_MISA77_STUB,
                X86_64_WINDOWS_MISA77_STUB_CFG,
                Some(X86_64_WINDOWS_MISA77_STUB_TLS),
            ),
            (Self::WindowsArm64, Codec::Zstd(_)) => (
                AARCH64_WINDOWS_ZSTD_STUB,
                AARCH64_WINDOWS_ZSTD_STUB_CFG,
                Some(AARCH64_WINDOWS_ZSTD_STUB_TLS),
            ),
            (Self::WindowsArm64, Codec::Misa77(_)) => (
                AARCH64_WINDOWS_MISA77_STUB,
                AARCH64_WINDOWS_MISA77_STUB_CFG,
                Some(AARCH64_WINDOWS_MISA77_STUB_TLS),
            ),
            (Self::LinuxX64, Codec::Zstd(_)) => {
                (X86_64_LINUX_ZSTD_STUB, X86_64_LINUX_ZSTD_STUB_CFG, None)
            }
            (Self::LinuxX64, Codec::Misa77(_)) => {
                (X86_64_LINUX_MISA77_STUB, X86_64_LINUX_MISA77_STUB_CFG, None)
            }
            (Self::LinuxArm64, Codec::Zstd(_)) => {
                (AARCH64_LINUX_ZSTD_STUB, AARCH64_LINUX_ZSTD_STUB_CFG, None)
            }
            (Self::LinuxArm64, Codec::Misa77(_)) => (
                AARCH64_LINUX_MISA77_STUB,
                AARCH64_LINUX_MISA77_STUB_CFG,
                None,
            ),
        };
        Stub {
            bytes: &TEMPLATES[range],
            cfg_offset,
            tls_offset,
        }
    }
}

pub struct Stub {
    pub bytes: &'static [u8],
    pub cfg_offset: usize,
    pub tls_offset: Option<usize>,
}

#[derive(Clone, Copy)]
pub struct Policy {
    pub codec: Codec,
    pub shuffle: bool,
    pub min_bytes: usize,
    pub group_readonly: bool,
    pub data: Data,
    pub debug: DebugFormat,
    pub shared: bool,
    pub native_aot: bool,
    pub local_cpu_features: bool,
    pub gnu: bool,
    pub input_index: usize,
    pub member_offset: usize,
}

impl Policy {
    fn section_min(&self, target: Target, readonly: bool) -> usize {
        if self.group_readonly && readonly {
            // AArch64 ELF read-only assets need their own 64 KiB page.
            if target == Target::LinuxArm64 {
                64 * 1024
            } else {
                16 * 1024
            }
        } else {
            self.min_bytes
        }
    }

    fn min_saving(&self, readonly: bool) -> usize {
        if self.group_readonly && readonly {
            4096
        } else {
            self.codec.decoder_cost()
        }
    }

    /// The decoder is shared by every record. Preserve lazy archive extraction
    /// by testing the budget independently for each object, including members.
    fn worthwhile(&self, raw: u64, packed: u64) -> bool {
        raw >= self.min_bytes as u64
            && raw.saturating_sub(packed) > self.codec.decoder_cost() as u64
    }

    fn eligible(&self, name: &[u8], size: usize) -> bool {
        if self.data == Data::Off {
            return false;
        }
        if name == b".packld" || name.starts_with(b".packld.") {
            return size >= self.min_bytes;
        }
        self.data == Data::Auto
            && [b".rodata".as_slice(), b".rdata", b".data"]
                .iter()
                .any(|prefix| {
                    name.strip_prefix(*prefix).is_some_and(|rest| {
                        (rest.is_empty() || rest.starts_with(b".") || rest.starts_with(b"$"))
                            && !rest.starts_with(b".rel")
                    })
                })
    }
}

#[derive(Debug, Default)]
pub struct Stats {
    pub target: Option<Target>,
    pub assets: u64,
    pub fixups: u64,
    pub shuffle_saved: u64,
    pub dwarf: u64,
    pub members: u64,
    pub raw: u64,
    pub packed: u64,
    pub keep: Vec<String>,
}

impl Stats {
    fn section(&mut self, target: Target, before: usize, after: usize, data: bool) {
        self.target = Some(target);
        self.raw += before as u64;
        self.packed += after as u64;
        if data {
            self.assets += 1;
        } else {
            self.dwarf += 1;
        }
    }

    pub fn merge(&mut self, other: Self) -> Result<()> {
        if let Some(target) = other.target {
            ensure!(
                self.target.is_none_or(|prev| prev == target),
                "mixed architectures in compressed inputs"
            );
            self.target = Some(target);
        }
        self.raw += other.raw;
        self.packed += other.packed;
        self.assets += other.assets;
        self.fixups += other.fixups;
        self.shuffle_saved += other.shuffle_saved;
        self.dwarf += other.dwarf;
        self.members += other.members;
        self.keep.extend(other.keep);
        Ok(())
    }
}

#[derive(Debug)]
pub struct Changed {
    pub bytes: Vec<u8>,
    pub stats: Stats,
}

pub fn is_bitcode(bytes: &[u8]) -> bool {
    bytes.starts_with(b"BC\xc0\xde") || bytes.starts_with(b"\xde\xc0\x17\x0b")
}

/// LLVM archives do not necessarily have a standalone bitcode input beside
/// them. Look at member headers without changing the archive's lazy index.
pub fn contains_bitcode<'a, R: ::object::read::ReadRef<'a>>(bytes: R) -> bool {
    let Ok(magic) = bytes.read_bytes_at(0, 4) else {
        return false;
    };
    if magic != b"!<ar" {
        return is_bitcode(magic);
    }
    let Ok(file) = ::object::read::archive::ArchiveFile::parse(bytes) else {
        return false;
    };
    file.members().flatten().any(|member| {
        let (offset, size) = member.file_range();
        size >= 4 && bytes.read_bytes_at(offset, 4).is_ok_and(is_bitcode)
    })
}

/// Reject inputs using section headers only when even the upper bound on
/// eligible data is too small. Full object validation precedes every edit.
pub fn possible<'a>(
    input: impl ::object::read::ReadRef<'a>,
    offset: usize,
    size: usize,
    magic: &[u8],
    policy: &Policy,
) -> bool {
    match Target::detect(magic) {
        Some(target) if target.windows() => {
            policy.data != Data::Off
                && size >= policy.min_bytes
                && coff::possible(input, offset, size, magic, target, policy)
        }
        Some(target) => {
            size >= 4096
                && (policy.debug != DebugFormat::Off
                    || (policy.data != Data::Off && size >= policy.min_bytes))
                && elf::possible(input, offset, size, target, policy)
        }
        None => false,
    }
}

pub fn object(bytes: &[u8], policy: &Policy) -> Result<Option<Changed>> {
    match Target::detect(bytes) {
        Some(Target::LinuxX64 | Target::LinuxArm64) => elf::transform(bytes, policy),
        Some(target @ (Target::WindowsX64 | Target::WindowsArm64))
            if bytes.len() >= policy.min_bytes && policy.data != Data::Off =>
        {
            coff::transform(bytes, target, policy)
        }
        _ => Ok(None),
    }
}
