mod blocks;
mod elf;
mod pe;

use crate::{
    config::{Config, Flavor, LazyCode},
    pack::{Stats, Target},
};
use anyhow::{Context, Result};
use std::{fs, path::Path};
use tempfile::NamedTempFile;

pub const STUB_MAGIC: u64 = 0x504B_4C44_5354_5542;
pub const CODE_BLOCK_SIZE: usize = 256 * 1024;

#[derive(Clone, Copy, Default)]
pub struct StubConfig {
    pub stub_size: u64,
    pub payload_delta: i64,
    pub payload_size: u64,
    pub target_delta: i64,
    pub target_raw_size: u64,
    pub target_map_size: u64,
    pub entry_delta: i64,
    pub page_size: u64,
    pub ro_delta: i64,
    pub ro_raw_size: u64,
    pub ro_map_size: u64,
    pub ro_payload_size: u64,
}

impl StubConfig {
    pub fn encode(self) -> [u8; 104] {
        let fields: [u64; 13] = [
            STUB_MAGIC,
            self.stub_size,
            self.payload_delta as u64,
            self.payload_size,
            self.target_delta as u64,
            self.target_raw_size,
            self.target_map_size,
            self.entry_delta as u64,
            self.page_size,
            self.ro_delta as u64,
            self.ro_raw_size,
            self.ro_map_size,
            self.ro_payload_size,
        ];
        let mut buf = [0u8; 104];
        for (i, v) in fields.into_iter().enumerate() {
            buf[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        buf
    }
}

// PE offsets are relative to .pkdata. The descriptors immediately follow
// the block streams. raw_size excludes the file-backed prefix.
struct RestoreSection {
    target_rva: u32,
    native_prefix: u32,
    raw_size: u32,
    map_size: u32,
    payload_off: u32,
    payload_size: u32,
    final_protect: u32,
    filter_kind: u32,
}

impl RestoreSection {
    fn append_to(&self, bytes: &mut Vec<u8>) {
        for word in [
            self.target_rva,
            self.native_prefix,
            self.raw_size,
            self.map_size,
            self.payload_off,
            self.payload_size,
            self.final_protect,
            self.filter_kind,
        ] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
}

#[derive(Debug)]
pub struct CodeStats {
    pub lazy: blocks::LazyLayout,
    pub plz_direct: bool,
    pub raw: u64,
    pub packed: u64,
    pub saved: u64,
    pub target: Target,
    pub decode_jobs: usize,
    pub prefix: usize,
    pub bcj_blocks: usize,
    pub bcj_saved: usize,
    pub parallel_assets: usize,
}

pub fn pack_image(
    path: &Path,
    config: &Config,
    stats: &Stats,
    flavor: Flavor,
) -> Result<Option<CodeStats>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(_) => return Ok(None),
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(config.jobs)
        .build()?;
    let try_pack = |config: &Config| {
        if bytes.starts_with(b"MZ") {
            let plain_assets = flavor == Flavor::Msvc && stats.assets > 1 && stats.fixups == 0;
            pe::pack(&bytes, config, plain_assets)
        } else if bytes.starts_with(b"\x7fELF") {
            elf::pack(
                &bytes,
                stats.assets > 0,
                config.code_prefix,
                config.bcj,
                config.lazy_code,
            )
        } else {
            Ok(None)
        }
    };
    let packed = pool.install(|| {
        let packed = try_pack(config)?;
        if packed.is_none() && config.lazy_code != LazyCode::Off {
            // A crossing fixup or the extra pages of the lazy stub can
            // disqualify an otherwise profitable eager image.
            try_pack(&Config {
                lazy_code: LazyCode::Off,
                ..config.clone()
            })
        } else {
            Ok(packed)
        }
    })?;
    let Some((out, stats)) = packed else {
        return Ok(None);
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent)
        .with_context(|| format!("creating temp image in {}", parent.display()))?;
    std::io::Write::write_all(&mut tmp, &out)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Preserve the native linker's access bits, including its umask.
        let mode = fs::metadata(path)?.permissions().mode() & 0o777;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    tmp.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("replacing {}", path.display()))?;
    Ok(Some(stats))
}
