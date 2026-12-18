use super::decode::{case, check};

#[path = "../../src/codec/plz.rs"]
mod plz;

fn compress(input: &[u8]) -> Vec<u8> {
    plz::compress_with_history(input, input.len(), &[])
}

#[test]
fn plz_budgets_staged_literals_across_efforts_and_workers() {
    use plz::encoder::Effort;
    use rayon::prelude::*;

    // Vary how often the next byte stays in the same group of 16.
    // The weak dependency barely repays the Order-1 header. The strong
    // one saves enough bytes to keep inline literals at every effort.
    let inputs = [102, 156].map(|strength| {
        let mut seed = 1u32;
        let mut prev = 0;
        (0..16384)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                prev = if seed >> 24 < strength {
                    (prev & 48) | (seed as u8 & 15)
                } else {
                    seed as u8 & 63
                };
                prev
            })
            .collect::<Vec<_>>()
    });
    let mut batch = Vec::new();
    let mut spans = Vec::new();
    for effort in [Effort::Max, Effort::Balanced, Effort::Fast] {
        let encode = |jobs| {
            effort
                .pool(jobs, false)
                .unwrap()
                .install(|| inputs.par_iter().map(|v| compress(v)).collect::<Vec<_>>())
        };
        let blocks = encode(1);
        assert_eq!(blocks, encode(8));
        assert_eq!(
            blocks[0][0],
            if effort == Effort::Max { 0x55 } else { 0x50 }
        );
        assert_eq!(blocks[1][0], 0x55);
        spans.push(blocks[0].len().next_multiple_of(8));
        for (raw, packed) in inputs.iter().zip(blocks) {
            assert_eq!(plz::decompress(&packed, raw.len()), *raw);
            case(&mut batch, raw, &packed, true);
        }
    }
    assert!(spans[0] < spans[1] && spans[1] <= spans[0] + spans[0] / 80);
    assert!(spans[0] < spans[2] && spans[2] <= spans[0] + spans[0] * 3 / 200);
    check(false, batch.clone());
    check(true, batch);
}

#[test]
fn all_efforts_round_trip_local_and_shared_history_in_rust_and_c() {
    use plz::{
        encoder::{self, Effort},
        shared::{self, Input, Prefix},
    };
    let mut seed = 0x5501u32;
    let entry: Vec<_> = (0..8192)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect();
    let dict: Vec<_> = entry.iter().rev().copied().collect();
    let history = [entry.as_slice(), &dict].concat();
    let cold = [&entry[37..], &dict[..4096], &entry[..97]].concat();
    let tail = [&dict[117..], &entry[..333]].concat();
    let inputs = [
        Input {
            prefix: &[],
            bytes: &entry,
        },
        Input {
            prefix: &entry,
            bytes: &dict,
        },
        Input {
            prefix: &history,
            bytes: &cold,
        },
        Input {
            prefix: &history,
            bytes: &tail,
        },
    ];
    let mut local = Vec::new();
    let mut shared_cases = Vec::new();
    for effort in [Effort::Fast, Effort::Balanced, Effort::Max] {
        effort.pool(2, true).unwrap().install(|| {
            let raw = cold.repeat(2);
            let packed = compress(&raw);
            assert!(packed.len() < raw.len());
            assert_eq!(plz::decompress(&packed, raw.len()), raw);
            case(&mut local, &raw, &packed, true);
            let indexed = Prefix::new(&history, cold.len());
            let plain = Prefix::new(&entry, cold.len());
            assert!(indexed.worthwhile(&plain, &[&cold, &tail], &dict));
            let g = shared::encode(&inputs, &indexed);
            assert!(!g.header.is_empty());
            for (input, block) in inputs.iter().zip(&g.blocks).rev() {
                let mut full = block.clone();
                full.splice(12..12, g.header.iter().copied());
                let decoded =
                    plz::reference::decode_with_history(&full, input.bytes.len(), input.prefix)
                        .unwrap();
                assert_eq!(decoded, input.bytes);
                for len in [
                    input.bytes.len(),
                    block.len(),
                    g.header.len(),
                    input.prefix.len(),
                ] {
                    shared_cases.extend((len as u32).to_le_bytes());
                }
                shared_cases.extend(&g.header);
                shared_cases.extend(block);
                shared_cases.extend(input.prefix);
                shared_cases.extend(input.bytes);
            }
        });
        let stats = encoder::timings();
        assert!(stats.contains("shared_plan_ms=") && !stats.contains("finder_ms=0.000"));
    }
    check(false, local);
    super::decode::check_shared(shared_cases);
}

#[test]
fn plz_rust_and_c_decoders_agree() {
    let mut batch = Vec::new();
    let mut seed = 0x1234_5678u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as u8
    };
    let mut flags = [false; 6];
    let mut direct = Vec::new();
    let mut roundtrip = |raw: &[u8]| {
        let encoded = compress(raw);
        if encoded.len() < raw.len() {
            flags[(encoded[0] - 0x50) as usize] = true;
            assert_eq!(plz::decompress(&encoded, raw.len()), raw);
            case(&mut batch, raw, &encoded, true);
            case(&mut direct, raw, &encoded, plz::direct(&encoded));
        }
    };
    assert!(compress(&[]).is_empty());
    for n in [
        1,
        2,
        3,
        31,
        32,
        255,
        256,
        1023,
        4096,
        65535,
        65536,
        262144,
        1 << 20,
    ] {
        roundtrip(&vec![0xab; n]);
    }
    for distance in (1..=17).chain([255, 256, 4095]) {
        let mut raw: Vec<u8> = (0..distance).map(|_| random()).collect();
        for i in distance..distance + 4096 {
            raw.push(raw[i - distance]);
        }
        raw.extend([17, 18, 19]);
        roundtrip(&raw);
    }
    let table = (0..16384u32).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    roundtrip(&table);
    let mut mixed = Vec::new();
    for n in 0..1000 {
        mixed.extend_from_slice(format!("sku={n}, product={:04}, amount={n}\n", n % 27).as_bytes());
    }
    roundtrip(&mixed);
    let mut far: Vec<u8> = (0..131073).map(|_| random()).collect();
    far.extend_from_within(..);
    far.resize(1 << 20, 0x54);
    roundtrip(&far);
    for len in [1024, 4095, 4096, 8191, 65537] {
        for alphabet in [2, 5, 17, 100, 255] {
            let input: Vec<_> = (0..len).map(|_| random() % alphabet).collect();
            roundtrip(&input);
        }
    }
    assert!(flags[..3].iter().all(|&used| used), "{flags:?}");
    check(true, direct);
    check(false, batch);
}

#[test]
fn plz_interleaves_lanes_and_consumes_the_literal_tail() {
    let mut batch = Vec::new();
    let mut residues = [false; 4];
    for len in 128..=147 {
        // Distinct bytes force a literal-only sequence. The two cursors
        // start at exactly the same output address in the C decoder.
        let mut raw = (0..len).map(|i| i as u8).collect::<Vec<_>>();
        let packed = compress(&raw);
        assert_eq!(u32::from_le_bytes(packed[5..9].try_into().unwrap()), len);
        residues[len as usize % 4] = true;
        assert_eq!(plz::decompress(&packed, raw.len()), raw);
        case(&mut batch, &raw, &packed, true);

        // Leave a literal tail just beyond a match that overlaps its
        // source. Exercise both sides of the fixed-width copy threshold.
        for distance in [1, 7, 15, 16, 17, 32] {
            for count in [3, 15, 16, 17, 18, 19, 20, 31, 32, 33, 65, 66, 67, 68, 257] {
                raw.truncate(len as usize);
                for _ in 0..count {
                    raw.push(raw[raw.len() - distance]);
                }
                raw.extend(160..160 + (len % 20) as u8);
                let encoded = compress(&raw);
                assert_eq!(plz::decompress(&encoded, raw.len()), raw);
                case(&mut batch, &raw, &encoded, true);
            }
        }
    }
    assert!(residues.into_iter().all(|used| used));
    check(false, batch);
}

#[test]
fn plz_is_deterministic_across_length_buckets() {
    let mut batch = Vec::new();
    for n in [31, 32, 33, 62, 63, 64, 65, 66, 127, 128, 129, 4096] {
        let mut data = Vec::new();
        for i in 0..96u32 {
            data.extend(i.to_le_bytes());
            data.extend((0..n).map(|j| ((j + i % 7) % 251) as u8));
            data.extend((i * 17).to_le_bytes());
        }
        data.extend_from_slice(b"tail");
        let dense = compress(&data);
        assert_eq!(dense, compress(&data));
        assert_eq!(plz::decompress(&dense, data.len()), data);
        case(&mut batch, &data, &dense, true);
    }
    check(false, batch);
}

#[test]
fn plz_selects_phrases_and_plain_literals_by_content() {
    let mut batch = Vec::new();
    let mut records = Vec::new();
    for n in 0..4096 {
        records
            .extend_from_slice(format!("key={n:05} parent={} value={n:05}\n", n % 73).as_bytes());
    }
    let packed = compress(&records);
    assert!(packed[8] > 0);
    assert!(!plz::direct(&packed));
    assert_eq!(plz::decompress(&packed, records.len()), records);
    assert_eq!(compress(&records), packed);
    case(&mut batch, &records, &packed, true);

    let mut seed = 1u32;
    let small = (0..65536)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 5) as u8
        })
        .collect::<Vec<_>>();
    let packed = compress(&small);
    assert!(plz::direct(&packed));
    assert_eq!(
        u32::from_le_bytes(packed[5..9].try_into().unwrap()) as usize,
        small.len()
    );
    assert!(packed.len() < small.len() * 3 / 8);
    assert_eq!(plz::decompress(&packed, small.len()), small);
    case(&mut batch, &small, &packed, true);
    check(false, batch);
}

// Single-symbol distributions isolate token, bit and dictionary bounds.
fn constant_models(buf: &mut Vec<u8>, [ll, ml, distance]: [u8; 3], low: u8, byte: u8) {
    let mut model = |mut index: u8, slots: u16| {
        while index > 0 {
            let skip = index.min(62);
            buf.push(if skip == 1 { 0 } else { 129 + skip });
            index -= skip;
        }
        if slots < 128 {
            buf.push(slots as u8);
        } else {
            buf.extend([128 + (slots >> 8) as u8, slots as u8]);
        }
    };
    for _ in 0..4 {
        model(ll, 256);
    }
    model(ml, 256);
    for _ in 0..4 {
        model(distance, 256);
    }
    model(low, 64);
    model(byte, 512);
}

#[test]
fn plz_phrase_bounds_and_suffixes() {
    // The first instruction emits one 'a' followed by a three-byte
    // match. Every continuation emits another three-byte match.
    let block = |words: &[u16], tag: u8| {
        let mut b = vec![0x50, 0, 0, 0, 0, 1, 0, 0, words.len() as u8, 1, 0, 0];
        for word in words {
            b.extend((word | 16).to_le_bytes());
        }
        constant_models(&mut b, [tag, 0, 0], 0, b'a');
        for _ in 0..4 {
            b.extend(65536u32.to_le_bytes());
        }
        b
    };
    let mut full = Vec::new();
    let mut direct = Vec::new();
    let mut longest = vec![0; 223];
    longest[222] = 0x8001;
    for (packed, n, valid) in [
        (block(&[1, 0x8000], 33), 7, true),
        (block(&[0, 0x8001], 34), 4, true),
        (block(&longest, 255), 4, true),
        (block(&[1, 0x8000], 33), 4, false),
        (block(&[1], 33), 7, false),
        (block(&[0x8001], 34), 4, false),
        (block(&[0x8001 | (11 << 10)], 33), 4, false),
    ] {
        let raw = vec![b'a'; n];
        if valid {
            assert_eq!(plz::decompress(&packed, n), raw);
        }
        case(&mut full, &raw, &packed, valid);
        case(&mut direct, &raw, &packed, false);
    }
    check(false, full);
    check(true, direct);
}

#[test]
fn plz_direct_and_extended_lengths_share_a_wire_value() {
    // One literal 0xff followed by a 65-byte match at distance one.
    // Each model has one symbol, so no rANS refill words are needed.
    let mut batch = Vec::new();
    let raw = [0xff; 66];
    for (ml, bits) in [(63, 0), (65, 5)] {
        let mut block = vec![0x50, bits, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0];
        constant_models(&mut block, [1, ml, 0], 0, 0xff);
        if bits > 0 {
            block.push(31);
        }
        for _ in 0..4 {
            block.extend(65536u32.to_le_bytes());
        }
        assert_eq!(plz::decompress(&block, raw.len()), raw);
        case(&mut batch, &raw, &block, true);
        if bits > 0 {
            let tail = block.len() - 17;
            block[tail] |= 0x80; // nonzero padding
            case(&mut batch, &raw, &block, false);
            block[tail] = 15;
            block[1] = 4; // truncated extra bits
            case(&mut batch, &raw, &block, false);
        }
    }
    check(false, batch);
}

#[test]
fn plz_decodes_full_width_extra_bits() {
    // Single-symbol models keep the refill stream empty, including when
    // the literal run occupies the entire 1 MiB output buffer.
    let block = |nlit: u32, codes: [u8; 3], count: u32, bits: u64| {
        let mut packed = vec![0x50];
        packed.extend(count.to_le_bytes());
        packed.extend(nlit.to_le_bytes());
        packed.extend([1, 0, 0]);
        constant_models(&mut packed, codes, 1, 0);
        packed.extend_from_slice(&bits.to_le_bytes()[..count.div_ceil(8) as usize]);
        for _ in 0..4 {
            packed.extend(65536u32.to_le_bytes());
        }
        packed
    };
    let mut batch = Vec::new();
    let raw = vec![0; 1 << 20];
    let packed = block(1 << 20, [32, 0, 0], 20, 0);
    assert_eq!(plz::decompress(&packed, raw.len()), raw);
    case(&mut batch, &raw, &packed, true);

    // 19 run bits, 18 length bits, 14 middle bits and align4 symbol 1.
    let nlit = (1 << 19) + 321;
    let size = nlit as usize + (1 << 18) + 101 + 2;
    let fields = |middle: u64| {
        block(
            nlit,
            [31, 78, 40],
            51,
            321u64 | (101u64 << 19) | (middle << 37),
        )
    };
    let packed = fields(20);
    assert_eq!(plz::decompress(&packed, size), raw[..size]);
    case(&mut batch, &raw[..size], &packed, true);
    case(&mut batch, &raw[..size], &fields(21), false);
    check(false, batch);
}

#[test]
fn plz_rejects_incomplete_or_inconsistent_blocks() {
    let mut batch = Vec::new();
    let case = |batch: &mut Vec<u8>, raw: &[u8], data: &[u8], ok: bool| {
        assert_eq!(
            plz::try_decompress(data, raw.len()).as_deref(),
            ok.then_some(raw)
        );
        super::decode::case(batch, raw, data, ok);
    };
    let raw = b"Literal sequence followed by a match. ".repeat(16);
    let packed = compress(&raw);
    assert!(packed.len() < raw.len());
    case(&mut batch, &raw, &packed, true);
    for len in 1..packed.len() {
        case(&mut batch, &raw, &packed[..len], false);
    }
    for bytes in [&[0xff][..], &[0x50, 0], &[0x52, 0, 0]] {
        case(&mut batch, &raw, bytes, false);
    }
    for (at, bytes) in [
        (0, &[0x10][..]),
        (0, &[0x20]),
        (0, &[0x30]),
        (0, &[0x40]),
        (9, &[0, 0, 0]),
        (9, &[255, 255, 255]),
        (8, &[224]),
        (8, &[223]),
        (1, &[255; 4]),
        (5, &[255; 4]),
        (12, &[0x81, 1]),
        (12, &[255]),
        (12, &[0; 33]),
    ] {
        let mut invalid = packed.clone();
        invalid[at..at + bytes.len()].copy_from_slice(bytes);
        case(&mut batch, &raw, &invalid, false);
    }
    let mut trailing = packed.clone();
    trailing.extend([0, 0]);
    case(&mut batch, &raw, &trailing, false);
    for lane in 0..4 {
        let mut invalid = packed.clone();
        let at = packed.len() - 16 + 4 * lane;
        invalid[at..at + 4].fill(0);
        case(&mut batch, &raw, &invalid, false);
    }
    case(&mut batch, &raw[1..], &packed, false);
    check(true, batch.clone());
    check(false, batch);
}

#[test]
fn plz_context_tables_cover_all_lanes_and_partial_groups() {
    let mut batch = Vec::new();
    for (period, tag) in [(1, 0x53), (4, 0x54)] {
        let mut seed = 17u32;
        let raw: Vec<_> = (0..8195)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed as u8 & 63) | (((i / period) & 3) << 6) as u8
            })
            .collect();
        for tail in 0..4 {
            let bytes = &raw[..8192 + tail];
            let packed = compress(bytes);
            assert_eq!(packed[0], tag);
            assert!(plz::direct(&packed));
            assert_eq!(plz::decompress(&packed, bytes.len()), bytes);
            case(&mut batch, bytes, &packed, true);
            for len in [12, 27, 31, 64, packed.len() - 17, packed.len() - 1] {
                case(&mut batch, bytes, &packed[..len], false);
            }
            let mut invalid = packed.clone();
            invalid[0] = 0x56;
            case(&mut batch, bytes, &invalid, false);
        }
    }
    check(true, batch.clone());
    check(false, batch);
}

#[test]
fn plz_inline_literals_follow_matches_and_reject_truncated_models() {
    let mut seed = 73u32;
    let mut raw = vec![0x67u8];
    for i in 1..65536 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let prev = raw[i - 1];
        raw.push(if i > 100 && i % 29 < 9 {
            raw[i - 97]
        } else {
            (prev.wrapping_add(0x30) & 0xf0) | (seed as u8 & 15)
        });
    }
    let encoded = compress(&raw);
    assert_eq!(encoded[0], 0x55);
    assert!(u32::from_le_bytes(encoded[8..12].try_into().unwrap()) >> 8 > 1);
    assert_eq!(plz::decompress(&encoded, raw.len()), raw);
    let mut batch = Vec::new();
    case(&mut batch, &raw, &encoded, true);
    for end in [32, 267, 268, 384, encoded.len() - 18, encoded.len() - 1] {
        assert!(plz::try_decompress(&encoded[..end], raw.len()).is_none());
        case(&mut batch, &raw, &encoded[..end], false);
    }
    check(true, batch.clone());
    check(false, batch);
}

#[test]
fn plz_two_byte_matches_and_distance_slots() {
    let mut batch = Vec::new();
    for (n, code, low, middle, width) in [
        (16, 3, 0, 0, 0),
        (17, 11, 1, 0, 0),
        (35, 12, 3, 0, 0),
        (63, 13, 15, 0, 0),
        (64, 14, 0, 0, 1),
        (127, 15, 15, 1, 1),
        ((1 << 20) - 2, 41, 14, (1 << 14) - 1, 14),
    ] {
        let mut block = vec![0x50];
        let w = u32::ilog2(n);
        block.extend((w + width).to_le_bytes());
        block.extend(n.to_le_bytes());
        block.extend([1, 0, 0]);
        constant_models(&mut block, [12 + w as u8, 0, code], low, 0x73);
        let bits = (n as u64 - (1 << w)) | ((middle as u64) << w);
        block.extend_from_slice(&bits.to_le_bytes()[..(w + width).div_ceil(8) as usize]);
        for _ in 0..4 {
            block.extend(65536u32.to_le_bytes());
        }
        let raw = vec![0x73; n as usize + 2];
        assert_eq!(plz::decompress(&block, raw.len()), raw);
        case(&mut batch, &raw, &block, true);
    }
    check(true, batch.clone());
    check(false, batch);
}
