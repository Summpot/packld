//! Only the linked packld initializers have a known call graph. Both complete
//! input .text sections must remain native, including private decoder helpers.
use super::{Codec, Phdr, Target, u64_le};
use crate::pack::Runtime;
use object::{
    LittleEndian as LE, Object, ObjectSection, ObjectSymbol, RelocationFlags, RelocationTarget,
    SectionFlags, SectionKind, elf::*, read::elf::ElfFile64,
};

pub(super) struct Early {
    pub end: usize,
    pub marker_offset: usize,
    pub marker_address: usize,
}

pub(super) fn inspect(
    bytes: &[u8],
    segment: Phdr,
    target: Target,
    codec: Codec,
    initializer: usize,
    kind: Runtime,
) -> Option<Early> {
    let file = ElfFile64::<LE>::parse(bytes).ok()?;
    let library = matches!(kind, Runtime::NativeAotLibrary | Runtime::ZigAotLibrary);
    let marker = file.section_by_name(if kind == Runtime::ZigAotLibrary {
        ".packld.early.zig"
    } else {
        ".packld.early"
    })?;
    let data = marker.data().ok()?;
    let name = if library {
        if data.len() != 48 || data[16..].iter().any(|&b| b != 0) {
            return None;
        }
        "packld_aot_init"
    } else {
        // All prepared assets may belong to unreferenced archive members.
        // The weak start and stop symbols then describe an empty stream.
        if data.len() != 16 {
            return None;
        }
        "initialize"
    };
    let address = |i| {
        marker
            .address()
            .wrapping_add(i as u64)
            .wrapping_add(u64_le(data, i)) as usize
    };
    if address(0) != initializer {
        return None;
    }
    let mut end = segment.vaddr;
    for (unit, (name, address)) in target
        .runtime(codec, kind)
        .into_iter()
        .zip([(name, initializer), ("packld_decode_v1", address(8))])
    {
        let input = ElfFile64::<LE>::parse(unit).ok()?;
        let text = input.section_by_name(".text")?;
        let anchor = input.symbol_by_name(name)?;
        if anchor.section_index()? != text.index()
            || input
                .sections()
                .any(|s| s.kind() == SectionKind::Text && s.index() != text.index())
        {
            return None;
        }
        let start = address.checked_sub(anchor.address() as usize)?;
        let limit = start.checked_add(text.size() as usize)?;
        if start < segment.vaddr || limit > segment.vaddr + segment.filesz {
            return None;
        }
        end = end.max(limit);

        // -fno-plt keeps calls to libc independent of the position of .plt.
        // If a user supplied a local implementation or the compiler emitted
        // a direct call to a different external, we cannot bound that code.
        for (_, relocation) in text.relocations() {
            let RelocationTarget::Symbol(index) = relocation.target() else {
                continue;
            };
            let symbol = input.symbol_by_index(index).ok()?;
            if !symbol.is_undefined() {
                continue;
            }
            let name = symbol.name().ok()?;
            // The library initializer calls the CRT only after restoring code.
            if (library && name == "_init")
                || matches!(
                    name,
                    "__start_packld_assets" | "__stop_packld_assets" | "packld_decode_v1"
                )
            {
                continue;
            }
            let RelocationFlags::Elf { r_type } = relocation.flags() else {
                return None;
            };
            let via_got = if target.arm() {
                matches!(r_type, R_AARCH64_ADR_GOT_PAGE | R_AARCH64_LD64_GOT_LO12_NC)
            } else {
                matches!(
                    r_type,
                    R_X86_64_GOTPCREL | R_X86_64_GOTPCRELX | R_X86_64_REX_GOTPCRELX
                )
            };
            if !via_got
                || !file
                    .dynamic_symbols()
                    .any(|s| s.is_undefined() && s.name() == Ok(name))
            {
                return None;
            }
        }
    }
    // The decoder may need constants, fixup slots, or compressed records.
    // The native prefix must also cover such ranges in a combined RX load.
    for section in file.sections() {
        let SectionFlags::Elf { sh_flags } = section.flags() else {
            return None;
        };
        if sh_flags & u64::from(SHF_ALLOC | SHF_EXECINSTR) == u64::from(SHF_ALLOC)
            && section.address() as usize >= segment.vaddr
            && (section.address() as usize) < segment.vaddr + segment.memsz
        {
            end = end.max(section.address().checked_add(section.size())? as usize);
        }
    }
    Some(Early {
        end,
        marker_offset: marker.file_range()?.0.try_into().ok()?,
        marker_address: marker.address().try_into().ok()?,
    })
}
