// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the `.upd_info` ELF section AppImage tooling embeds in the
//! AppImage's own binary to carry its update-information string.
//!
//! Reads only the ELF header, the section header table, `.shstrtab` and
//! `.upd_info` itself — never the whole file, which for an AppImage is
//! routinely hundreds of MB of squashfs payload this never needs to look
//! at. `Source` abstracts over where those bytes come from: an in-memory
//! slice (used by this module's own tests, which build small synthetic
//! ELF files) or a `File` read with seeks (used by `read_upd_info_from_path`,
//! the one real callers should use).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The most any one metadata read (a header table, `.shstrtab`,
/// `.upd_info`) may ask for. Real ones are a few KiB at most; a sparse
/// file can declare a section far larger than its disk usage, and the
/// file-length check alone would still let that allocate gigabytes.
const MAX_READ: u64 = 1 << 20;

trait Source {
    /// Returns exactly `len` bytes starting at `offset`, or `None` if that
    /// range doesn't fully exist (covers both a malformed/truncated file
    /// and offset/len arithmetic that doesn't fit the source).
    fn read_range(&mut self, offset: u64, len: u64) -> Option<Vec<u8>>;
}

impl Source for &[u8] {
    fn read_range(&mut self, offset: u64, len: u64) -> Option<Vec<u8>> {
        let offset = usize::try_from(offset).ok()?;
        let len = usize::try_from(len).ok()?;
        Some(self.get(offset..)?.get(..len)?.to_vec())
    }
}

impl Source for File {
    fn read_range(&mut self, offset: u64, len: u64) -> Option<Vec<u8>> {
        // `len` comes straight from a header field (`sh_size`) in a file
        // that isn't trusted — bound it against the real file length
        // before allocating, so a crafted or truncated file can't make
        // `vec![0u8; len]` panic with a capacity overflow or abort the
        // process trying to allocate more than available memory. The
        // `&[u8]` impl above already can't over-read for the same reason
        // (`get(..len)` on a buffer that's only as long as it is).
        let end = offset.checked_add(len)?;
        if len > MAX_READ || end > self.metadata().ok()?.len() {
            return None;
        }
        self.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = vec![0u8; usize::try_from(len).ok()?];
        self.read_exact(&mut buf).ok()?;
        Some(buf)
    }
}

fn read_uint(
    source: &mut impl Source,
    offset: u64,
    size: usize,
    little_endian: bool,
) -> Option<u64> {
    let slice = source.read_range(offset, size as u64)?;
    let mut buf = [0u8; 8];
    if little_endian {
        buf[..size].copy_from_slice(&slice);
        Some(u64::from_le_bytes(buf))
    } else {
        buf[8 - size..].copy_from_slice(&slice);
        Some(u64::from_be_bytes(buf))
    }
}

fn section_name(shstrtab: &[u8], name_idx: usize) -> Option<&str> {
    let rest = shstrtab.get(name_idx..)?;
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    std::str::from_utf8(&rest[..end]).ok()
}

/// Finds a section named exactly `.upd_info` via the section header string
/// table and returns its content with trailing NUL bytes trimmed. `None`
/// for anything that isn't a well-formed ELF, 32- or 64-bit, either
/// endianness, or that has no such section.
#[cfg(test)]
pub fn read_upd_info(mut bytes: &[u8]) -> Option<String> {
    read_upd_info_from(&mut bytes)
}

/// Same as `read_upd_info`, but reads only the bytes it needs from `path`
/// instead of requiring the whole file already loaded into memory.
pub fn read_upd_info_from_path(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    read_upd_info_from(&mut file)
}

/// Byte offset of the squashfs image appended to an AppImage's ELF runtime:
/// the end of the ELF's section header table, which is how AppImage tooling
/// locates it. `None` for a non-ELF file or an implausible header. Reads
/// only the header; nothing is executed.
pub fn squashfs_offset(path: &Path) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let source = &mut file;
    let header = source.read_range(0, 20)?;
    if header[0..4] != [0x7f, b'E', b'L', b'F'] {
        return None;
    }
    let (word, little_endian) = match (header[4], header[5]) {
        (1, 1) => (4usize, true),
        (2, 1) => (8, true),
        (1, 2) => (4, false),
        (2, 2) => (8, false),
        _ => return None,
    };
    let e_shoff = read_uint(source, (24 + 2 * word) as u64, word, little_endian)?;
    let base = (24 + 3 * word + 4) as u64;
    let e_shentsize = read_uint(source, base + 6, 2, little_endian)?;
    let e_shnum = read_uint(source, base + 8, 2, little_endian)?;
    e_shentsize.checked_mul(e_shnum)?.checked_add(e_shoff)
}

fn read_upd_info_from(source: &mut impl Source) -> Option<String> {
    let header = source.read_range(0, 20)?;
    if header[0..4] != [0x7f, b'E', b'L', b'F'] {
        return None;
    }
    let is_64 = match header[4] {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little_endian = match header[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    let word: usize = if is_64 { 8 } else { 4 };

    let e_shoff = read_uint(source, (24 + 2 * word) as u64, word, little_endian)?;
    let base = (24 + 3 * word + 4) as u64;
    // e_ehsize, e_phentsize, e_phnum each take 2 bytes before e_shentsize.
    let e_shentsize = read_uint(source, base + 6, 2, little_endian)?;
    let e_shnum = read_uint(source, base + 8, 2, little_endian)?;
    let e_shstrndx = read_uint(source, base + 10, 2, little_endian)?;

    let offset_rel = (8 + 2 * word) as u64;
    let size_rel = (8 + 3 * word) as u64;

    let shstrtab_entry_off = e_shstrndx.checked_mul(e_shentsize)?.checked_add(e_shoff)?;
    let shstrtab_offset = read_uint(
        source,
        shstrtab_entry_off.checked_add(offset_rel)?,
        word,
        little_endian,
    )?;
    let shstrtab_size = read_uint(
        source,
        shstrtab_entry_off.checked_add(size_rel)?,
        word,
        little_endian,
    )?;
    let shstrtab = source.read_range(shstrtab_offset, shstrtab_size)?;

    for i in 0..e_shnum {
        let entry_off = i.checked_mul(e_shentsize)?.checked_add(e_shoff)?;
        let name_idx = read_uint(source, entry_off, 4, little_endian)? as usize;
        if section_name(&shstrtab, name_idx) != Some(".upd_info") {
            continue;
        }
        let sec_offset = read_uint(
            source,
            entry_off.checked_add(offset_rel)?,
            word,
            little_endian,
        )?;
        let sec_size = read_uint(
            source,
            entry_off.checked_add(size_rel)?,
            word,
            little_endian,
        )?;
        let data = source.read_range(sec_offset, sec_size)?;
        let trimmed = &data[..data.iter().position(|&b| b == 0).unwrap_or(data.len())];
        return Some(String::from_utf8_lossy(trimmed).into_owned());
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Hand-assembles a minimal valid ELF64 little-endian file: header,
    /// each named section's data, a `.shstrtab` section, and the section
    /// header table. Exists only so these tests are self-contained, with
    /// no fixture files committed to the repo.
    pub(crate) fn build_test_elf64_le(sections: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = vec![0u8; 64]; // ELF64 header, filled in below

        // Section data, in order, immediately after the header.
        let mut data_spans = Vec::new();
        for (_, data) in sections {
            let offset = out.len();
            out.extend_from_slice(data);
            data_spans.push((offset, data.len()));
        }

        // String table: leading NUL (index 0 = empty name), then each
        // section name including ".shstrtab" itself, NUL-terminated.
        let mut shstrtab = vec![0u8];
        let mut name_offsets = Vec::new();
        for (name, _) in sections {
            name_offsets.push(shstrtab.len());
            shstrtab.extend_from_slice(name.as_bytes());
            shstrtab.push(0);
        }
        let shstrtab_name_offset = shstrtab.len();
        shstrtab.extend_from_slice(b".shstrtab");
        shstrtab.push(0);

        let shstrtab_file_offset = out.len();
        out.extend_from_slice(&shstrtab);

        let shoff = out.len();
        let shentsize = 64u16;
        let shnum = sections.len() as u16 + 2; // null section + real sections + shstrtab

        // Section 0: SHN_UNDEF, all zero.
        out.extend_from_slice(&[0u8; 64]);

        let mut push_shdr = |name_off: u32, file_off: u64, size: u64| {
            out.extend_from_slice(&name_off.to_le_bytes()); // sh_name
            out.extend_from_slice(&1u32.to_le_bytes()); // sh_type = PROGBITS
            out.extend_from_slice(&0u64.to_le_bytes()); // sh_flags
            out.extend_from_slice(&0u64.to_le_bytes()); // sh_addr
            out.extend_from_slice(&file_off.to_le_bytes()); // sh_offset
            out.extend_from_slice(&size.to_le_bytes()); // sh_size
            out.extend_from_slice(&0u32.to_le_bytes()); // sh_link
            out.extend_from_slice(&0u32.to_le_bytes()); // sh_info
            out.extend_from_slice(&0u64.to_le_bytes()); // sh_addralign
            out.extend_from_slice(&0u64.to_le_bytes()); // sh_entsize
        };

        for (i, (offset, len)) in data_spans.iter().enumerate() {
            push_shdr(name_offsets[i] as u32, *offset as u64, *len as u64);
        }
        push_shdr(
            shstrtab_name_offset as u32,
            shstrtab_file_offset as u64,
            shstrtab.len() as u64,
        );

        let shstrndx = shnum - 1;

        // Fill in the ELF64 header now that layout is known.
        out[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        out[4] = 2; // ELFCLASS64
        out[5] = 1; // ELFDATA2LSB
        out[6] = 1; // EV_CURRENT
        out[24..32].copy_from_slice(&0u64.to_le_bytes()); // e_entry
        out[32..40].copy_from_slice(&0u64.to_le_bytes()); // e_phoff
        out[40..48].copy_from_slice(&(shoff as u64).to_le_bytes()); // e_shoff
        out[48..52].copy_from_slice(&0u32.to_le_bytes()); // e_flags
        out[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        out[54..56].copy_from_slice(&0u16.to_le_bytes()); // e_phentsize
        out[56..58].copy_from_slice(&0u16.to_le_bytes()); // e_phnum
        out[58..60].copy_from_slice(&shentsize.to_le_bytes()); // e_shentsize
        out[60..62].copy_from_slice(&shnum.to_le_bytes()); // e_shnum
        out[62..64].copy_from_slice(&shstrndx.to_le_bytes()); // e_shstrndx

        out
    }

    #[test]
    fn finds_upd_info_section_among_others() {
        let elf = build_test_elf64_le(&[
            (".text", b"\x90\x90"),
            (
                ".upd_info",
                b"gh-releases-zsync|me|repo|latest|App-*.AppImage.zsync\0\0\0",
            ),
        ]);
        assert_eq!(
            read_upd_info(&elf).unwrap(),
            "gh-releases-zsync|me|repo|latest|App-*.AppImage.zsync"
        );
    }

    #[test]
    fn read_upd_info_from_path_matches_the_in_memory_reader() {
        let elf = build_test_elf64_le(&[
            (".text", b"\x90\x90"),
            (
                ".upd_info",
                b"gh-releases-zsync|me|repo|latest|App-*.AppImage.zsync\0\0\0",
            ),
        ]);
        let path = std::env::temp_dir().join(format!(
            "caerus-appimage-elf-test-{}.bin",
            std::process::id()
        ));
        std::fs::write(&path, &elf).unwrap();
        let result = read_upd_info_from_path(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            result.unwrap(),
            "gh-releases-zsync|me|repo|latest|App-*.AppImage.zsync"
        );
    }

    #[test]
    fn read_upd_info_from_path_returns_none_for_a_missing_file() {
        let path = std::env::temp_dir().join("caerus-appimage-elf-test-does-not-exist.bin");
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_upd_info_from_path(&path), None);
    }

    #[test]
    fn reads_e_shentsize_from_its_own_offset_not_e_ehsize() {
        let mut elf = build_test_elf64_le(&[
            (".text", b"\x90\x90"),
            (".upd_info", b"zsync|https://example.com/App.AppImage.zsync"),
        ]);
        // e_ehsize sits right before e_shentsize in the header; give it a
        // bogus value distinct from the real e_shentsize (64) so a reader
        // that mixes up the two offsets corrupts the section-table stride
        // and fails to find `.upd_info`.
        elf[52..54].copy_from_slice(&999u16.to_le_bytes());
        assert_eq!(
            read_upd_info(&elf).unwrap(),
            "zsync|https://example.com/App.AppImage.zsync"
        );
    }

    #[test]
    fn malformed_header_values_return_none_instead_of_panicking() {
        let mut elf = build_test_elf64_le(&[(".text", b"\x90")]);
        // e_shoff near usize::MAX makes `e_shstrndx * e_shentsize + e_shoff`
        // overflow a naive (unchecked) addition.
        elf[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(read_upd_info(&elf), None);
    }

    #[test]
    fn returns_none_for_non_elf_or_missing_section() {
        assert_eq!(read_upd_info(b"not an elf"), None);
        let elf = build_test_elf64_le(&[(".text", b"\x90")]);
        assert_eq!(read_upd_info(&elf), None);
    }
}
