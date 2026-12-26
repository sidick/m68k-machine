//! The Kickstart ROM on an AmigaOS CD, so that the CD's image is all a user has to supply.
//!
//! It is found by what it is, and never by a checksum of the CD or a list of versions: a file of
//! 512 KB in a directory `ROM` or `ROMS`, with "A1200" in its name, whose header is that of a
//! Kickstart. 3.2 has it as `ROM/kicka1200.rom`, 3.3 as `ROMs/A1200.48.43.rom`. The A1200's is the one
//! this machine runs with: it configures Zorro III boards.
//!
//! Only the names of ISO 9660 itself are read, which on these CDs are not shortened.

use crate::rom::{identify, RomKind};

pub const KICKSTART_SIZE: usize = 512 * 1024;
const BLOCK: usize = 2048;
/// More directories of that name than this are not looked at.
const DIRECTORIES: usize = 4;
/// A directory is not read further than this many blocks.
const DIRECTORY_BLOCKS: u32 = 256;
const NAME_MAX: usize = 64;

/// A Kickstart that [`find_kickstart`] found.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    /// Its version and revision.
    pub rev: (u16, u16),
    at: u64,
    name: [u8; NAME_MAX],
    name_len: usize,
}

impl Found {
    /// The name of its file on the CD, if it is plain text, and no more than its start if it is long.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}

/// Look for the A1200's Kickstart, the newest if there are more, and leave it in `rom`. `read`
/// fills a buffer from an offset into the image, or says that it cannot.
pub fn find_kickstart(
    mut read: impl FnMut(u64, &mut [u8]) -> bool,
    rom: &mut [u8; KICKSTART_SIZE],
) -> Result<Found, &'static str> {
    const CUT: &str = "the image cannot be read as far as that";
    let mut volume = [0; BLOCK];
    if !read(16 * BLOCK as u64, &mut volume) || &volume[1..6] != b"CD001" || volume[0] != 1 {
        return Err("it is no image of a CD (ISO 9660)");
    }
    let mut directories = [(0, 0); DIRECTORIES];
    let mut count = 0;
    let root = (long(&volume, 156 + 2), long(&volume, 156 + 10));
    let whole = each_entry(&mut read, root, |e| {
        let named = e.name.eq_ignore_ascii_case(b"ROM") || e.name.eq_ignore_ascii_case(b"ROMS");
        if e.is_directory && named && count < DIRECTORIES {
            directories[count] = (e.block, e.size);
            count += 1;
        }
    });
    if !whole {
        return Err(CUT);
    }

    // One pass for each step up in version, so that `rom` is the only buffer. In between it holds
    // others, so the best is read again if it was not the last.
    let mut best: Option<Found> = None;
    let mut last = 0;
    let mut cut = false;
    for &directory in &directories[..count] {
        // Reading a file while its directory is walked needs `read` twice, so by number.
        for number in 0.. {
            let mut file = None;
            let mut seen = 0;
            cut |= !each_entry(&mut read, directory, |e| {
                let named = e.name.windows(5).any(|w| w.eq_ignore_ascii_case(b"A1200"));
                if !e.is_directory && named && e.size as usize == KICKSTART_SIZE {
                    if seen == number {
                        let mut name = [0; NAME_MAX];
                        let name_len = e.name.len().min(NAME_MAX);
                        name[..name_len].copy_from_slice(&e.name[..name_len]);
                        file = Some((u64::from(e.block) * BLOCK as u64, name, name_len));
                    }
                    seen += 1;
                }
            });
            let Some((at, name, name_len)) = file else {
                break;
            };
            last = at;
            if !read(at, rom) {
                cut = true;
                continue;
            }
            // Halves of one, for a pair of chips, have the name and the size too, but no header.
            let Some(info) = identify(rom) else { continue };
            let good = info.kind == RomKind::Kickstart
                && info.bootable
                && info.supported.is_ok()
                && info.checksum_ok
                && !info.doubled;
            if good && best.is_none_or(|b| info.rev > b.rev) {
                best = Some(Found {
                    rev: info.rev,
                    at,
                    name,
                    name_len,
                });
            }
        }
    }
    match best {
        Some(found) if found.at == last || read(found.at, rom) => Ok(found),
        None if !cut => Err("it has no Kickstart for the A1200 in a directory ROM or ROMS"),
        _ => Err(CUT),
    }
}

struct Entry<'a> {
    name: &'a [u8],
    block: u32,
    size: u32,
    is_directory: bool,
}

/// Both-endian, of which this is the first half.
fn long(from: &[u8], at: usize) -> u32 {
    let b = |n: usize| from.get(at + n).copied().unwrap_or(0);
    u32::from_le_bytes([b(0), b(1), b(2), b(3)])
}

/// Call `f` for what is in a directory. `false` if not all of that could be read.
fn each_entry(
    read: &mut impl FnMut(u64, &mut [u8]) -> bool,
    (first, size): (u32, u32),
    mut f: impl FnMut(Entry),
) -> bool {
    let mut block = [0; BLOCK];
    for n in 0..size.div_ceil(BLOCK as u32).min(DIRECTORY_BLOCKS) {
        if !read((u64::from(first) + u64::from(n)) * BLOCK as u64, &mut block) {
            return false;
        }
        // No entry goes over the end of a block; one of no length ends it.
        let mut rest = &block[..];
        while let Some(&len @ 34..) = rest.first() {
            let Some((entry, after)) = rest.split_at_checked(len.into()) else {
                break;
            };
            rest = after;
            let Some(name) = entry.get(33..33 + usize::from(entry[32])) else {
                continue;
            };
            f(Entry {
                // Behind a semicolon is the file's version.
                name: name.split(|&c| c == b';').next().unwrap_or(name),
                block: long(entry, 2),
                size: long(entry, 10),
                is_directory: entry[25] & 2 != 0,
            });
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{vec, vec::Vec};

    fn kickstart(version: u16) -> Vec<u8> {
        let mut rom = vec![0; KICKSTART_SIZE];
        rom[..4].copy_from_slice(&0x1114_4EF9_u32.to_be_bytes());
        rom[4..8].copy_from_slice(&0x00F8_00D2_u32.to_be_bytes());
        rom[12..14].copy_from_slice(&version.to_be_bytes());
        rom[14..16].copy_from_slice(&7_u16.to_be_bytes());
        rom[0xD0..0xD2].copy_from_slice(&0x4E70_u16.to_be_bytes());
        rom[0x100..0x109].copy_from_slice(b"Kickstart");
        // The sum of all longwords with end-around carry is to be all ones.
        let sum = rom.chunks(4).fold(0_u32, |sum, c| {
            let (s, carry) = sum.overflowing_add(u32::from_be_bytes(c.try_into().unwrap()));
            s + u32::from(carry)
        });
        rom[KICKSTART_SIZE - 24..][..4].copy_from_slice(&(!sum).to_be_bytes());
        rom
    }

    /// A CD with one directory and these files in it.
    fn cd(directory: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        fn entry(name: &[u8], block: usize, size: usize, flags: u8) -> Vec<u8> {
            let mut e = vec![0; (33 + name.len()).next_multiple_of(2)];
            e[0] = e.len() as u8;
            e[2..6].copy_from_slice(&(block as u32).to_le_bytes());
            e[10..14].copy_from_slice(&(size as u32).to_le_bytes());
            e[25] = flags;
            e[32] = name.len() as u8;
            e[33..33 + name.len()].copy_from_slice(name);
            e
        }
        let mut image = vec![0; 20 * BLOCK];
        image[16 * BLOCK] = 1;
        image[16 * BLOCK + 1..][..5].copy_from_slice(b"CD001");
        let root = entry(&[0], 18, BLOCK, 2);
        image[16 * BLOCK + 156..][..root.len()].copy_from_slice(&root);
        let in_root = entry(directory.as_bytes(), 19, BLOCK, 2);
        image[18 * BLOCK..][..root.len()].copy_from_slice(&root);
        image[18 * BLOCK + root.len()..][..in_root.len()].copy_from_slice(&in_root);
        let mut at = 19 * BLOCK;
        for (name, data) in files {
            let e = entry(name.as_bytes(), image.len() / BLOCK, data.len(), 0);
            image[at..][..e.len()].copy_from_slice(&e);
            at += e.len();
            image.extend_from_slice(data);
            image.resize(image.len().next_multiple_of(BLOCK), 0);
        }
        image
    }

    fn find(image: &[u8]) -> Result<(Found, Vec<u8>), &'static str> {
        let mut rom = vec![0; KICKSTART_SIZE];
        let read = |at: u64, buf: &mut [u8]| {
            let from = image.get(at as usize..).and_then(|i| i.get(..buf.len()));
            from.map(|from| buf.copy_from_slice(from)).is_some()
        };
        find_kickstart(read, (&mut rom[..]).try_into().unwrap()).map(|f| (f, rom))
    }

    #[test]
    fn the_newest_kickstart_for_the_a1200_is_found_by_name_and_header() {
        let (old, new, half) = (kickstart(47), kickstart(48), vec![0x11; KICKSTART_SIZE]);
        let image = cd(
            "ROMs",
            &[
                ("kicka1200-hi.bin;1", &half),
                ("kicka4000.rom;1", &kickstart(50)),
                ("KickA1200.rom;1", &new),
                ("a1200.old.rom;1", &old),
                ("a1200.txt;1", b"no ROM"),
            ],
        );
        let (found, rom) = find(&image).unwrap();
        assert_eq!((found.rev, found.name()), ((48, 7), "KickA1200.rom"));
        assert!(rom == new, "the older one, read last, was left there");
    }

    #[test]
    fn a_cd_without_one_says_so() {
        let rom = kickstart(47);
        let none = Err("it has no Kickstart for the A1200 in a directory ROM or ROMS");
        let answer = |image: &[u8]| find(image).map(|_| ());
        assert_eq!(answer(&cd("ROM", &[("kicka4000.rom", &rom)])), none);
        assert_eq!(answer(&cd("Tools", &[("kicka1200.rom", &rom)])), none);
        assert!(answer(&[0; 17 * BLOCK]).is_err());
        let mut broken = rom.clone();
        broken[0x4000] ^= 1;
        assert_eq!(answer(&cd("ROM", &[("kicka1200.rom", &broken)])), none);
    }

    #[test]
    fn an_image_that_is_cut_off_or_nonsense_is_refused() {
        let image = cd("ROM", &[("kicka1200.rom", &kickstart(47))]);
        assert!(find(&image).is_ok());
        for len in [0, 100, 17 * BLOCK, 18 * BLOCK, 19 * BLOCK, image.len() - 1] {
            assert!(find(&image[..len]).is_err(), "{len}");
        }
        // Every byte of the descriptor's root entry and of the directories, at its worst.
        for at in (16 * BLOCK + 156..16 * BLOCK + 190)
            .chain(18 * BLOCK..18 * BLOCK + 80)
            .chain(19 * BLOCK..19 * BLOCK + 50)
        {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut bad = image.clone();
                bad[at] = value;
                let _ = find(&bad);
            }
        }
    }
}
