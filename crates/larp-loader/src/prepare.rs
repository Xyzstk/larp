//! Turns a title's image into something the Windows loader maps but does
//! not run. Pure byte manipulation, so it is testable on any host.

use larp_pe::layout::{self, dir, dll_flags, file_flags};
use larp_pe::{ImageInfo, PeError};

#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error(transparent)]
    Pe(#[from] PeError),
    #[error("cannot patch image: {0}")]
    Patch(&'static str),
}

/// A patched copy of an image plus everything we need from the original.
#[derive(Debug, Clone)]
pub struct PreparedImage {
    /// Parsed from the *original* bytes: imports, TLS callbacks and entry
    /// point as the title expects them.
    pub info: ImageInfo,
    /// The patched bytes to hand to the Windows loader.
    pub bytes: Vec<u8>,
    /// BLAKE3 of the original bytes: identifies the exact build.
    pub original_hash: blake3::Hash,
}

impl PreparedImage {
    /// File name for the patched copy, unique per original build.
    pub fn file_name(&self) -> String {
        format!("larp-image-{}.dll", &self.original_hash.to_hex()[..16])
    }
}

/// Produces the patched copy. The changes are:
///
/// * `IMAGE_FILE_DLL` set, entry point cleared: the OS maps it like a DLL
///   and calls nothing;
/// * import directory points to its empty terminator and the bound-import
///   directory is cleared: we bind the original slots using `info.imports`;
/// * TLS callback pointer cleared: the OS still allocates static TLS for
///   the image, but callbacks only run when we call them (after binding);
///   its base relocation is made a no-op so the 0 survives a rebase;
/// * `FORCE_INTEGRITY` cleared, checksum zeroed: the copy is unsigned.
pub fn prepare(original: &[u8]) -> Result<PreparedImage, PrepareError> {
    let info = ImageInfo::parse(original)?;
    let original_hash = blake3::hash(original);
    prepare_parsed(original.to_vec(), info, original_hash)
}

/// Prepares an owned image in place, avoiding a second full-size allocation.
pub fn prepare_owned(original: Vec<u8>) -> Result<PreparedImage, PrepareError> {
    let info = ImageInfo::parse(&original)?;
    let original_hash = blake3::hash(&original);
    prepare_parsed(original, info, original_hash)
}

fn prepare_parsed(
    mut bytes: Vec<u8>,
    info: ImageInfo,
    original_hash: blake3::Hash,
) -> Result<PreparedImage, PrepareError> {
    let fh = layout::file_header_offset(&bytes).ok_or(PrepareError::Patch("no file header"))?;
    let opt =
        layout::optional_header_offset(&bytes).ok_or(PrepareError::Patch("no optional header"))?;

    let characteristics = info.characteristics | file_flags::DLL;
    write_u16(
        &mut bytes,
        fh + layout::FILE_HEADER_CHARACTERISTICS,
        characteristics,
    )?;
    write_u32(&mut bytes, opt + layout::OPT_ADDRESS_OF_ENTRY_POINT, 0)?;
    write_u32(&mut bytes, opt + layout::OPT_CHECKSUM, 0)?;
    let dll_characteristics = info.dll_characteristics & !dll_flags::FORCE_INTEGRITY;
    write_u16(
        &mut bytes,
        opt + layout::OPT_DLL_CHARACTERISTICS,
        dll_characteristics,
    )?;

    // Windows 10 assigns static TLS to the prepared DLL when its empty
    // import table is present. The parser has already walked one descriptor
    // per module up to the null terminator, regardless of the recorded Size.
    if let Some(at) = layout::data_directory_offset(&bytes, dir::IMPORT) {
        let rva = layout::read_u32(&bytes, at).ok_or(PrepareError::Patch("no import RVA"))?;
        if rva != 0 {
            let terminator = u32::try_from(info.imports.len())
                .ok()
                .and_then(|count| count.checked_mul(IMPORT_DESCRIPTOR_SIZE))
                .and_then(|offset| rva.checked_add(offset))
                .ok_or(PrepareError::Patch("import terminator RVA overflow"))?;
            write_u32(&mut bytes, at, terminator)?;
            write_u32(&mut bytes, at + 4, IMPORT_DESCRIPTOR_SIZE)?;
        }
    }
    if let Some(at) = layout::data_directory_offset(&bytes, dir::BOUND_IMPORT) {
        write(&mut bytes, at, &[0; layout::DATA_DIRECTORY_SIZE])?;
    }

    if let Some(tls) = &info.tls
        && tls.callbacks_va != 0
    {
        let at = info
            .rva_to_file_offset(tls.directory_rva)
            .ok_or(PrepareError::Patch("TLS directory is not file-backed"))?;
        write_u64(
            &mut bytes,
            at as usize + layout::TLS64_ADDRESS_OF_CALLBACKS,
            0,
        )?;
        // The field's base relocation would turn the 0 into `delta` whenever
        // the loader maps the copy away from its preferred base (Wine always
        // does for DYNAMIC_BASE images), and the loader then reads callbacks
        // from there. Make that entry a no-op.
        let field_rva = tls_callbacks_rva(tls.directory_rva)
            .ok_or(PrepareError::Patch("TLS callback RVA overflow"))?;
        neutralize_dir64_relocations(&mut bytes, &info, field_rva)?;
    }

    Ok(PreparedImage {
        info,
        bytes,
        original_hash,
    })
}

/// Size of an IMAGE_IMPORT_DESCRIPTOR in the PE file.
const IMPORT_DESCRIPTOR_SIZE: u32 = 20;
const DIR64: u16 = 10;

fn dir64_target(page: u32, entry: u16) -> Option<u32> {
    (entry >> 12 == DIR64)
        .then(|| page.checked_add(u32::from(entry & 0xFFF)))
        .flatten()
}

fn tls_callbacks_rva(directory_rva: u32) -> Option<u32> {
    directory_rva.checked_add(layout::TLS64_ADDRESS_OF_CALLBACKS as u32)
}

/// Neutralizes DIR64 entries that point at the TLS callback field.
/// Walk the relocation directory in place: preparing an image needs only the
/// matching entry offsets, not a temporary vector proportional to all relocs.
fn neutralize_dir64_relocations(
    bytes: &mut [u8],
    info: &ImageInfo,
    target_rva: u32,
) -> Result<(), PrepareError> {
    let Some(d) = layout::data_directory_offset(bytes, dir::BASERELOC) else {
        return Ok(());
    };
    let (Some(rva), Some(size)) = (layout::read_u32(bytes, d), layout::read_u32(bytes, d + 4))
    else {
        return Ok(());
    };
    let Some(start) = info.rva_to_file_offset(rva).filter(|_| size != 0) else {
        return Ok(());
    };
    let (Ok(mut at), Ok(size)) = (usize::try_from(start), usize::try_from(size)) else {
        return Ok(());
    };
    let Some(end) = at.checked_add(size) else {
        return Ok(());
    };
    while at
        .checked_add(8)
        .is_some_and(|header_end| header_end <= end)
    {
        let (Some(page), Some(block)) =
            (layout::read_u32(bytes, at), layout::read_u32(bytes, at + 4))
        else {
            break;
        };
        let Ok(block) = usize::try_from(block) else {
            break;
        };
        let Some(block_end) = at.checked_add(block) else {
            break;
        };
        if block < 8 || block_end > end {
            break;
        }
        let Some(entries_start) = at.checked_add(8) else {
            break;
        };
        for entry in (entries_start..block_end).step_by(2) {
            let Some(entry_end) = entry.checked_add(2) else {
                break;
            };
            if entry_end > block_end {
                break;
            }
            let Some(raw) = bytes.get(entry..entry_end) else {
                break;
            };
            let value = u16::from_le_bytes([raw[0], raw[1]]);
            if dir64_target(page, value) == Some(target_rva) {
                write_u16(bytes, entry, 0)?; // IMAGE_REL_BASED_ABSOLUTE
            }
        }
        at = block_end;
    }
    Ok(())
}

fn write_u16(bytes: &mut [u8], at: usize, v: u16) -> Result<(), PrepareError> {
    write(bytes, at, &v.to_le_bytes())
}
fn write_u32(bytes: &mut [u8], at: usize, v: u32) -> Result<(), PrepareError> {
    write(bytes, at, &v.to_le_bytes())
}
fn write_u64(bytes: &mut [u8], at: usize, v: u64) -> Result<(), PrepareError> {
    write(bytes, at, &v.to_le_bytes())
}
fn write(bytes: &mut [u8], at: usize, v: &[u8]) -> Result<(), PrepareError> {
    bytes
        .get_mut(at..at + v.len())
        .ok_or(PrepareError::Patch("header field outside of file"))?
        .copy_from_slice(v);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_owned_reuses_input_allocation_and_matches_borrowed_output() {
        let original = build_pe(0x1000, &[DIR64 << 12 | 0x018, DIR64 << 12 | 0x020]);
        let borrowed = prepare(&original).expect("borrowed preparation should accept the fixture");

        let owned_input = original.clone();
        let input_ptr = owned_input.as_ptr();
        let input_capacity = owned_input.capacity();
        let owned =
            prepare_owned(owned_input).expect("owned preparation should accept the fixture");

        assert_eq!(
            owned.bytes.as_ptr(),
            input_ptr,
            "owned preparation must reuse the input allocation"
        );
        assert_eq!(
            owned.bytes.capacity(),
            input_capacity,
            "owned preparation must not grow the input allocation"
        );
        assert_eq!(
            owned.bytes, borrowed.bytes,
            "owned and borrowed paths must produce identical patched bytes"
        );
        assert_eq!(
            owned.original_hash,
            blake3::hash(&original),
            "hash must identify the unmodified image"
        );
        assert_eq!(owned.original_hash, borrowed.original_hash);
        assert_eq!(
            layout::read_u16(&owned.bytes, RELOC_BLOCK + 8),
            Some(0),
            "TLS callback relocation must be neutralised on the owned path"
        );
        assert_eq!(
            layout::read_u16(&owned.bytes, RELOC_BLOCK + 10),
            Some(DIR64 << 12 | 0x020),
            "unrelated relocation must be preserved on the owned path"
        );
        assert_eq!(owned.info.machine, borrowed.info.machine);
        assert_eq!(owned.info.size_of_image, borrowed.info.size_of_image);
        assert_eq!(owned.info.sections.len(), borrowed.info.sections.len());
    }

    #[test]
    fn odd_relocation_block_size_does_not_read_into_the_next_block() {
        const DIR64: u16 = 10;
        let mut data = build_pe(0x1000, &[DIR64 << 12 | 0x018]);
        // The block ends halfway through its one relocation entry. The second
        // byte belongs to the following data and must not be overwritten.
        data[RELOC_BLOCK + 4..RELOC_BLOCK + 8].copy_from_slice(&9u32.to_le_bytes());

        let prepared = prepare(&data).expect("an incomplete relocation entry must be skipped");

        assert_eq!(
            layout::read_u64(&prepared.bytes, TLS_CALLBACKS_FIELD),
            Some(0),
            "the callback pointer itself must still be cleared"
        );
        assert_eq!(
            &prepared.bytes[RELOC_BLOCK + 8..RELOC_BLOCK + 10],
            &[0x18, 0xA0],
            "a partial relocation entry must not be read or modified"
        );
    }

    #[test]
    fn dir64_target_rejects_page_offset_overflow() {
        assert_eq!(dir64_target(u32::MAX - 0x7FF, 0xA800), None);
        assert_eq!(dir64_target(0x2000, 0xA123), Some(0x2123));
        assert_eq!(dir64_target(u32::MAX, 0x9800), None);
        assert_eq!(tls_callbacks_rva(u32::MAX - 23), None);
        assert_eq!(tls_callbacks_rva(0x2000), Some(0x2018));
    }

    const IMAGE_BASE: u64 = 0x140_000_000;
    const SIZE_OF_IMAGE: u32 = 0x2000;

    const LFANEW: usize = 0x80;
    const FILE_HEADER: usize = LFANEW + layout::NT_SIGNATURE_SIZE;
    const OPTIONAL_HEADER: usize = FILE_HEADER + layout::FILE_HEADER_SIZE;
    const SECTION_HEADER: usize = OPTIONAL_HEADER + 240;
    const SECTION_RAW: usize = 0x200;

    /// File offsets of the fields the tests poke at.
    const TLS_CALLBACKS_FIELD: usize = SECTION_RAW + layout::TLS64_ADDRESS_OF_CALLBACKS;
    const RELOC_BLOCK: usize = SECTION_RAW + 0x200;

    /// Minimal PE32+ with a live TLS callback pointer (directory at RVA 0x1000,
    /// array at RVA 0x1100) and a single base relocation block at RVA 0x1200
    /// holding `entries`.
    fn build_pe(page_address: u32, entries: &[u16]) -> Vec<u8> {
        let mut data = vec![0u8; SECTION_RAW + 0x400];
        data[0] = b'M';
        data[1] = b'Z';
        data[layout::DOS_E_LFANEW..layout::DOS_E_LFANEW + 4]
            .copy_from_slice(&(LFANEW as u32).to_le_bytes());

        data[LFANEW..LFANEW + 4].copy_from_slice(b"PE\0\0");
        data[FILE_HEADER..FILE_HEADER + 2].copy_from_slice(&0x8664u16.to_le_bytes()); // Machine: AMD64
        data[FILE_HEADER + 2..FILE_HEADER + 4].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections
        data[FILE_HEADER + 16..FILE_HEADER + 18].copy_from_slice(&240u16.to_le_bytes()); // SizeOfOptionalHeader

        data[OPTIONAL_HEADER..OPTIONAL_HEADER + 2].copy_from_slice(&0x20Bu16.to_le_bytes()); // Magic: PE32+
        data[OPTIONAL_HEADER + 20..OPTIONAL_HEADER + 24].copy_from_slice(&0x1000u32.to_le_bytes()); // AddressOfEntryPoint
        data[OPTIONAL_HEADER + 24..OPTIONAL_HEADER + 32].copy_from_slice(&IMAGE_BASE.to_le_bytes());
        data[OPTIONAL_HEADER + 32..OPTIONAL_HEADER + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SectionAlignment
        data[OPTIONAL_HEADER + 36..OPTIONAL_HEADER + 40].copy_from_slice(&0x200u32.to_le_bytes()); // FileAlignment
        data[OPTIONAL_HEADER + 56..OPTIONAL_HEADER + 60]
            .copy_from_slice(&SIZE_OF_IMAGE.to_le_bytes());
        data[OPTIONAL_HEADER + 60..OPTIONAL_HEADER + 64]
            .copy_from_slice(&(SECTION_RAW as u32).to_le_bytes()); // SizeOfHeaders
        data[OPTIONAL_HEADER + 68..OPTIONAL_HEADER + 70].copy_from_slice(&3u16.to_le_bytes()); // Subsystem: CUI
        data[OPTIONAL_HEADER + 108..OPTIONAL_HEADER + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes

        // Base relocation directory (index 5).
        let baserecl = OPTIONAL_HEADER
            + layout::OPT_DATA_DIRECTORY
            + dir::BASERELOC * layout::DATA_DIRECTORY_SIZE;
        data[baserecl..baserecl + 4].copy_from_slice(&0x1200u32.to_le_bytes());
        data[baserecl + 4..baserecl + 8]
            .copy_from_slice(&(8 + entries.len() as u32 * 2).to_le_bytes());
        // TLS directory (index 9).
        let tls_dir =
            OPTIONAL_HEADER + layout::OPT_DATA_DIRECTORY + 9 * layout::DATA_DIRECTORY_SIZE;
        data[tls_dir..tls_dir + 4].copy_from_slice(&0x1000u32.to_le_bytes());
        data[tls_dir + 4..tls_dir + 8].copy_from_slice(&0x28u32.to_le_bytes());

        // One section covering RVA 0x1000..0x2000, raw data at 0x200.
        data[SECTION_HEADER..SECTION_HEADER + 5].copy_from_slice(b".text");
        data[SECTION_HEADER + 8..SECTION_HEADER + 12].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualSize
        data[SECTION_HEADER + 12..SECTION_HEADER + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
        data[SECTION_HEADER + 16..SECTION_HEADER + 20].copy_from_slice(&0x400u32.to_le_bytes()); // SizeOfRawData
        data[SECTION_HEADER + 20..SECTION_HEADER + 24]
            .copy_from_slice(&(SECTION_RAW as u32).to_le_bytes());

        // TLS directory at file 0x200 with a live callback array at RVA 0x1100.
        data[TLS_CALLBACKS_FIELD..TLS_CALLBACKS_FIELD + 8]
            .copy_from_slice(&(IMAGE_BASE + 0x1100).to_le_bytes());
        data[SECTION_RAW + 0x100..SECTION_RAW + 0x108]
            .copy_from_slice(&(IMAGE_BASE + 0x1200).to_le_bytes());

        // Relocation block: page RVA then the entries.
        data[RELOC_BLOCK..RELOC_BLOCK + 4].copy_from_slice(&page_address.to_le_bytes());
        data[RELOC_BLOCK + 4..RELOC_BLOCK + 6]
            .copy_from_slice(&((8 + entries.len() * 2) as u16).to_le_bytes());
        for (i, entry) in entries.iter().enumerate() {
            let at = RELOC_BLOCK + 8 + i * 2;
            data[at..at + 2].copy_from_slice(&entry.to_le_bytes());
        }
        data
    }

    /// A relocation page RVA near 4 GiB must not overflow when the entry offset
    /// is added: the entry can never name a field in the image, so it is skipped.
    #[test]
    fn dir64_reloc_page_rva_overflow_is_skipped() {
        const DIR64: u16 = 10;
        let data = build_pe(0xFFFF_FFF0, &[DIR64 << 12 | 0xFF0]);

        let prepared = prepare(&data).expect("overflowing relocation RVA must not abort prepare");

        // The TLS callback pointer is still neutralised...
        assert_eq!(
            layout::read_u64(&prepared.bytes, TLS_CALLBACKS_FIELD),
            Some(0)
        );
        // ...and the bogus entry is left exactly as it was.
        assert_eq!(
            layout::read_u16(&prepared.bytes, RELOC_BLOCK + 8),
            Some(DIR64 << 12 | 0xFF0)
        );
    }

    /// Every matching relocation is neutralised, while unrelated entries stay intact.
    #[test]
    fn dir64_relocs_on_tls_callbacks_field_are_neutralised() {
        const DIR64: u16 = 10;
        // 0x1018 is the callback pointer field (TLS directory 0x1000 + 24);
        // 0x1020 is some other field and must be left alone.
        let data = build_pe(
            0x1000,
            &[
                DIR64 << 12 | 0x018,
                DIR64 << 12 | 0x020,
                DIR64 << 12 | 0x018,
            ],
        );

        let prepared = prepare(&data).expect("valid relocation RVA must prepare");

        assert_eq!(
            layout::read_u64(&prepared.bytes, TLS_CALLBACKS_FIELD),
            Some(0)
        );
        assert_eq!(
            layout::read_u16(&prepared.bytes, RELOC_BLOCK + 8),
            Some(0),
            "the DIR64 entry on the callback field must become IMAGE_REL_BASED_ABSOLUTE"
        );
        assert_eq!(
            layout::read_u16(&prepared.bytes, RELOC_BLOCK + 10),
            Some(DIR64 << 12 | 0x020),
            "an unrelated DIR64 entry must be untouched"
        );
        assert_eq!(
            layout::read_u16(&prepared.bytes, RELOC_BLOCK + 12),
            Some(0),
            "every DIR64 entry targeting the TLS callback field must be neutralised"
        );
    }
}
