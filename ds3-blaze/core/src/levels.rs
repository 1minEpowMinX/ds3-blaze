//! The game's list of levels and their restore points, read from an archive of
//! its install folder.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

/// Registry key the game's installer writes.
// The 32-bit view is named outright, since this program is a 64-bit one.
const INSTALL_KEY: &str = r"SOFTWARE\WOW6432Node\EA Games\Dead Space 3";

/// Value of [`INSTALL_KEY`] holding the install folder.
const INSTALL_VALUE: &str = "Install Dir";

/// Length of the buffer the install folder is read into, in UTF-16 units.
const PATH_LENGTH: usize = 1024;

/// Archive of the install folder that holds the level list.
const ARCHIVE: &str = "bigfile0.viv";

/// First bytes of an archive.
const ARCHIVE_MAGIC: &[u8] = b"BIGH";

/// Length of the archive's header, and of one entry of the index after it.
const HEADER_LENGTH: usize = 16;
const ENTRY_LENGTH: usize = 12;

/// Name hash of the level list in the archive's index.
const LIST_HASH: u32 = 0xE452_9CFE;

/// First bytes of the level list.
const LIST_START: &str = "/MAPNAME";

/// Most index entries and list bytes a read accepts.
// Both lengths come from the file, and a damaged one must not size a buffer.
const MAX_ENTRIES: u32 = 1 << 16;
const MAX_LIST_LENGTH: u32 = 1 << 20;

/// A restore point, under the names the game's files give it and its level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestorePoint {
    pub level: String,
    pub name: String,
}

/// The restore points of the game's level list, by identifier; empty when no
/// list was read.
#[derive(Clone, Debug, Default)]
pub struct Levels {
    points: HashMap<String, RestorePoint>,
}

impl Levels {
    /// Returns the restore points `list` names.
    ///
    /// A `/MAPNAME` line opens a level, and each line of its `/CHECKPOINT`
    /// section holds a restore point's name and identifier. The first level
    /// that lists an identifier keeps it.
    pub fn parse(list: &str) -> Levels {
        let mut points = HashMap::new();
        let mut level = "";
        let mut in_section = false;
        for line in list.lines() {
            let mut words = line.split_whitespace();
            let (Some(first), second) = (words.next(), words.next()) else {
                continue;
            };
            if first.starts_with('/') {
                if first == LIST_START {
                    level = second.unwrap_or_default();
                }
                in_section = first == "/CHECKPOINT";
            } else if let (true, Some(id)) = (in_section, second) {
                // The levels of the campaign come first; debug levels after
                // them list the same identifiers again.
                points
                    .entry(id.to_string())
                    .or_insert_with(|| RestorePoint {
                        level: level.into(),
                        name: first.into(),
                    });
            }
        }
        Levels { points }
    }

    /// Reads the level list out of `archive`.
    ///
    /// Returns an error when `archive` is not an archive of the game or holds
    /// no level list.
    pub fn read(archive: &mut (impl Read + Seek)) -> io::Result<Levels> {
        let mut header = [0; HEADER_LENGTH];
        archive.read_exact(&mut header)?;
        if !header.starts_with(ARCHIVE_MAGIC) {
            return Err(invalid("not an archive of the game"));
        }
        let entries = big_endian(&header[8..]);
        if entries > MAX_ENTRIES {
            return Err(invalid("the archive's index is too long"));
        }
        let mut index = vec![0; entries as usize * ENTRY_LENGTH];
        archive.read_exact(&mut index)?;
        let (entries, _) = index.as_chunks::<ENTRY_LENGTH>();
        let entry = entries
            .iter()
            .find(|entry| big_endian(&entry[8..]) == LIST_HASH)
            .ok_or_else(|| invalid("the archive holds no level list"))?;
        let (offset, length) = (big_endian(entry), big_endian(&entry[4..]));
        if length > MAX_LIST_LENGTH {
            return Err(invalid("the level list is too long"));
        }
        let mut list = vec![0; length as usize];
        archive.seek(SeekFrom::Start(offset.into()))?;
        archive.read_exact(&mut list)?;
        let list = String::from_utf8_lossy(&list);
        if !list.starts_with(LIST_START) {
            return Err(invalid("the archive's level list has another format"));
        }
        Ok(Levels::parse(&list))
    }

    /// Reads the level list of the installed game.
    ///
    /// Returns an error when the registry names no install folder or its
    /// archive cannot be read.
    pub fn installed() -> io::Result<Levels> {
        Levels::read(&mut File::open(install_folder()?.join(ARCHIVE))?)
    }

    /// Returns the restore point `id` names, `None` for an unlisted one.
    pub fn find(&self, id: &str) -> Option<&RestorePoint> {
        self.points.get(id)
    }
}

/// Returns the big-endian number `bytes` starts with.
fn big_endian(bytes: &[u8]) -> u32 {
    bytes[..4]
        .iter()
        .fold(0, |number, &byte| number << 8 | u32::from(byte))
}

/// Returns an error saying why a file's content is refused.
fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

/// Returns `text` as a NUL-terminated UTF-16 string.
fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Returns the folder the registry says the game is installed in.
fn install_folder() -> io::Result<PathBuf> {
    let key = wide(OsStr::new(INSTALL_KEY));
    let value = wide(OsStr::new(INSTALL_VALUE));
    let mut path = [0u16; PATH_LENGTH];
    let mut bytes = size_of_val(&path) as u32;
    // SAFETY: the key and value names are NUL-terminated and outlive the call,
    // and `bytes` holds the size of the buffer `path`.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            path.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let length = path.iter().position(|&unit| unit == 0).unwrap_or(0);
    Ok(OsString::from_wide(&path[..length]).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const LIST: &str = "/MAPNAME Ch00_sno_prolog\r\n\
        /UNIFORM U_1\r\n\
        /FOLDER ds_2\\\r\n\
        /CHECKPOINT\r\n\
        initial A_1\r\n\
        slide A_2 \r\n\
        /LEVELEND\r\n\
        \r\n\
        /MAPNAME x_level\r\n\
        /CHECKPOINT\r\n\
        debug_start A_1\r\n\
        only_here A_3\r\n\
        /LEVELEND\r\n";

    /// Returns the restore point `name` of `level`.
    fn point(level: &str, name: &str) -> RestorePoint {
        RestorePoint {
            level: level.into(),
            name: name.into(),
        }
    }

    /// Returns an archive whose index names `files` by hash.
    fn archive(files: &[(u32, &[u8])]) -> Cursor<Vec<u8>> {
        let mut bytes = b"BIGH".to_vec();
        bytes.extend(0u32.to_be_bytes());
        bytes.extend((files.len() as u32).to_be_bytes());
        bytes.extend(0u32.to_be_bytes());
        let mut offset = bytes.len() + files.len() * 12;
        for (hash, data) in files {
            for field in [offset as u32, data.len() as u32, *hash] {
                bytes.extend(field.to_be_bytes());
            }
            offset += data.len();
        }
        for (_, data) in files {
            bytes.extend(*data);
        }
        Cursor::new(bytes)
    }

    #[test]
    fn each_identifier_names_its_restore_point() {
        let levels = Levels::parse(LIST);
        assert_eq!(levels.find("A_2"), Some(&point("Ch00_sno_prolog", "slide")));
        assert_eq!(levels.find("A_3"), Some(&point("x_level", "only_here")));
        assert_eq!(levels.find("A_4"), None);
    }

    #[test]
    fn the_first_level_that_lists_an_identifier_keeps_it() {
        assert_eq!(
            Levels::parse(LIST).find("A_1"),
            Some(&point("Ch00_sno_prolog", "initial"))
        );
    }

    #[test]
    fn lines_outside_a_checkpoint_section_name_nothing() {
        let levels = Levels::parse(LIST);
        assert_eq!(levels.find("U_1"), None);
        assert_eq!(levels.find("ds_2\\"), None);
    }

    #[test]
    fn the_list_is_found_in_the_archive_by_its_hash() {
        let mut archive = archive(&[(1, b"other"), (LIST_HASH, LIST.as_bytes())]);
        let levels = Levels::read(&mut archive).unwrap();
        assert_eq!(levels.find("A_2"), Some(&point("Ch00_sno_prolog", "slide")));
    }

    #[test]
    fn a_file_that_is_no_archive_is_refused() {
        let mut file = Cursor::new(b"MZ\x90\x00 not an archive at all".to_vec());
        assert!(Levels::read(&mut file).is_err());
    }

    #[test]
    fn an_archive_without_the_list_is_refused() {
        assert!(Levels::read(&mut archive(&[(1, b"other")])).is_err());
    }

    #[test]
    fn an_entry_that_is_not_the_list_is_refused() {
        assert!(Levels::read(&mut archive(&[(LIST_HASH, b"other")])).is_err());
    }
}
