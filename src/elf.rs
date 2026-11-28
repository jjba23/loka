// hasp -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The shared objects an ELF file names in its dynamic section.
//!
//! The lock screen loads the running system's `libpam` at run time.  On a
//! store build (Nix, Guix) that library is reached from a process whose loader
//! only knows the store's paths, so the distribution library's own dependencies
//! -- `libaudit`, `libeconf` -- are not findable by the loader and `dlopen`
//! fails with "libaudit.so.1: cannot open shared object file".  The fix is to
//! open those dependencies first, and the list of them has to come from the
//! object itself: parsing the loader's error text works only until a
//! distribution words it differently.
//!
//! Only what is needed is read: the section headers, the dynamic section and
//! its string table.  `DT_NEEDED` entries are file offsets into that table, so
//! no virtual-address translation is involved.  Nothing here is specific to
//! PAM; it is the small amount of ELF every dynamic linker already parses.

use std::fs;
use std::path::Path;

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];

/// `ELFCLASS32` / `ELFCLASS64`.
const ELFCLASS32: u8 = 1;
const ELFCLASS64: u8 = 2;

/// `ELFDATA2LSB` / `ELFDATA2MSB`.
const ELFDATA2LSB: u8 = 1;
const ELFDATA2MSB: u8 = 2;

/// `SHT_DYNAMIC`: the section holding the `DT_*` entries.
const SHT_DYNAMIC: u32 = 6;

const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;

/// A file is read no larger than this; every real `libpam` is far smaller, and
/// a lock screen must not allocate whatever a file claims to be.
const MAX_OBJECT: u64 = 32 * 1024 * 1024;

/// The most entries read from one object.
const MAX_NEEDED: usize = 128;

/// The shared objects `path` needs, in the order the object names them.
///
/// `None` when the file is not a readable ELF object, or when its section
/// headers were stripped: the caller then has nothing better than the loader's
/// own error message.
pub fn needed(path: &Path) -> Option<Vec<String>> {
    let metadata = fs::metadata(path).ok()?;

    if !metadata.is_file() || metadata.len() > MAX_OBJECT {
        return None;
    }

    parse(&fs::read(path).ok()?)
}

/// The shared objects `bytes` needs.  Pure, so the reader can be tested
/// against a real library and against a truncated one.
pub fn parse(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.len() < 0x34 || bytes[..4] != ELF_MAGIC {
        return None;
    }

    let wide = match bytes[4] {
        ELFCLASS64 => true,
        ELFCLASS32 => false,
        _ => return None,
    };
    let little = match bytes[5] {
        ELFDATA2LSB => true,
        ELFDATA2MSB => false,
        _ => return None,
    };

    let header = Header { wide, little };
    let sections = header.sections(bytes)?;

    let dynamic = sections
        .iter()
        .find(|section| section.kind == SHT_DYNAMIC)?;
    // `sh_link` names the section holding the strings the entries point into.
    let strings = sections.get(usize::try_from(dynamic.link).ok()?)?;

    let table = slice(bytes, strings.offset, strings.size)?;
    let entries = slice(bytes, dynamic.offset, dynamic.size)?;
    let width = if wide { 16 } else { 8 };
    let mut needed = Vec::new();

    for entry in entries.chunks_exact(width).take(MAX_NEEDED) {
        let (tag, value) = if wide {
            (i64_at(entry, 0, little)?, i64_at(entry, 8, little)?)
        } else {
            (
                i64::from(i32_at(entry, 0, little)?),
                i64::from(u32_at(entry, 4, little)?),
            )
        };

        if tag == DT_NULL {
            break;
        }

        if tag != DT_NEEDED {
            continue;
        }

        let offset = usize::try_from(value).ok()?;
        let name = c_string(table.get(offset..)?)?;

        if !name.is_empty() && !needed.contains(&name) {
            needed.push(name);
        }
    }

    Some(needed)
}

// ---------------------------------------------------------------------------
// The section headers
// ---------------------------------------------------------------------------

struct Header {
    wide: bool,
    little: bool,
}

#[derive(Clone, Copy)]
struct Section {
    kind: u32,
    offset: usize,
    size: usize,
    link: u32,
}

impl Header {
    fn sections(&self, bytes: &[u8]) -> Option<Vec<Section>> {
        let (offset_at, entry_size_at, count_at) = if self.wide {
            (0x28, 0x3a, 0x3c)
        } else {
            (0x20, 0x2e, 0x30)
        };

        let offset = self.address(bytes, offset_at)?;
        let entry_size = usize::from(self.u16_at(bytes, entry_size_at)?);
        let count = usize::from(self.u16_at(bytes, count_at)?);

        if count == 0 || offset == 0 {
            return None;
        }

        let expected = if self.wide { 64 } else { 40 };

        if entry_size < expected {
            return None;
        }

        let minimum = if self.wide { 0x28 } else { 0x24 };
        let mut sections = Vec::with_capacity(count);

        for index in 0..count {
            let start = offset.checked_add(index.checked_mul(entry_size)?)?;
            let entry = bytes.get(start..start.checked_add(minimum)?)?;
            let section = if self.wide {
                Section {
                    kind: self.u32_at(entry, 4)?,
                    offset: self.address(entry, 0x18)?,
                    size: self.address(entry, 0x20)?,
                    link: self.u32_at(entry, 0x28)?,
                }
            } else {
                Section {
                    kind: self.u32_at(entry, 4)?,
                    offset: self.address(entry, 0x10)?,
                    size: self.address(entry, 0x14)?,
                    link: self.u32_at(entry, 0x18)?,
                }
            };

            sections.push(section);
        }

        Some(sections)
    }

    /// A field sized `u32` in a 32-bit object and `u64` in a 64-bit one, which
    /// is the width of every offset and size in the structures read here.
    fn address(&self, bytes: &[u8], offset: usize) -> Option<usize> {
        let value = if self.wide {
            u64_at(bytes, offset, self.little)?
        } else {
            u64::from(u32_at(bytes, offset, self.little)?)
        };

        usize::try_from(value).ok()
    }

    fn u16_at(&self, bytes: &[u8], offset: usize) -> Option<u16> {
        u16_at(bytes, offset, self.little)
    }

    fn u32_at(&self, bytes: &[u8], offset: usize) -> Option<u32> {
        u32_at(bytes, offset, self.little)
    }
}

fn slice(bytes: &[u8], offset: usize, size: usize) -> Option<&[u8]> {
    bytes.get(offset..offset.checked_add(size)?)
}

fn u16_at(bytes: &[u8], offset: usize, little: bool) -> Option<u16> {
    let window: [u8; 2] = bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?;

    Some(if little {
        u16::from_le_bytes(window)
    } else {
        u16::from_be_bytes(window)
    })
}

fn u32_at(bytes: &[u8], offset: usize, little: bool) -> Option<u32> {
    let window: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;

    Some(if little {
        u32::from_le_bytes(window)
    } else {
        u32::from_be_bytes(window)
    })
}

fn i32_at(bytes: &[u8], offset: usize, little: bool) -> Option<i32> {
    u32_at(bytes, offset, little).map(|value| value as i32)
}

fn u64_at(bytes: &[u8], offset: usize, little: bool) -> Option<u64> {
    let window: [u8; 8] = bytes.get(offset..offset.checked_add(8)?)?.try_into().ok()?;

    Some(if little {
        u64::from_le_bytes(window)
    } else {
        u64::from_be_bytes(window)
    })
}

fn i64_at(bytes: &[u8], offset: usize, little: bool) -> Option<i64> {
    u64_at(bytes, offset, little).map(|value| value as i64)
}

/// One NUL-terminated string at the start of `bytes`.
fn c_string(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|byte| *byte == 0)?;

    std::str::from_utf8(&bytes[..end]).ok().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::{MAX_OBJECT, needed, parse};

    #[test]
    fn a_truncated_or_foreign_file_names_nothing() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"not an elf object at all"), None);
        // Right magic, nothing behind it.
        assert_eq!(parse(b"\x7fELF"), None);
        // Right magic, an unknown class and byte order.
        let mut header = vec![0x7f, b'E', b'L', b'F', 9, 9];
        header.resize(0x40, 0);

        assert_eq!(parse(&header), None);
    }

    #[test]
    fn an_object_without_sections_names_nothing() {
        // A 64-bit little-endian ELF header whose section headers were stripped.
        let mut bytes = vec![0x7f, b'E', b'L', b'F', 2, 1, 1];
        bytes.resize(0x40, 0);

        assert_eq!(parse(&bytes), None);
    }

    #[test]
    fn the_machines_pam_names_its_own_dependencies() {
        // The case the reader exists for: a distribution `libpam` names
        // `libaudit`, which a store-built process cannot find on its own.
        let Some(needed) = std::path::Path::new("/usr/lib64/libpam.so.0")
            .is_file()
            .then(|| needed(std::path::Path::new("/usr/lib64/libpam.so.0")))
            .flatten()
        else {
            // A machine without PAM, or a build sandbox without it, has
            // nothing to read here.
            return;
        };

        assert!(!needed.is_empty(), "libpam links something");
        assert!(
            needed.iter().any(|name| name.starts_with("libc.so")),
            "every object links the C library: {needed:?}"
        );
        assert!(
            needed
                .iter()
                .all(|name| !name.is_empty() && !name.contains('/')),
            "a needed entry is a soname: {needed:?}"
        );
        assert!(
            needed.len() <= super::MAX_NEEDED,
            "the reader caps the list"
        );
    }

    #[test]
    fn an_absurdly_large_file_is_not_read() {
        assert_eq!(MAX_OBJECT, 32 * 1024 * 1024);

        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("huge.so");

        std::fs::File::create(&path)
            .expect("the file")
            .set_len(MAX_OBJECT + 1)
            .expect("its length");

        assert_eq!(needed(&path), None);
    }
}
