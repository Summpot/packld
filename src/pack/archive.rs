//! An archive's symbol index points to member headers. Preserve the entire
//! name and symbol ordering and relocate those offsets, including both COFF maps.
use super::{Changed, Policy, Stats};
use anyhow::{Context, Result, ensure};
use object::read::archive::{ArchiveFile, ArchiveOffset};
use rayon::prelude::*;
use std::{collections::HashMap, fs, io::Read, ops::Range, path::Path};

const HEADER: usize = 60;

struct Member<'a> {
    offset: usize,
    name: &'a [u8],
    data: &'a [u8],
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

pub fn transform(input: &[u8], policy: &Policy) -> Result<Option<Changed>> {
    let mut at = 8;
    let mut members = Vec::new();
    while at < input.len() {
        let h = input
            .get(at..at + HEADER)
            .context("incomplete archive header")?;
        ensure!(&h[58..] == b"\x60\n", "invalid archive member header");
        let name = h[..16].trim_ascii_end();
        if name.starts_with(b"#1/") || name.starts_with(b"__.SYMDEF") || name == b"/<ECSYMBOLS>/" {
            return Ok(None);
        }
        let size = std::str::from_utf8(&h[48..58])?.trim().parse::<usize>()?;
        let begin = at + HEADER;
        let data = input[begin..]
            .get(..size)
            .context("truncated archive member")?;
        members.push(Member {
            offset: at,
            name,
            data,
        });
        at = (begin + size).next_multiple_of(2);
    }
    let edits = members
        .par_iter()
        .map(|member| match member.name {
            b"/" | b"//" | b"/SYM64/" => Ok(None),
            _ => super::object(
                member.data,
                &Policy {
                    member_offset: member.offset,
                    ..*policy
                },
            )
            .with_context(|| format!("archive member {}", String::from_utf8_lossy(member.name))),
        })
        .collect::<Result<Vec<_>>>()?;
    if edits.iter().all(Option::is_none) {
        return Ok(None);
    }

    let mut stats = Stats::default();
    let mut offsets = HashMap::with_capacity(members.len());
    let mut indexes: Vec<(Range<usize>, Index)> = Vec::new();
    let mut out = Vec::with_capacity(input.len());
    out.extend_from_slice(&input[..8]);
    for (member, edit) in members.into_iter().zip(edits) {
        let offset = out.len();
        offsets.insert(member.offset, offset);
        out.extend_from_slice(&input[member.offset..member.offset + HEADER]);
        let begin = out.len();
        if let Some(change) = edit {
            stats.merge(change.stats)?;
            stats.members += 1;
            let len = format!("{:<10}", change.bytes.len());
            ensure!(len.len() == 10, "archive member too large");
            out[offset + 48..offset + 58].copy_from_slice(len.as_bytes());
            out.extend_from_slice(&change.bytes);
        } else {
            out.extend_from_slice(member.data);
            let flavor = match member.name {
                b"/" if indexes.is_empty() => Some(Index::Gnu),
                b"/" => Some(Index::Coff),
                b"/SYM64/" => Some(Index::Gnu64),
                _ => None,
            };
            if let Some(flavor) = flavor {
                indexes.push((begin..out.len(), flavor));
            }
        }
        if out.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    for (range, flavor) in indexes {
        relocate(&mut out[range], flavor, &offsets)?;
    }
    Ok(Some(Changed { bytes: out, stats }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
