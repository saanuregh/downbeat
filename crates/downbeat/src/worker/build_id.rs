//! Content-derived build identity for workers and servers when `DOWNBEAT_BUILD` is not set.
//!
//! Reads the ELF64 `NT_GNU_BUILD_ID` note when the linker embedded one, otherwise computes a
//! bounded SHA-256 content fingerprint of the executable, falling back to modification time only
//! when the binary cannot be read. Avoiding modification time keeps identical replicas unpacked at
//! different timestamps on one build id instead of thrashing `schedule_state.planned_build` every
//! minute, while bounding the fallback read keeps startup fast even on large unstripped binaries.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use sha2::{Digest as _, Sha256};

const PT_NOTE: u32 = 4;
const NT_GNU_BUILD_ID: u32 = 3;
const MAX_PHNUM: usize = 128;
const MAX_NOTE_BYTES: u64 = 64 * 1024;

const FULL_HASH_LIMIT: u64 = 1024 * 1024;
const EDGE_BYTES: usize = 64 * 1024;
const SLICE_BYTES: usize = 16 * 1024;
const MIDDLE_SLICES: u64 = 14;

/// What build this process is: `DOWNBEAT_BUILD` when set, otherwise the binary's name and a
/// content-derived build digest of `/proc/self/exe`.
pub(crate) fn build_id() -> String {
    static EXE_BUILD: OnceLock<String> = OnceLock::new();
    if let Ok(build) = std::env::var(crate::env::BUILD) {
        return build;
    }
    EXE_BUILD.get_or_init(executable_build_id).clone()
}

fn executable_build_id() -> String {
    let exe = std::env::current_exe().ok();
    let name = exe
        .as_ref()
        .and_then(|path| path.file_name())
        .map_or_else(|| "unknown".to_owned(), |name| name.to_string_lossy().into_owned());
    let digest = digest_executable(Path::new("/proc/self/exe")).or_else(|| exe.as_deref().and_then(digest_executable));
    if let Some(digest) = digest {
        return format!("{name}@{digest}");
    }
    let modified = exe
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_secs());
    format!("{name}@{modified}")
}

fn digest_executable(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    if let Some(id) = elf_gnu_build_id(&mut file) {
        return Some(id);
    }
    fingerprint_file(&mut file)
}

/// Reads the linker-generated `NT_GNU_BUILD_ID` note from an ELF64 executable, if present.
/// Returns at most the first 8 bytes as 16 lowercase hex digits.
fn elf_gnu_build_id(file: &mut File) -> Option<String> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut header = [0_u8; 64];
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"\x7fELF" || header[4] != 2 {
        return None;
    }
    let little = match header[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    let read_u16 = |slice: &[u8]| -> u16 {
        let bytes: [u8; 2] = slice.try_into().unwrap_or([0; 2]);
        if little { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) }
    };
    let read_u32 = |slice: &[u8]| -> u32 {
        let bytes: [u8; 4] = slice.try_into().unwrap_or([0; 4]);
        if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) }
    };
    let read_u64 = |slice: &[u8]| -> u64 {
        let bytes: [u8; 8] = slice.try_into().unwrap_or([0; 8]);
        if little { u64::from_le_bytes(bytes) } else { u64::from_be_bytes(bytes) }
    };

    let phoff = read_u64(&header[32..40]);
    let phentsize = usize::from(read_u16(&header[54..56]));
    let phnum = usize::from(read_u16(&header[56..58])).min(MAX_PHNUM);
    if phoff == 0 || phentsize < 56 || phnum == 0 {
        return None;
    }

    let table_len = phentsize.checked_mul(phnum)?;
    file.seek(SeekFrom::Start(phoff)).ok()?;
    let mut table = vec![0_u8; table_len];
    file.read_exact(&mut table).ok()?;

    for index in 0..phnum {
        let entry = &table[index * phentsize..(index + 1) * phentsize];
        if read_u32(&entry[0..4]) != PT_NOTE {
            continue;
        }
        let offset = read_u64(&entry[8..16]);
        let filesz = read_u64(&entry[32..40]);
        let align = read_u64(&entry[48..56]);
        if filesz == 0 || filesz > MAX_NOTE_BYTES {
            continue;
        }
        let Ok(len) = usize::try_from(filesz) else { continue };
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut notes = vec![0_u8; len];
        if file.read_exact(&mut notes).is_err() {
            continue;
        }
        let step = if align == 8 { 8 } else { 4 };
        if let Some(id) = parse_gnu_build_id_note(&notes, step, read_u32) {
            return Some(id);
        }
    }
    None
}

fn parse_gnu_build_id_note(notes: &[u8], step: usize, read_u32: impl Fn(&[u8]) -> u32) -> Option<String> {
    let align_up = |offset: usize| -> Option<usize> {
        let rem = offset % step;
        if rem == 0 { Some(offset) } else { offset.checked_add(step - rem) }
    };

    let mut cursor = 0_usize;
    while cursor.checked_add(12).is_some_and(|end| end <= notes.len()) {
        let namesz = usize::try_from(read_u32(&notes[cursor..cursor + 4])).ok()?;
        let descsz = usize::try_from(read_u32(&notes[cursor + 4..cursor + 8])).ok()?;
        let note_type = read_u32(&notes[cursor + 8..cursor + 12]);
        let name_start = cursor + 12;
        let name_end = name_start.checked_add(namesz)?;
        let desc_start = align_up(name_end)?;
        let desc_end = desc_start.checked_add(descsz)?;
        if desc_end > notes.len() {
            return None;
        }
        if note_type == NT_GNU_BUILD_ID && &notes[name_start..name_end] == b"GNU\0" && descsz > 0 {
            let desc = &notes[desc_start..desc_end];
            return Some(hex::encode(&desc[..desc.len().min(8)]));
        }
        cursor = align_up(desc_end)?;
    }
    None
}

/// Content fingerprint for binaries without a GNU Build-ID: hashes the file length plus every byte
/// of files up to 1 MiB, or head (64 KiB), tail (64 KiB), and 14 evenly-spaced 16 KiB slices across
/// larger files (352 KiB total, avoiding multi-second reads over unstripped debuginfo).
fn fingerprint_file(file: &mut File) -> Option<String> {
    let len = file.metadata().ok()?.len();
    let mut hasher = Sha256::new();
    hasher.update(len.to_le_bytes());

    let mut buffer = [0_u8; 16_384];
    let mut hash_range = |file: &mut File, offset: u64, mut remaining: usize| -> Option<()> {
        file.seek(SeekFrom::Start(offset)).ok()?;
        while remaining > 0 {
            let want = remaining.min(buffer.len());
            match file.read(&mut buffer[..want]) {
                Ok(0) => return None,
                Ok(read) => {
                    hasher.update(&buffer[..read]);
                    remaining -= read;
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
        Some(())
    };

    if len <= FULL_HASH_LIMIT {
        hash_range(file, 0, usize::try_from(len).ok()?)?;
    } else {
        let edge = u64::try_from(EDGE_BYTES).ok()?;
        let slice = u64::try_from(SLICE_BYTES).ok()?;
        hash_range(file, 0, EDGE_BYTES)?;
        let interior = len.saturating_sub(edge * 2);
        if interior >= slice {
            let span = interior - slice;
            for index in 0..MIDDLE_SLICES {
                let offset = edge + (span * index) / (MIDDLE_SLICES - 1);
                hash_range(file, offset, SLICE_BYTES)?;
            }
        }
        hash_range(file, len - edge, EDGE_BYTES)?;
    }
    Some(hex::encode(&hasher.finalize()[..8]))
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write as _;

    use super::{elf_gnu_build_id, executable_build_id, fingerprint_file};

    #[test]
    fn executable_build_id_uses_stable_content_digest() {
        let first = executable_build_id();
        let second = executable_build_id();
        assert_eq!(first, second);
        let (_, digest) = first.rsplit_once('@').expect("name@digest format");
        assert_eq!(digest.len(), 16, "{first}");
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()), "{first}");
    }

    #[test]
    fn elf_gnu_build_id_extracts_note_past_other_notes() {
        let path = std::env::temp_dir().join(format!("downbeat-elf-note-{}.bin", uuid::Uuid::new_v4()));
        let mut bytes = vec![0_u8; 256];
        // Minimal little-endian ELF64 header with one PT_NOTE program header at offset 64.
        bytes[0..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2; // 64-bit
        bytes[5] = 1; // little-endian
        bytes[32..40].copy_from_slice(&64_u64.to_le_bytes()); // e_phoff
        bytes[54..56].copy_from_slice(&56_u16.to_le_bytes()); // e_phentsize
        bytes[56..58].copy_from_slice(&1_u16.to_le_bytes()); // e_phnum

        // Two notes at offset 128: an ABI tag (type 1, 32 bytes) followed by GNU build-id (type 3, 36 bytes).
        let note_offset = 128_usize;
        let note_len = 68_usize;
        bytes[64..68].copy_from_slice(&4_u32.to_le_bytes()); // PT_NOTE
        bytes[72..80].copy_from_slice(&(note_offset as u64).to_le_bytes()); // p_offset
        bytes[96..104].copy_from_slice(&(note_len as u64).to_le_bytes()); // p_filesz
        bytes[112..120].copy_from_slice(&4_u64.to_le_bytes()); // p_align

        // Note 1: NT_GNU_ABI_TAG (type 1, namesz 4, descsz 16).
        bytes[note_offset..note_offset + 4].copy_from_slice(&4_u32.to_le_bytes());
        bytes[note_offset + 4..note_offset + 8].copy_from_slice(&16_u32.to_le_bytes());
        bytes[note_offset + 8..note_offset + 12].copy_from_slice(&1_u32.to_le_bytes());
        bytes[note_offset + 12..note_offset + 16].copy_from_slice(b"GNU\0");

        // Note 2: NT_GNU_BUILD_ID (type 3, namesz 4, descsz 20).
        let second = note_offset + 32;
        bytes[second..second + 4].copy_from_slice(&4_u32.to_le_bytes());
        bytes[second + 4..second + 8].copy_from_slice(&20_u32.to_le_bytes());
        bytes[second + 8..second + 12].copy_from_slice(&3_u32.to_le_bytes());
        bytes[second + 12..second + 16].copy_from_slice(b"GNU\0");
        let build_id: [u8; 20] = [
            0xde, 0xad, 0xbe, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x70, 0x80,
        ];
        bytes[second + 16..second + 36].copy_from_slice(&build_id);

        std::fs::write(&path, &bytes).unwrap();
        let mut file = File::open(&path).unwrap();
        let found = elf_gnu_build_id(&mut file);
        let _ = std::fs::remove_file(&path);
        assert_eq!(found.as_deref(), Some("deadbeef01234567"));
    }

    #[test]
    fn fingerprint_file_is_stable_across_copies_and_detects_edits() {
        let dir = std::env::temp_dir().join(format!("downbeat-fp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        let c = dir.join("c.bin");

        let mut payload = vec![0x5a_u8; 2 * 1024 * 1024];
        std::fs::write(&a, &payload).unwrap();
        std::fs::write(&b, &payload).unwrap();
        let tail = payload.len() - 10;
        payload[tail] ^= 0xff;
        let mut f = File::create(&c).unwrap();
        f.write_all(&payload).unwrap();

        let da = fingerprint_file(&mut File::open(&a).unwrap());
        let db = fingerprint_file(&mut File::open(&b).unwrap());
        let dc = fingerprint_file(&mut File::open(&c).unwrap());
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(da, db, "identical copies share one fingerprint");
        assert_ne!(da, dc, "tail edit changes fingerprint");
    }
}
