mod archive;
mod coff;
mod elf;

use crate::config::{Codec, Data, DebugFormat};
use anyhow::{Result, ensure};
pub use archive::materialize as materialize_thin;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    LinuxX64,
    LinuxArm64,
    WindowsX64,
    WindowsArm64,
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
            match bytes.get(..2)? {
                [0x64, 0x86] => Some(Self::WindowsX64),
                [0x64, 0xaa] => Some(Self::WindowsArm64),
                _ => None,
            }
        }
    }

    pub fn windows(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::WindowsArm64)
    }

    pub fn arm(self) -> bool {
        matches!(self, Self::LinuxArm64 | Self::WindowsArm64)
    }

    pub fn runtime(self, codec: Codec, shared: bool) -> [&'static [u8]; 2] {
        macro_rules! rt {
            ($triple:literal, $init:literal) => {{
                let init = include_bytes!(concat!(env!("OUT_DIR"), "/", $triple, "-", $init, ".o"));
                let decoder: &[u8] = match codec {
                    Codec::Zstd(_) => {
                        include_bytes!(concat!(env!("OUT_DIR"), "/", $triple, "-zstd.o"))
                    }
                    Codec::Misa77(_) => {
                        include_bytes!(concat!(env!("OUT_DIR"), "/", $triple, "-misa77.o"))
                    }
                };
                [init, decoder]
            }};
        }
        match self {
            Self::WindowsX64 => rt!("x86_64-windows", "init"),
            Self::WindowsArm64 => rt!("aarch64-windows", "init"),
            Self::LinuxX64 if shared => rt!("x86_64-linux", "shared"),
            Self::LinuxArm64 if shared => rt!("aarch64-linux", "shared"),
            Self::LinuxX64 => rt!("x86_64-linux", "init"),
            Self::LinuxArm64 => rt!("aarch64-linux", "init"),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Policy {
    pub codec: Codec,
    pub min_bytes: usize,
    pub data: Data,
    pub debug: DebugFormat,
    pub shared: bool,
    pub gnu: bool,
    pub input_index: usize,
    pub member_offset: usize,
}

impl Policy {
    fn eligible(&self, name: &[u8], size: usize) -> bool {
        if size < self.min_bytes || self.data == Data::Off {
            return false;
        }
        if name == b".packld" || name.starts_with(b".packld.") {
            return true;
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

fn object(bytes: &[u8], policy: &Policy) -> Result<Option<Changed>> {
    match Target::detect(bytes) {
        Some(Target::LinuxX64 | Target::LinuxArm64) => elf::transform(bytes, policy),
        Some(Target::WindowsX64 | Target::WindowsArm64)
            if bytes.len() >= policy.min_bytes && policy.data != Data::Off =>
        {
            coff::transform(bytes, policy)
        }
        _ => Ok(None),
    }
}

pub fn transform(bytes: &[u8], policy: &Policy) -> Result<Option<Changed>> {
    if bytes.starts_with(b"!<arch>\n") {
        archive::transform(bytes, policy)
    } else {
        object(bytes, policy)
    }
}
