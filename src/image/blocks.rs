//! Independent image blocks. A BCJ transform never reads another worker's
//! bytes. The high bit of the stored size marks a filtered compressed block.
use super::CODE_BLOCK_SIZE;
use crate::{
    codec::{
        self, Block, Filter,
        encoder::{self, Effort},
        shared,
    },
    config::{Bcj, LazyCode, Startup},
    pack::Target,
};
use anyhow::{Context, Result};
use rayon::prelude::*;

pub(crate) const CHUNK: usize = 32 * 1024;
const DICTIONARY: usize = 64 * 1024;
const CHUNKS_HEADER: usize = 24;

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct LazyLayout {
    pub mode: LazyCode,
    pub count: usize,
    pub entry: usize,
    pub hot: usize,
    priority: usize,
}

impl LazyLayout {
    pub fn index_size(self) -> usize {
        if self.count == 0 {
            0
        } else {
            let extra = if self.priority == 0 {
                0
            } else {
                8 * (1 + self.priority / 2)
            };
            CHUNKS_HEADER + 8 * (self.count + 1) + extra
        }
    }

    // Swap the entry chunk with physical chunk zero. This permutation is
    // its own inverse and also covers an entry in the short final chunk.
    pub fn swap(self, index: usize) -> usize {
        if index == 0 {
            self.entry
        } else if index == self.entry {
            0
        } else {
            index
        }
    }

    pub fn set_relocations(
        self,
        payload: &mut [u8],
        offsets: &mut [(usize, u16)],
    ) -> Result<Vec<u8>> {
        offsets.sort_unstable();
        let mut words = Vec::with_capacity(2 * offsets.len());
        let mut slots = offsets.iter().peekable();
        for i in 0..=self.count {
            let field = CHUNKS_HEADER + i * 8 + 4;
            payload[field..field + 4]
                .copy_from_slice(&u32::try_from(words.len() / 2)?.to_le_bytes());
            while let Some(&(_, offset)) = slots.next_if(|slot| slot.0 == i) {
                words.extend_from_slice(&offset.to_le_bytes());
            }
        }
        Ok(words)
    }
}

// In PE the optional words following the index are the hot prefix length
// and logical chunk IDs in first-touch order. Leave the legacy 0/1 flags
// and table offset alone for plain demand paging and unbounded sweeps.
struct Priority {
    ids: Vec<usize>,
    hot: usize,
    sweep: bool,
}

impl Priority {
    fn flags(&self) -> usize {
        // runtime/lazy.h reserves bits 0 and 1 for a full sweep and a
        // background priority pass respectively.
        (self.ids.len() << 2)
            | (usize::from(self.ids.len() > self.hot) << 1)
            | usize::from(self.sweep)
    }

    fn new(layout: LazyLayout, base: usize, size: usize, startup: &Startup) -> Result<Self> {
        let prefetch = layout.mode == LazyCode::Prefetch;
        let sweep = prefetch && startup.prefetch_bytes.is_none();
        let mut ids = Vec::new();
        if let Some(path) = &startup.profile {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading PACKLD_STARTUP_PROFILE {path:?}"))?;
            let mut seen = vec![false; layout.count];
            for line in text.trim_start_matches('\u{feff}').lines() {
                let token = line.split('#').next().unwrap().trim();
                let id = if let Some(hex) = token
                    .strip_prefix("0x")
                    .or_else(|| token.strip_prefix("0X"))
                {
                    usize::from_str_radix(hex, 16)
                        .ok()
                        .and_then(|rva| rva.checked_sub(base))
                        .filter(|&off| off < size)
                        .map(|off| layout.swap(off / CHUNK))
                } else {
                    token.parse().ok()
                };
                if let Some(i) = id
                    && i != 0
                    && i < layout.count
                    && !seen[i]
                {
                    seen[i] = true;
                    ids.push(i);
                }
            }
        }
        let hot_limit = startup
            .hot_bytes
            .map_or(if prefetch { 0 } else { ids.len() }, |b| b / CHUNK);
        let background = if prefetch {
            startup.prefetch_bytes.map_or(ids.len(), |b| b / CHUNK)
        } else {
            0
        };
        let limit = (hot_limit + background).min(layout.count - 1);
        if startup.profile.is_none() {
            ids.extend(1..=limit);
        } else {
            ids.truncate(limit);
        }
        let hot = hot_limit.min(ids.len());
        Ok(Self { ids, hot, sweep })
    }
}

pub(super) struct Payload {
    pub lazy: LazyLayout,
    pub bytes: Vec<u8>,
    pub plz_direct: bool,
    pub bcj_blocks: usize,
    pub bcj_saved: usize,
}

struct Records<'a> {
    header: Vec<u8>,
    dictionary: Vec<u8>,
    parts: Vec<(Block<'a>, bool)>,
}

impl Records<'_> {
    fn span(&self) -> usize {
        self.header.len().next_multiple_of(8)
            + self.dictionary.len()
            + self.parts.iter().map(|(b, _)| b.span()).sum::<usize>()
    }
}

fn records<'a>(raw: &[&'a [u8]], streams: &[&[u8]], history: &shared::Prefix<'_>) -> Records<'a> {
    let dictionary = &history.bytes[raw[0].len()..];
    let mut inputs = streams
        .iter()
        .enumerate()
        .map(|(i, &bytes)| shared::Input {
            prefix: if i == 0 { &[] } else { history.bytes },
            bytes,
        })
        .collect::<Vec<_>>();
    if !dictionary.is_empty() {
        inputs.push(shared::Input {
            prefix: raw[0],
            bytes: dictionary,
        });
    }
    let mut model = shared::encode(&inputs, history);
    let mut dict = Vec::new();
    if !dictionary.is_empty() {
        let mut block = Block::literal(dictionary);
        block.select(model.blocks.pop().unwrap(), false);
        block.append_to(&mut dict);
    }
    let local = |b: &'a [u8], input: &shared::Input<'_>| {
        let _timer = encoder::LOCAL_TRIALS.time();
        let mut block = Block::local(b, input.prefix, Some(history));
        if input.bytes != b && block.span() > 16 {
            let _trial = encoder::BCJ_TRIAL.time();
            block.try_filtered(input.bytes, input.prefix, Some(history));
        }
        block
    };
    // A missing shared record (short tails, repeats), or one costing
    // at least seven bits/byte, warrants a full independent trial.
    let exhaustive = Effort::current() == Effort::Max;
    let mut parts = raw
        .par_iter()
        .zip(&inputs)
        .zip(&model.blocks)
        .map(|((&b, input), encoded)| {
            let trial = exhaustive || encoded.is_empty() || encoded.len() * 8 >= b.len() * 7;
            let block = if trial {
                local(b, input)
            } else {
                Block::literal(b)
            };
            (block, trial)
        })
        .collect::<Vec<_>>();
    // Pay for a shared model only when the selected blocks recover its
    // full cost. A trained dictionary is compared as a whole below.
    let saved: usize = parts
        .iter()
        .zip(&model.blocks)
        .filter(|(_, v)| !v.is_empty())
        .map(|((b, _), v)| b.span().saturating_sub(8 + v.len().next_multiple_of(8)))
        .sum();
    if dictionary.is_empty() && saved <= model.header.len().next_multiple_of(8) {
        model.header.clear();
        // A discarded model must not turn an untried block into a raw copy.
        parts
            .par_iter_mut()
            .enumerate()
            .for_each(|(i, (block, tried))| {
                if !*tried {
                    *block = local(raw[i], &inputs[i]);
                    *tried = true;
                }
            });
    } else {
        for (i, ((part, local), encoded)) in parts.iter_mut().zip(model.blocks).enumerate() {
            *local = !part.select(encoded, streams[i] != raw[i]);
        }
    }
    Records {
        header: model.header,
        dictionary: dict,
        parts,
    }
}

pub(super) fn lazy(
    input: &[u8],
    target: Target,
    bcj: Bcj,
    mode: LazyCode,
    entry: usize,
) -> Result<Payload> {
    lazy_with_startup(input, target, bcj, mode, entry, 0, &Startup::default())
}

pub(super) fn lazy_with_startup(
    input: &[u8],
    target: Target,
    bcj: Bcj,
    mode: LazyCode,
    entry: usize,
    base: usize,
    startup: &Startup,
) -> Result<Payload> {
    let mut layout = LazyLayout {
        mode,
        count: input.len().div_ceil(CHUNK),
        entry: if entry < input.len() {
            entry / CHUNK
        } else {
            0
        },
        ..Default::default()
    };
    let priority = Priority::new(layout, base, input.len(), startup)?;
    layout.hot = priority.hot;
    layout.priority = priority.ids.len();
    let chunk = |i| {
        let off = layout.swap(i) * CHUNK;
        &input[off..(off + CHUNK).min(input.len())]
    };
    let raw = (0..layout.count).map(chunk).collect::<Vec<_>>();
    // Resolve references in a common coordinate system. The scan and
    // inverse remain bounded by the individual chunk, including its tail.
    let filtered = raw
        .par_iter()
        .enumerate()
        .map(|(i, &b)| {
            if bcj == Bcj::Off {
                return None;
            }
            let _timer = encoder::BCJ_TRIAL.time();
            let mut buf = b.to_vec();
            let at = layout.swap(i) * CHUNK;
            let changed = if target.arm() {
                arm_bl_at(&mut buf, at)
            } else {
                x86_call_at(&mut buf, at)
            };
            changed.then_some(buf)
        })
        .collect::<Vec<_>>();
    let streams = raw
        .iter()
        .zip(&filtered)
        .map(|(&b, f)| f.as_deref().unwrap_or(b))
        .collect::<Vec<_>>();
    let dictionary = shared::train(&streams[1..], DICTIONARY);
    let plain = shared::Prefix::new(raw[0], CHUNK);
    let (plan, dictionary_size) = if dictionary.is_empty() {
        (records(&raw, &streams, &plain), 0)
    } else {
        let bytes = [raw[0], &dictionary].concat();
        let trained = shared::Prefix::new(&bytes, CHUNK);
        if Effort::current() == Effort::Max {
            let a = records(&raw, &streams, &plain);
            let b = records(&raw, &streams, &trained);
            if b.span() < a.span() {
                (b, dictionary.len())
            } else {
                (a, 0)
            }
        } else if trained.worthwhile(&plain, &streams[1..], &dictionary) {
            (records(&raw, &streams, &trained), dictionary.len())
        } else {
            (records(&raw, &streams, &plain), 0)
        }
    };
    let mut bytes = Vec::with_capacity(layout.index_size() + plan.span());
    let mut offset =
        layout.index_size() + plan.header.len().next_multiple_of(8) + plan.dictionary.len();
    // The low bit of an aligned record offset selects local tables.
    // Relocation ranges are filled after all loader fixups are known.
    for n in [
        input.len(),
        layout.entry,
        layout.count,
        priority.flags(),
        plan.header.len(),
        dictionary_size,
    ] {
        bytes.extend_from_slice(&u32::try_from(n)?.to_le_bytes());
    }
    for (span, local) in plan
        .parts
        .iter()
        .map(|(b, local)| (b.span(), *local))
        .chain([(0, false)])
    {
        let word = offset | usize::from(local);
        bytes.extend_from_slice(&u32::try_from(word)?.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        offset += span;
    }
    if layout.priority != 0 {
        bytes.extend_from_slice(&u32::try_from(layout.hot)?.to_le_bytes());
        for i in priority.ids {
            bytes.extend_from_slice(&u32::try_from(i)?.to_le_bytes());
        }
        bytes.resize(layout.index_size(), 0);
    }
    bytes.extend_from_slice(&plan.header);
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    bytes.extend_from_slice(&plan.dictionary);
    let mut bcj_blocks = 0;
    let mut bcj_saved = 0;
    for (part, _) in plan.parts {
        bcj_blocks += usize::from(part.saved != 0);
        bcj_saved += part.saved;
        part.append_to(&mut bytes);
    }
    Ok(Payload {
        bytes,
        plz_direct: false,
        lazy: layout,
        bcj_blocks,
        bcj_saved,
    })
}

pub(super) fn compress(input: &[u8], target: Target, bcj: Bcj, jobs: usize) -> Payload {
    let try_bcj = bcj != Bcj::Off;
    let transform: Filter = if target.arm() { arm_bl } else { x86_call };
    // A single decoder can use a longer history without reducing the
    // number of work items available to parallel startup.
    let block_size = if jobs == 1 { 1 << 20 } else { CODE_BLOCK_SIZE };
    let parts = input
        .par_chunks(block_size)
        .map(|block| codec::encode_block(block, try_bcj.then_some(transform)))
        .collect::<Vec<_>>();
    let total = parts.iter().map(|b| b.span()).sum();
    let plz_direct = parts.iter().all(|b| b.plz_direct());
    let mut bytes = Vec::with_capacity(total);
    let mut bcj_blocks = 0;
    let mut bcj_saved = 0;
    for block in parts {
        if block.saved != 0 {
            bcj_blocks += 1;
            bcj_saved += block.saved;
        }
        block.append_to(&mut bytes);
    }
    Payload {
        lazy: LazyLayout::default(),
        bytes,
        plz_direct,
        bcj_blocks,
        bcj_saved,
    }
}

// Consume the complete operand even outside the signed 25-bit window.
// Neither scan can then mistake a rewritten byte for a nested opcode.
fn x86_call(bytes: &mut [u8]) -> bool {
    x86_call_at(bytes, 0)
}

fn x86_call_at(bytes: &mut [u8], bias: usize) -> bool {
    let mut changed = false;
    let mut pos = 0;
    while pos + 5 <= bytes.len() {
        pos += match &bytes[pos..] {
            [0xe8, ..] => 5,
            [0xff, 0x15 | 0x25, _, _, _, _, ..] => 6,
            [
                0x40..=0x4f,
                0x8d | 0x8b | 0x89 | 0x3b | 0x39,
                m,
                _,
                _,
                _,
                _,
                ..,
            ] if m & 0xc7 == 5 => 7,
            _ => {
                pos += 1;
                continue;
            }
        };
        let field = &mut bytes[pos - 4..pos];
        let v = u32::from_le_bytes(field[..].try_into().unwrap());
        if v.wrapping_add(1 << 24) < 1 << 25 {
            let target = v.wrapping_add((pos + bias) as u32);
            let signed = ((target << 7) as i32) >> 7;
            field.copy_from_slice(&signed.to_le_bytes());
            changed = true;
        }
    }
    changed
}

// B/BL use instruction units. ADRP splits its page displacement between
// immlo (30:29) and immhi (23:5). Block starts are 4 KiB aligned.
fn arm_bl(bytes: &mut [u8]) -> bool {
    arm_bl_at(bytes, 0)
}

fn arm_bl_at(bytes: &mut [u8], bias: usize) -> bool {
    let mut changed = false;
    for (index, word) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let index = index + bias / 4;
        let v = u32::from_le_bytes(*word);
        let encoded = if matches!(v >> 26, 0x25 | 0x05) {
            (v & 0xfc00_0000) | (v.wrapping_add(index as u32) & 0x03ff_ffff)
        } else if v & 0x9f00_0000 == 0x9000_0000 {
            let imm = ((v >> 29) & 3) | ((v >> 3) & 0x1f_fffc);
            let page = imm.wrapping_add((index >> 10) as u32);
            (v & 0x9f00_001f) | ((page & 3) << 29) | ((page & 0x1f_fffc) << 3)
        } else {
            continue;
        };
        if encoded != v {
            *word = encoded.to_le_bytes();
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_rvas_respect_prefix_entry_swap_and_short_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("startup.txt");
        let base = 0x3000;
        let size = 4 * CHUNK + 7;
        let layout = LazyLayout {
            mode: LazyCode::Prefetch,
            count: 5,
            entry: 2,
            ..Default::default()
        };
        // Physical 2 is the entry, physical 0 is now logical 2.
        std::fs::write(
            &path,
            "\u{feff}0x13000\n0X3001\n2\n0x2fff\n0x23007\n3\n0x23006 # last byte\n1\n",
        )
        .unwrap();
        let mut startup = Startup {
            profile: Some(path.into_os_string()),
            hot_bytes: Some(2 * CHUNK + 5),
            prefetch_bytes: Some(CHUNK),
            ..Default::default()
        };
        let plan = Priority::new(layout, base, size, &startup).unwrap();
        assert_eq!(plan.ids, [2, 3, 4]);
        assert_eq!(plan.hot, 2);
        assert_eq!(plan.flags(), 3 << 2 | 2);
        startup.prefetch_bytes = None;
        let plan = Priority::new(layout, base, size, &startup).unwrap();
        assert_eq!(plan.ids, [2, 3, 4, 1]);
        assert_eq!(plan.flags(), 4 << 2 | 3);
        startup.profile = None;
        startup.hot_bytes = None;
        assert_eq!(
            Priority::new(layout, base, size, &startup).unwrap().flags(),
            1
        );
        startup.prefetch_bytes = Some(CHUNK - 1);
        assert_eq!(
            Priority::new(layout, base, size, &startup).unwrap().flags(),
            0
        );
        startup.prefetch_bytes = Some(2 * CHUNK);
        assert_eq!(
            Priority::new(layout, base, size, &startup).unwrap().ids,
            [1, 2]
        );
    }

    #[test]
    fn eager_and_lazy_are_independent_of_worker_count() {
        // Exercise distinct block sizes, a short entry chunk and dense
        // branch targets. Keep the decoder job count constant.
        let mut input = vec![0x90; CODE_BLOCK_SIZE + 8197];
        for (i, bytes) in input.as_chunks_mut::<64>().0.iter_mut().enumerate() {
            bytes[0] = 0xe8;
            bytes[1..5].copy_from_slice(&(-(i as i32 * 64 + 5)).to_le_bytes());
            bytes[5..7].copy_from_slice(&(i as u16 % 113).to_le_bytes());
        }
        for effort in [Effort::Fast, Effort::Balanced, Effort::Max] {
            let run = |jobs| {
                effort.pool(jobs, false).unwrap().install(|| {
                    let eager = compress(&input, Target::WindowsX64, Bcj::Auto, 8);
                    let lazy = lazy(
                        &input,
                        Target::WindowsX64,
                        Bcj::Auto,
                        LazyCode::On,
                        CODE_BLOCK_SIZE,
                    )
                    .unwrap();
                    assert_eq!(lazy.lazy.entry, 8);
                    (eager.bytes, lazy.bytes)
                })
            };
            assert_eq!(run(1), run(8), "{effort:?}");
        }
    }

    #[test]
    fn plz_lazy_entry_and_relocation_ranges_are_random_access() {
        let input = vec![0xab; 2 * CHUNK + 37];
        let mut code = lazy(
            &input,
            Target::WindowsX64,
            Bcj::Off,
            LazyCode::On,
            2 * CHUNK + 5,
        )
        .unwrap();
        let layout = code.lazy;
        assert_eq!(layout.count, 3);
        assert_eq!([0, 1, 2].map(|i| layout.swap(i)), [2, 1, 0]);
        let slots = layout
            .set_relocations(&mut code.bytes, &mut [(2, 123), (0, 3), (2, 16)])
            .unwrap();
        assert_eq!(slots, [3, 0, 16, 0, 123, 0]);
        let word =
            |pos: usize| u32::from_le_bytes(code.bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let index = |i| word(CHUNKS_HEADER + 8 * i) & !1;
        assert_eq!(
            [0usize, 1, 2, 3].map(|i| word(CHUNKS_HEADER + 4 + 8 * i)),
            [0, 1, 1, 3]
        );
        assert_eq!(word(16), 0);
        assert_eq!(word(20), 0);
        assert!((0..3).all(|i| word(CHUNKS_HEADER + 8 * i) & 1 == 1));
        assert_eq!(index(0), layout.index_size());
        assert_eq!(index(3), code.bytes.len());
        assert_eq!(
            [0usize, 1, 2].map(|i| word(index(i) + 4)),
            [37, CHUNK, CHUNK]
        );
    }

    #[test]
    fn plz_lazy_mixes_shared_and_local_models() {
        let mut seed = 417u32;
        let mut bytes = vec![0u8];
        for i in 1..65536 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            bytes.push((bytes[i - 1].wrapping_add(0x30) & 0xf0) | (seed as u8 & 15));
        }
        let mut chunks: Vec<_> = bytes
            .as_chunks::<8192>()
            .0
            .iter()
            .map(|b| b.as_slice())
            .collect();
        let repeated = [0x5a; 8192];
        chunks.push(&repeated);
        let plan = records(&chunks, &chunks, &shared::Prefix::new(chunks[0], 8192));
        assert!(plan.header.len() >= 256);
        assert!(plan.parts.iter().any(|(_, local)| !*local));
        let (tail, local) = plan.parts.last().unwrap();
        assert!(*local);
        assert_eq!(tail.span(), 16);
    }

    #[test]
    fn random_blocks_round_trip_through_runtime_inverses() {
        use std::{fs, process::Command};
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("bcj.exe");
        let input = tmp.path().join("input");
        let output = tmp.path().join("output");
        let mut seed = 0x87cdb62bu32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        for (arm, asm) in [(false, false), (true, false), (false, true)] {
            if asm && !cfg!(target_arch = "x86_64") {
                continue;
            }
            let mut cc = Command::new(std::env::var_os("PACKLD_CLANG").unwrap_or("clang".into()));
            if cfg!(target_env = "msvc") {
                let arch = std::env::consts::ARCH;
                cc.arg(format!("--target={arch}-pc-windows-msvc"));
                if let Some(tool) = find_msvc_tools::find_tool(arch, "cl.exe") {
                    for (key, value) in tool.env() {
                        cc.env(key, value);
                    }
                }
            }
            cc.arg(if asm {
                "-DPACKLD_TEST_ASM_BCJ"
            } else if arm {
                "-DPACKLD_TEST_ARM_BCJ"
            } else {
                "-DPACKLD_TEST_X86_BCJ"
            });
            assert!(
                cc.args([
                    "-O2",
                    "-D_CRT_SECURE_NO_WARNINGS",
                    if asm {
                        "runtime/bcj_x86_64.S"
                    } else {
                        "runtime/bcj.c"
                    },
                    "tests/fixtures/c/bcj.c",
                    "-o"
                ])
                .arg(&exe)
                .status()
                .unwrap()
                .success()
            );
            let mut encoded = Vec::new();
            let mut original = Vec::new();
            for len in (0..160).chain([4095, 4096, 4099, 4100, 65537, 1 << 20]) {
                let mut bytes = (0..len).map(|_| random()).collect::<Vec<_>>();
                for (i, chunk) in bytes.as_chunks_mut::<31>().0.iter_mut().enumerate() {
                    if arm {
                        continue;
                    }
                    let start = (random() % 16) as usize;
                    let op: &[u8] = match i % 4 {
                        0 => &[0xe8],
                        1 => &[0xff, 0x15],
                        2 => &[0xff, 0x25],
                        _ => &[
                            0x40 | (random() & 15),
                            [0x8d, 0x8b, 0x89, 0x3b, 0x39][i % 5],
                            5 | (random() & 0x38),
                        ],
                    };
                    chunk[start..start + op.len()].copy_from_slice(op);
                    chunk[start + op.len() + 3] = if random() & 1 == 0 { 0 } else { 255 };
                }
                original.extend_from_slice(&bytes);
                if arm {
                    arm_bl(&mut bytes);
                } else {
                    x86_call(&mut bytes);
                }
                encoded.extend_from_slice(&(len as u32).to_le_bytes());
                encoded.extend_from_slice(&bytes);
            }
            fs::write(&input, encoded).unwrap();
            assert!(
                Command::new(&exe)
                    .arg(&input)
                    .arg(&output)
                    .status()
                    .unwrap()
                    .success()
            );
            let restored = fs::read(&output).unwrap();
            assert_eq!(restored.len(), original.len());
            assert_eq!(
                restored.iter().zip(original).position(|(&a, b)| a != b),
                None,
                "arm={arm} asm={asm}"
            );
        }
    }

    #[test]
    fn rip_relative_and_adrp_wrap_at_operand_boundaries() {
        let mut x86 = [
            0x4f, 0x89, 0x3d, 0xff, 0xff, 0xff, 0, 0xff, 0x25, 0xf3, 0xff, 0xff, 0xff,
        ];
        assert!(x86_call(&mut x86));
        assert_eq!(&x86[3..7], &0xff00_0006u32.to_le_bytes());
        assert_eq!(&x86[9..], &[0; 4]);
        let mut arm = vec![0; 4096];
        arm.extend_from_slice(&0xf0ff_ffffu32.to_le_bytes());
        assert!(arm_bl(&mut arm));
        assert_eq!(&arm[4096..], &0x9000_001fu32.to_le_bytes());
    }

    #[test]
    fn x86_skips_nested_opcodes_and_leaves_partial_operands_untouched() {
        let mut bytes = [
            0xe8, 0xff, 0xff, 0xff, 0, // wraps to negative
            0xe8, 0xe8, 0, 0, 0x7f, // invalid high byte
            0xe8, 0xe8, 0, 0, 0xff, // nested candidate
            0xe8, 0, 0, 0, // truncated
        ];
        let original = bytes;
        assert!(x86_call(&mut bytes));
        assert_eq!(&bytes[1..5], &0xff00_0004u32.to_le_bytes());
        assert_eq!(&bytes[5..10], &original[5..10]);
        assert_eq!(&bytes[11..15], &0xff00_00f7u32.to_le_bytes());
        assert_eq!(&bytes[15..], &original[15..]);
    }

    #[test]
    fn arm_bl_wraps_only_the_operand_in_instruction_units() {
        let mut bytes = [0x9400_0000u32, 0x97ff_ffff, 0x17ff_ffff, 0x9400_0000]
            .map(u32::to_le_bytes)
            .concat();
        bytes.extend_from_slice(&[1, 2, 3]);
        assert!(arm_bl(&mut bytes));
        let (words, tail) = bytes.as_chunks::<4>();
        let decoded: Vec<_> = words.iter().copied().map(u32::from_le_bytes).collect();
        assert_eq!(
            decoded,
            [0x9400_0000, 0x9400_0000, 0x1400_0001, 0x9400_0003]
        );
        assert_eq!(tail, [1, 2, 3]);
    }

    #[test]
    fn plz_direct_requires_every_block_to_fit_the_subset() {
        let encode = |bytes: &[u8]| compress(bytes, Target::WindowsX64, Bcj::Off, 2);
        let mut seed = 17u32;
        let mut input = (0..CODE_BLOCK_SIZE)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect::<Vec<_>>();
        input.resize(CODE_BLOCK_SIZE * 2, 0);
        let direct = encode(&input);
        assert!(direct.plz_direct);
        assert_eq!(direct.bytes.len(), 8 + CODE_BLOCK_SIZE + 16);
        for n in 0..4096 {
            input.extend_from_slice(
                format!("key={n:05} parent={} value={n:05}\n", n % 73).as_bytes(),
            );
        }
        let full = encode(&input);
        assert!(!full.plz_direct);
        assert!(full.bytes.starts_with(&direct.bytes));
    }

    #[test]
    fn equal_or_larger_blocks_stay_plain_and_savings_include_alignment() {
        let mut raw = vec![0u8; CODE_BLOCK_SIZE];
        for i in 0..40_000i32 {
            raw.push(0xe8);
            raw.extend_from_slice(&(-5 * (i + 1)).to_le_bytes());
        }
        raw.extend_from_slice(&[0xe8; 3]);
        let pack = |bcj, jobs| compress(&raw, Target::WindowsX64, bcj, jobs);
        let plain = pack(Bcj::Off, 8);
        let single = pack(Bcj::Auto, 1);
        assert_eq!(single.bcj_blocks, 1);
        assert_eq!(single.bytes, pack(Bcj::On, 1).bytes);
        assert_eq!(
            pack(Bcj::Off, 1).bytes.len() - single.bytes.len(),
            single.bcj_saved
        );
        assert_eq!(
            u32::from_le_bytes(single.bytes[4..8].try_into().unwrap()) as usize,
            raw.len()
        );
        assert_eq!(
            u32::from_le_bytes(plain.bytes[4..8].try_into().unwrap()) as usize,
            CODE_BLOCK_SIZE
        );
        let filtered = pack(Bcj::Auto, 8);
        assert_eq!(filtered.bcj_blocks, 1);
        assert_eq!(plain.bytes.len() - filtered.bytes.len(), filtered.bcj_saved);
        assert_eq!(filtered.bytes, pack(Bcj::On, 8).bytes);
        // Repeated E8 00 00 00 00 occupies more space after conversion.
        let calls = [0xe8, 0, 0, 0, 0].repeat(8192);
        let b = codec::encode_block(&calls, Some(x86_call));
        assert_eq!(b.saved, 0);
        let mut bytes = Vec::new();
        b.append_to(&mut bytes);
        assert_eq!(bytes, compress(&calls, Target::LinuxX64, Bcj::Off, 1).bytes);
    }
}
