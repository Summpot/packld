use crate::config::{Codec, DebugFormat};
use anyhow::{Result, ensure};
use flate2::{Compression, write::ZlibEncoder};
use misa77::CompressionMode;
use rayon::prelude::*;
use std::io::Write;

const BLOCK: usize = 1 << 20;
pub const HEADER: usize = 24;

impl Codec {
    fn compress(self, bytes: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::Zstd(level) => Ok(zstd::bulk::compress(bytes, level)?),
            Self::Misa77(level) => {
                let mode = match level {
                    1 => CompressionMode::LightFast,
                    2 => CompressionMode::LightSwift,
                    3 => CompressionMode::LightBalanced,
                    4 => CompressionMode::LightKeen,
                    5 => CompressionMode::LightOptimal,
                    _ => anyhow::bail!("invalid misa77 Light level"),
                };
                Ok(misa77::compress(bytes, mode)?)
            }
        }
    }

    /// A fixed block partition keeps the byte stream independent of worker count.
    /// The linker fills in the first eight bytes using a native data relocation.
    pub fn record(self, input: &[u8], readonly: bool) -> Result<Option<Vec<u8>>> {
        Ok(self
            .record_with_tail(input, readonly, input.len())?
            .map(|(record, _)| record))
    }

    /// Keep a literal suffix addressable by the native COFF linker.
    pub fn record_with_tail(
        self,
        input: &[u8],
        readonly: bool,
        split: usize,
    ) -> Result<Option<(Vec<u8>, usize)>> {
        let (prefix, tail) = input.split_at(split);
        let parts = prefix
            .par_chunks(BLOCK)
            .map(|block| self.compress(block))
            .collect::<Result<Vec<_>>>()?;
        let encoded: usize = prefix
            .chunks(BLOCK)
            .zip(&parts)
            .map(|(block, compressed)| 8 + block.len().min(compressed.len()).next_multiple_of(8))
            .sum();
        let len = encoded
            + if tail.is_empty() {
                0
            } else {
                8 + tail.len().next_multiple_of(8)
            };
        let total = HEADER + len;
        // Avoid growing small binaries with a decoder larger than the saving.
        let overhead = if matches!(self, Self::Zstd(_)) {
            48 * 1024
        } else {
            4096
        };
        if total + overhead >= input.len() {
            return Ok(None);
        }
        let mut record = Vec::with_capacity(total);
        record.extend_from_slice(&0u64.to_le_bytes());
        record.extend_from_slice(&(input.len() as u64 | ((readonly as u64) << 63)).to_le_bytes());
        record.extend_from_slice(&(len as u64).to_le_bytes());
        for (block, compressed) in prefix.chunks(BLOCK).zip(parts) {
            let stored = if compressed.len() < block.len() {
                &compressed[..]
            } else {
                block
            };
            record.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            record.extend_from_slice(&(block.len() as u32).to_le_bytes());
            record.extend_from_slice(stored);
            record.resize(record.len().next_multiple_of(8), 0);
        }
        let tail_offset = record.len() + 8;
        if !tail.is_empty() {
            let size = u32::try_from(tail.len())?.to_le_bytes();
            record.extend_from_slice(&size);
            record.extend_from_slice(&size);
            record.extend_from_slice(tail);
        }
        record.resize(total, 0);
        Ok(Some((record, tail_offset)))
    }

    /// Compress an image section in fixed-size blocks using the active Rayon pool.
    /// Produces the 8-byte `(u32 stored, u32 raw)` + 8-byte-padded block stream
    /// expected by `pk_unpack_blocks`.
    pub fn compress_blocks(self, input: &[u8], block_size: usize) -> Result<Vec<u8>> {
        let parts = input
            .par_chunks(block_size)
            .map(|block| self.compress(block))
            .collect::<Result<Vec<_>>>()?;
        let total: usize = input
            .chunks(block_size)
            .zip(&parts)
            .map(|(block, compressed)| 8 + block.len().min(compressed.len()).next_multiple_of(8))
            .sum();
        let mut out = Vec::with_capacity(total);
        for (block, compressed) in input.chunks(block_size).zip(parts) {
            let stored = if compressed.len() < block.len() {
                &compressed[..]
            } else {
                block
            };
            out.extend_from_slice(&u32::try_from(stored.len())?.to_le_bytes());
            out.extend_from_slice(&u32::try_from(block.len())?.to_le_bytes());
            out.extend_from_slice(stored);
            out.resize(out.len().next_multiple_of(8), 0);
        }
        Ok(out)
    }
}

pub fn dwarf(
    input: &[u8],
    alignment: u64,
    format: DebugFormat,
    codec: Codec,
) -> Result<Option<Vec<u8>>> {
    ensure!(format != DebugFormat::Off, "DWARF compression disabled");
    let (tag, compressed) = if format == DebugFormat::Zstd {
        let level = if let Codec::Zstd(level) = codec {
            level
        } else {
            3
        };
        (
            object::elf::ELFCOMPRESS_ZSTD,
            zstd::bulk::compress(input, level)?,
        )
    } else {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(input)?;
        (object::elf::ELFCOMPRESS_ZLIB, enc.finish()?)
    };
    if HEADER + compressed.len() >= input.len() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(HEADER + compressed.len());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(input.len() as u64).to_le_bytes());
    out.extend_from_slice(&alignment.to_le_bytes());
    out.extend_from_slice(&compressed);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn unpack(record: &[u8], codec: Codec) -> Vec<u8> {
        let mut out = Vec::new();
        let length = u64::from_le_bytes(record[16..24].try_into().unwrap()) as usize;
        let mut src = &record[24..24 + length];
        while !src.is_empty() {
            let c = u32::from_le_bytes(src[..4].try_into().unwrap()) as usize;
            let n = u32::from_le_bytes(src[4..8].try_into().unwrap()) as usize;
            let block = &src[8..8 + c];
            if n == c {
                out.extend_from_slice(block);
            } else {
                out.extend(match codec {
                    Codec::Zstd(_) => zstd::bulk::decompress(block, n).unwrap(),
                    Codec::Misa77(_) => misa77::decompress(block, n).unwrap(),
                });
            }
            src = &src[8 + c.next_multiple_of(8)..];
        }
        out
    }

    #[test]
    fn both_codecs_are_lossless_and_independent_of_jobs() {
        let input = (0..2 * BLOCK + 13)
            .map(|i| (i % 221) as u8)
            .collect::<Vec<_>>();
        for codec in [Codec::Zstd(1), Codec::Misa77(1)] {
            let encode = |n| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(n)
                    .build()
                    .unwrap()
                    .install(|| codec.record(&input, true).unwrap().unwrap())
            };
            let data = encode(1);
            assert_eq!(data, encode(4));
            assert_eq!(unpack(&data, codec), input);
            assert_eq!(data.len() % 8, 0);
            assert_eq!(data[15], 128);
        }
    }

    #[test]
    fn dwarf_header_and_round_trip() {
        let raw = vec![13; 17000];
        for format in [DebugFormat::Zstd, DebugFormat::Zlib] {
            let data = dwarf(&raw, 16, format, Codec::Zstd(2)).unwrap().unwrap();
            assert_eq!(&data[16..24], &16u64.to_le_bytes());
            let mut out = vec![];
            if format == DebugFormat::Zstd {
                out = zstd::bulk::decompress(&data[24..], raw.len()).unwrap();
            } else {
                flate2::read::ZlibDecoder::new(&data[24..])
                    .read_to_end(&mut out)
                    .unwrap();
            }
            assert_eq!(out, raw);
        }
    }
}
