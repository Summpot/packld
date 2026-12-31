//! An archive's symbol index points to member headers. Preserve the entire
//! name and symbol ordering and relocate those offsets, including both COFF maps.
use super::{Changed, Policy, Stats};
use crate::codec::encoder;
use anyhow::{Context, Result, ensure};
use object::read::{
    ReadRef,
    archive::{ArchiveFile, ArchiveOffset},
};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::Path,
};

const HEADER: usize = 60;
const PROBE: usize = HEADER + super::PROBE_BYTES;

struct Member<'a> {
    offset: usize,
    name: &'a [u8],
    size: usize,
    data: Option<&'a [u8]>,
}

#[derive(Clone, Copy)]
enum Index {
    Gnu,
    Gnu64,
    Coff,
}

fn member_path(name: &[u8]) -> Option<&Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(std::ffi::OsStr::from_bytes(name)))
    }
    #[cfg(not(unix))]
    {
        Some(Path::new(std::str::from_utf8(name).ok()?))
    }
}

/// GNU thin member paths are relative to the archive, so a relocated copy
/// must store member contents. Unchanged thin archives stay at the original path.
pub fn materialize(input: &[u8], path: &Path) -> Result<Option<Vec<u8>>> {
    let file = ArchiveFile::parse(input)?;
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut at = 8;
    let mut out = b"!<arch>\n".to_vec();
    let mut indexes = vec![];
    let mut offsets = HashMap::new();
    while at < input.len() {
        let h = input
            .get(at..at + HEADER)
            .context("incomplete thin archive header")?;
        let name = h[..16].trim_ascii_end();
        let size = std::str::from_utf8(&h[48..58])?.trim().parse::<usize>()?;
        offsets.insert(at, out.len());
        out.extend_from_slice(h);
        let begin = at + HEADER;
        if matches!(name, b"/" | b"//" | b"/SYM64/") {
            let contents = input[begin..].get(..size).context("truncated thin index")?;
            if name != b"//" {
                let format = if name == b"/" {
                    Index::Gnu
                } else {
                    Index::Gnu64
                };
                indexes.push((out.len()..out.len() + size, format));
            }
            out.extend_from_slice(contents);
            at = (begin + size).next_multiple_of(2);
        } else {
            // Nested archive offsets use a different addressing convention.
            if name.contains(&b':') || !name.starts_with(b"/") {
                return Ok(None);
            }
            let member = file.member(ArchiveOffset(at as u64))?;
            let Some(relative) = member_path(member.name()) else {
                return Ok(None);
            };
            let source = parent.join(relative);
            if !source.is_file() {
                return Ok(None);
            }
            let Ok(mut stream) = fs::File::open(source) else {
                return Ok(None);
            };
            if stream.metadata()?.len() != size as u64 {
                return Ok(None);
            }
            out.try_reserve(size)?;
            if stream.read_to_end(&mut out)? != size {
                return Ok(None);
            }
            at = begin;
        }
        if out.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    for (range, format) in indexes {
        relocate(&mut out[range], format, &offsets)?;
    }
    Ok(Some(out))
}

fn relocate(index: &mut [u8], flavor: Index, offsets: &HashMap<usize, usize>) -> Result<()> {
    let width = if matches!(flavor, Index::Gnu64) { 8 } else { 4 };
    let decode = |bytes: &[u8]| -> usize {
        match flavor {
            Index::Gnu => u32::from_be_bytes(bytes.try_into().unwrap()) as usize,
            Index::Gnu64 => u64::from_be_bytes(bytes.try_into().unwrap()) as usize,
            Index::Coff => u32::from_le_bytes(bytes.try_into().unwrap()) as usize,
        }
    };
    let count = decode(index.get(..width).context("missing archive index count")?);
    ensure!(
        count <= (index.len() - width) / width,
        "truncated archive index"
    );
    for entry in index[width..].chunks_exact_mut(width).take(count) {
        let old = decode(entry);
        let &new = offsets
            .get(&old)
            .context("archive index references a missing member")?;
        match flavor {
            Index::Gnu => entry.copy_from_slice(&u32::try_from(new)?.to_be_bytes()),
            Index::Gnu64 => entry.copy_from_slice(&(new as u64).to_be_bytes()),
            Index::Coff => entry.copy_from_slice(&u32::try_from(new)?.to_le_bytes()),
        }
    }
    Ok(())
}

/// Replacements use offsets in the source archive. The linker receives all
/// untouched spans in their original order, including names and padding.
#[derive(Default)]
pub struct Output {
    pub stats: Stats,
    pub bitcode: bool,
    patches: Vec<(Range<usize>, Vec<u8>)>,
    length: usize,
}

impl Output {
    pub fn write_to(&self, mut source: impl Read + Seek, out: &mut impl Write) -> io::Result<()> {
        let mut cursor = 0;
        let mut copy = |from: usize, to: usize, writer: &mut _| -> io::Result<()> {
            if from < to {
                source.seek(SeekFrom::Start(from as u64))?;
                let size = (to - from) as u64;
                if io::copy(&mut source.by_ref().take(size), writer)? != size {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            Ok(())
        };
        for (range, bytes) in &self.patches {
            copy(cursor, range.start, out)?;
            out.write_all(bytes)?;
            cursor = range.end;
        }
        copy(cursor, self.length, out)
    }
}

pub fn transform<'a>(
    pool: &encoder::Pool,
    input: impl ReadRef<'a>,
    policy: &Policy,
) -> Result<Output> {
    let length = usize::try_from(input.len().ok().context("archive size")?)?;
    let mut out = Output {
        length,
        ..Default::default()
    };
    let mut at = 8;
    let mut members = Vec::new();
    let mut window = &[][..];
    let mut base = 0;
    let mut read_ahead = PROBE;
    while at < length {
        // Dense runs of short import members share one read. Sparse members
        // need only the archive header and the object identification prefix.
        let needed = (length - at).min(PROBE);
        ensure!(needed >= HEADER, "incomplete archive header");
        if at + needed > base + window.len() {
            base = at;
            window = input
                .read_bytes_at(at as u64, (length - at).min(read_ahead) as u64)
                .ok()
                .context("reading archive header")?;
        }
        let h = &window[at - base..at - base + needed];
        ensure!(&h[58..HEADER] == b"\x60\n", "invalid archive member header");
        let name = h[..16].trim_ascii_end();
        if name.starts_with(b"#1/") || name.starts_with(b"__.SYMDEF") || name == b"/<ECSYMBOLS>/" {
            out.bitcode = super::contains_bitcode(input);
            return Ok(out);
        }
        let size = std::str::from_utf8(&h[48..58])?.trim().parse::<usize>()?;
        let begin = at + HEADER;
        ensure!(size <= length - begin, "truncated archive member");
        read_ahead = if size <= 512 { 8192 } else { PROBE };
        let magic = &h[HEADER..HEADER + size.min(super::PROBE_BYTES)];
        let candidate = if matches!(name, b"/" | b"//" | b"/SYM64/") {
            false
        } else {
            out.bitcode |= super::is_bitcode(magic);
            super::possible(input, begin, size, magic, policy)
        };
        let data = if candidate {
            Some(
                input
                    .read_bytes_at(begin as u64, size as u64)
                    .ok()
                    .context("reading archive member")?,
            )
        } else {
            None
        };
        members.push(Member {
            offset: at,
            name,
            size,
            data,
        });
        at = (begin + size).next_multiple_of(2);
    }
    if !members.iter().any(|member| member.data.is_some()) {
        return Ok(out);
    }
    let edits = pool
        .map(&members, |member| {
            let Some(data) = member.data else {
                return Ok(None);
            };
            super::object(
                pool,
                data,
                &Policy {
                    member_offset: member.offset,
                    ..*policy
                },
            )
            .with_context(|| format!("archive member {}", String::from_utf8_lossy(member.name)))
        })
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    if edits.iter().all(Option::is_none) {
        return Ok(out);
    }

    let mut offsets = HashMap::with_capacity(members.len());
    let mut indexes = Vec::new();
    let mut next = 8;
    for (member, edit) in members.into_iter().zip(edits) {
        offsets.insert(member.offset, next);
        let begin = member.offset + HEADER;
        let end = begin + member.size;
        if let Some(Changed { mut bytes, stats }) = edit {
            out.stats.merge(stats)?;
            out.stats.members += 1;
            let size = format!("{:<10}", bytes.len());
            ensure!(size.len() == 10, "archive member too large");
            if bytes.len() % 2 == 1 {
                bytes.push(b'\n');
            }
            next += HEADER + bytes.len();
            let mut header = input
                .read_bytes_at(member.offset as u64, HEADER as u64)
                .ok()
                .context("reading member header")?
                .to_vec();
            header[48..58].copy_from_slice(size.as_bytes());
            out.patches.push((member.offset..begin, header));
            out.patches
                .push((begin..end.next_multiple_of(2).min(length), bytes));
        } else {
            let flavor = match member.name {
                b"/" if indexes.is_empty() => Some(Index::Gnu),
                b"/" => Some(Index::Coff),
                b"/SYM64/" => Some(Index::Gnu64),
                _ => None,
            };
            if let Some(flavor) = flavor {
                indexes.push((begin..end, flavor));
            }
            next += HEADER + member.size.next_multiple_of(2);
        }
    }
    for (range, flavor) in indexes {
        let mut bytes = input
            .read_bytes_at(range.start as u64, range.len() as u64)
            .ok()
            .context("reading archive index")?
            .to_vec();
        relocate(&mut bytes, flavor, &offsets)?;
        out.patches.push((range, bytes));
    }
    out.patches.sort_unstable_by_key(|(range, _)| range.start);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_reads_batch_short_members_and_detect_embedded_bitcode() {
        use crate::config::Data;
        use std::io::Cursor;

        struct Meter<'a> {
            source: Cursor<&'a [u8]>,
            bytes: usize,
            reads: usize,
        }

        impl Read for Meter<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                let count = self.source.read(buf)?;
                self.bytes += count;
                Ok(count)
            }
        }

        impl Seek for Meter<'_> {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.source.seek(pos)
            }
        }

        let policy = Policy {
            shuffle: true,
            min_bytes: 128 * 1024,
            group_readonly: true,
            data: Data::Auto,
            shared: false,
            native_aot: false,
            local_cpu_features: false,
            gnu: false,
            input_index: 0,
            member_offset: 0,
        };
        let mut bytes = b"!<arch>\n".to_vec();
        let mut add = |data: &[u8]| {
            writeln!(bytes, "{:<48}{:<10}\x60", "item.o/", data.len()).unwrap();
            bytes.extend_from_slice(data);
            if bytes.len() % 2 == 1 {
                bytes.push(b'\n');
            }
        };
        for _ in 0..1024 {
            add(&[0; 39]);
        }
        let mut opaque = vec![0; 1024 * 1024];
        opaque[..2].copy_from_slice(&[0x64, 0x86]);
        add(&opaque);
        add(b"BC\xc0\xde!");
        let cache = object::read::ReadCache::new(Meter {
            source: Cursor::new(bytes.as_slice()),
            bytes: 0,
            reads: 0,
        });
        let pool = encoder::pool(1, false);
        let result = transform(&pool, &cache, &policy).unwrap();
        assert!(result.bitcode && result.patches.is_empty());
        let meter = cache.into_inner();
        assert!(meter.reads < 64 && meter.bytes < bytes.len() / 4);
        let mut copy = Vec::new();
        result.write_to(Cursor::new(&bytes), &mut copy).unwrap();
        assert_eq!(copy, bytes);
        assert!(transform(&pool, &bytes[..bytes.len() - 2], &policy).is_err());
        assert!(
            result
                .write_to(Cursor::new(&bytes[..bytes.len() - 2]), &mut io::sink())
                .is_err()
        );
    }

    #[test]
    fn indexes_preserve_trailing_symbol_data() {
        let map = HashMap::from([(48usize, 1234usize)]);
        for index in [Index::Gnu, Index::Gnu64, Index::Coff] {
            let encode = |n: u32| match index {
                Index::Gnu => n.to_be_bytes().to_vec(),
                Index::Gnu64 => u64::from(n).to_be_bytes().to_vec(),
                Index::Coff => n.to_le_bytes().to_vec(),
            };
            let mut bytes = [encode(1), encode(48), b"foo\0".to_vec()].concat();
            relocate(&mut bytes, index, &map).unwrap();
            assert_eq!(bytes, [encode(1), encode(1234), b"foo\0".to_vec()].concat());
            assert!(relocate(&mut bytes, index, &map).is_err());
        }
    }
}
