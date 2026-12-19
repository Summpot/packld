mod blocks;
mod elf;
mod pe;

use crate::{
    codec::encoder,
    config::{Config, Flavor},
    pack::{Stats, Target},
    temp,
};
use anyhow::Result;
use std::{fs, path::Path};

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
    let pool = encoder::pool(config.jobs, config.trace);
    let mut scope = pool.scope();
    let packed = if bytes.starts_with(b"MZ") {
        let plain_assets = flavor == Flavor::Msvc && stats.assets > 1 && stats.fixups == 0;
        pe::pack(&mut scope, &bytes, config, plain_assets)?
    } else if bytes.starts_with(b"\x7fELF") {
        elf::pack(
            &mut scope,
            &bytes,
            stats.assets > 0,
            config.code_prefix,
            config.bcj,
        )?
    } else {
        None
    };
    let Some((out, stats)) = packed else {
        return Ok(None);
    };
    temp::replace_file(path, &out)?;
    Ok(Some(stats))
}
