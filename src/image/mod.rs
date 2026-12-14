mod blocks;
mod elf;
mod pe;

use crate::{
    config::{Codec, Config, Flavor},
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
    pub meta_delta: i64,
    pub reloc_delta: i64,
    pub reloc_count: u64,
    pub image_base_delta: i64,
    pub preferred_base: u64,
    pub page_size: u64,
    pub decode_jobs: u32,
    pub native_prefix: u32,
    pub assets_rva: u32,
    pub assets_len: u32,
    pub assets_output_rva: u32,
    pub assets_output_len: u32,
}

impl StubConfig {
    pub fn encode(self) -> [u8; 136] {
        let fields: [u64; 17] = [
            STUB_MAGIC,
            self.stub_size,
            self.payload_delta as u64,
            self.payload_size,
            self.target_delta as u64,
            self.target_raw_size,
            self.target_map_size,
            self.entry_delta as u64,
            self.meta_delta as u64,
            self.reloc_delta as u64,
            self.reloc_count,
            self.image_base_delta as u64,
            self.preferred_base,
            self.page_size,
            u64::from(self.decode_jobs) | (u64::from(self.native_prefix) << 32),
            u64::from(self.assets_rva) | (u64::from(self.assets_len) << 32),
            u64::from(self.assets_output_rva) | (u64::from(self.assets_output_len) << 32),
        ];
        let mut buf = [0u8; 136];
        for (i, v) in fields.into_iter().enumerate() {
            buf[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        buf
    }
}

#[derive(Debug)]
pub struct CodeStats {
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
    codec: Codec,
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
    let packed = pool.install(|| {
        if bytes.starts_with(b"MZ") {
            let plain_assets = flavor == Flavor::Msvc && stats.assets > 1 && stats.fixups == 0;
            pe::pack(&bytes, codec, config, plain_assets)
        } else if bytes.starts_with(b"\x7fELF") {
            elf::pack(
                &bytes,
                codec,
                stats.assets > 0,
                config.code_prefix,
                config.bcj,
            )
        } else {
            Ok(None)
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
