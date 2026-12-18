//! Test oracle using cumulative distributions and a bit-at-a-time reader.
//! No packed slots, vector lookahead or shared output buffer.
use super::{
    ALIGN_LOG, DELTA, DIRECT, INITIAL, LANES, LITERAL_LOG, ORDER1, POSITION, PREVIOUS, REPEAT,
    SEQUENCE_LOG,
};

fn model(input: &mut &[u8], log: u32, alphabet: usize) -> Option<Vec<u32>> {
    let mut cumulative = vec![0];
    let mut total = 0;
    while total < 1 << log {
        let mut n = u32::from(*input.split_off_first()?);
        if n >= 192 {
            cumulative.resize(cumulative.len() + 1 + (n & 15) as usize, total);
            total += 1 + ((n >> 4) & 3);
            cumulative.push(total);
        } else if n >= 131 {
            cumulative.resize(cumulative.len() + n as usize - 129, total);
        } else {
            if n >= 128 {
                n = ((n - 128) << 8) + u32::from(*input.split_off_first()?);
                if n < 128 {
                    return None;
                }
            }
            total += n;
            cumulative.push(total);
        }
        if cumulative.len() > alphabet + 1 {
            return None;
        }
    }
    (total == 1 << log).then_some(cumulative)
}

pub(super) fn decode(input: &[u8], size: usize) -> Option<Vec<u8>> {
    decode_with_history(input, size, &[])
}

pub(crate) fn decode_with_history(input: &[u8], size: usize, history: &[u8]) -> Option<Vec<u8>> {
    if !(1..=1 << 20).contains(&size) || input.is_empty() || input.len() > 1 << 20 {
        return None;
    }
    if let [REPEAT, byte] = input {
        return Some(vec![*byte; size]);
    }
    let mode = input[0];
    if input.len() < 32 || !matches!(mode, DIRECT | DELTA | POSITION | PREVIOUS | ORDER1) {
        return None;
    }
    let nbits = u32::from_le_bytes(input[1..5].try_into().ok()?) as usize;
    let nlit = u32::from_le_bytes(input[5..9].try_into().ok()?) as usize & 0xff_ffff;
    let count = input[8] as usize;
    let mut tokens = u32::from_le_bytes([input[9], input[10], input[11], 0]) as usize;
    if tokens == 0 || tokens > size / 2 + 1 || nlit > size || count > 223 {
        return None;
    }
    let (body, tail) = input.split_at(input.len() - 4 * LANES);
    let (dict, mut data) = body[12..].split_at_checked(2 * count)?;
    let words = dict.as_chunks::<2>().0;
    let mut map = [0; 256];
    if mode == ORDER1 {
        if count != 0 {
            return None;
        }
        let (ids, rest) = data.split_at_checked(256)?;
        map.copy_from_slice(ids);
        data = rest;
    }
    let mut tables = Vec::new();
    for alphabet in [
        33 + count,
        33 + count,
        33 + count,
        33 + count,
        80,
        42,
        42,
        42,
        42,
    ] {
        tables.push((SEQUENCE_LOG, model(&mut data, SEQUENCE_LOG, alphabet)?));
    }
    tables.push((ALIGN_LOG, model(&mut data, ALIGN_LOG, 16)?));
    let staged = if mode >= POSITION { 4 } else { 1 };
    for i in 0..if mode == ORDER1 { 17 } else { staged } {
        let log = if mode == ORDER1 && i < 16 {
            8
        } else {
            LITERAL_LOG
        };
        tables.push((log, model(&mut data, log, 256)?));
    }
    let (extras, refill) = data.split_at_checked(nbits.div_ceil(8))?;
    if !nbits.is_multiple_of(8) && *extras.last()? >> (nbits % 8) != 0 {
        return None;
    }
    let (pairs, tail_bytes) = refill.as_chunks::<2>();
    if !tail_bytes.is_empty() {
        return None;
    }
    let mut pairs = pairs.iter();
    let mut bit = 0;
    let mut read = |width: usize| {
        let mut value = 1usize << width;
        for i in 0..width {
            value |= (((extras.get(bit / 8)? >> (bit % 8)) & 1) as usize) << i;
            bit += 1;
        }
        Some(value)
    };
    let mut states = [0u32; LANES];
    for (state, &bytes) in states.iter_mut().zip(tail.as_chunks::<4>().0) {
        *state = u32::from_le_bytes(bytes);
        if *state < INITIAL {
            return None;
        }
    }
    let mut symbol = |id: usize, lane: usize| {
        let (log, model) = &tables[id];
        let state = &mut states[lane];
        let x = *state % (1 << log);
        let code = model.partition_point(|&v| v <= x) - 1;
        *state = (*state >> log) * (model[code + 1] - model[code]) + (x - model[code]);
        if *state < INITIAL {
            *state = (*state << 16) + u32::from(u16::from_le_bytes(*pairs.next()?));
        }
        Some(code)
    };
    let mut literals = Vec::<u8>::with_capacity(nlit);
    for i in 0..if mode == ORDER1 { 0 } else { nlit } {
        let table = match mode {
            POSITION => i % 4,
            PREVIOUS if i >= 4 => usize::from(literals[i - 4] / 64),
            _ => 0,
        };
        literals.push(symbol(10 + table, i % 4)? as u8);
    }
    let mut literals = literals.into_iter();
    let size = size + history.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(history);
    let mut remaining = nlit;
    let mut recent = [1usize, 4, 8, 16];
    let mut phrase = None;
    while out.len() < size {
        let l = if let Some(tag) = phrase.take() {
            tag
        } else {
            tokens = tokens.checked_sub(1)?;
            let prev = out.last().copied().unwrap_or(0);
            symbol(usize::from((map[prev as usize] >> 4) & 3), 0)?
        };
        let (l, m, code) = if l < 33 {
            let m = symbol(4, 1)?;
            let table = 5 + 2 * usize::from(m < 2) + usize::from(l == 0);
            (l, m, symbol(table, 2)?)
        } else {
            let w = u16::from_le_bytes(*words.get(l - 33)?) as usize;
            if w < 0x8000 {
                phrase = Some(l + 1);
            }
            let code = (w / 1024) % 32;
            if code >= 11 {
                return None;
            }
            (w % 16, (w / 16) % 64, code)
        };
        let ll = if l < 16 { l } else { read(l - 12)? };
        let ml = if m < 64 { m } else { read(m - 60)? };
        let distance = if code < 4 {
            recent[code]
        } else {
            let slot = if code < 11 { code - 3 } else { code - 10 };
            let value = if slot < 4 {
                slot
            } else {
                let width = slot / 2 - 1;
                ((1 + (slot & 1)) << width) + read(width)?
            };
            if code >= 11 {
                value * 16 + symbol(9, 1)?
            } else {
                value
            }
        };
        remaining = remaining.checked_sub(ll)?;
        for _ in 0..ll {
            let mut b = if mode == ORDER1 {
                let p = out.last().copied().unwrap_or(0);
                let v = symbol(10 + usize::from(map[p as usize] & 15), 3)?;
                if v == 255 {
                    symbol(26, 3)? as u8
                } else {
                    v as u8
                }
            } else {
                literals.next()?
            };
            if mode == DELTA && out.len() >= recent[0] {
                b = b.wrapping_add(out[out.len() - recent[0]]);
            }
            out.push(b);
        }
        if out.len() == size {
            if m != 0 || code != 0 {
                return None;
            }
            break;
        }
        if distance > out.len() || out.len() + ml + 2 + remaining > size {
            return None;
        }
        recent[..=code.min(3)].rotate_right(1);
        recent[0] = distance;
        for _ in 0..ml + 2 {
            out.push(out[out.len() - distance]);
        }
    }
    (tokens == 0
        && phrase.is_none()
        && remaining == 0
        && literals.len() == 0
        && states == [INITIAL; LANES]
        && bit == nbits
        && pairs.len() == 0)
        .then(|| out.split_off(history.len()))
}
