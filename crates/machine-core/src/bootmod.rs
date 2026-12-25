//! The store of 68k drivers on the pcibridge board, which its ROM starts before DOS
//! (`docs/boot-modules.md`).
//!
//! The host only shows the files as they are. Loading them is the guest's work
//! (`m68k/boot-modules`).

/// Where the store is in the board's window, and the room for it.
pub const BASE: u32 = 0x10_0000;
/// See [`BASE`].
pub const BYTES: u32 = 0x30_0000;
/// As many files as the guest looks at.
pub const MAX: usize = 16;

const _: () = assert!(BASE + BYTES <= crate::pcibridge::PORT_WINDOW_OFFSET);
const _: () = assert!(
    BASE as usize >= crate::pcibridge::ROM_BASE as usize + crate::pcibridge::DIAG_ROM.len()
);

const MAGIC: &[u8; 4] = b"BMOD";
/// With the 0 at the end.
const NAME: usize = 32;
const ENTRY: usize = 8 + NAME;

/// How much memory [`build`] needs for these files (name and contents). `None` if they
/// are too many or too big.
pub fn size(files: &[(&str, &[u8])]) -> Option<usize> {
    let mut size = 8 + ENTRY * files.len();
    for (_, data) in files {
        size = size.checked_add(data.len())?.checked_next_multiple_of(4)?;
    }
    (files.len() <= MAX && size <= BYTES as usize).then_some(size)
}

/// Write the store into `out`, of [`size`] bytes at least. Returns the part written.
pub fn build<'a>(files: &[(&str, &[u8])], out: &'a mut [u8]) -> Option<&'a [u8]> {
    let size = size(files)?;
    let out = out.get_mut(..size)?;
    out.fill(0);
    out[..4].copy_from_slice(MAGIC);
    out[4..8].copy_from_slice(&(files.len() as u32).to_be_bytes());
    let mut at = 8 + ENTRY * files.len();
    for ((name, data), entry) in files.iter().zip(0..) {
        let e = 8 + ENTRY * entry;
        out[e..e + 4].copy_from_slice(&(at as u32).to_be_bytes());
        out[e + 4..e + 8].copy_from_slice(&(data.len() as u32).to_be_bytes());
        for (to, from) in out[e + 8..e + ENTRY - 1].iter_mut().zip(name.bytes()) {
            *to = from;
        }
        out[at..at + data.len()].copy_from_slice(data);
        at = (at + data.len()).next_multiple_of(4);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_has_the_files_where_its_table_says() {
        let long = "a-name-that-is-longer-than-there-is-room-for";
        let files: [(&str, &[u8]); 2] = [("sata.device", &[1, 2, 3, 4, 5]), (long, &[6; 4])];
        let mut memory = [0xAA; 256];
        let store = build(&files, &mut memory).unwrap();
        assert_eq!(store.len(), size(&files).unwrap());
        assert_eq!(store[..8], *b"BMOD\0\0\0\x02");
        let long_at =
            |at: usize| u32::from_be_bytes(store[at..at + 4].try_into().unwrap()) as usize;
        for (i, (name, data)) in files.iter().enumerate() {
            let e = 8 + ENTRY * i;
            let at = long_at(e);
            assert_eq!(at % 4, 0);
            assert_eq!(&&store[at..at + long_at(e + 4)], data);
            let shown = name.len().min(NAME - 1);
            assert_eq!(store[e + 8..e + 8 + shown], name.as_bytes()[..shown]);
            assert_eq!(store[e + 8 + shown], 0);
        }
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let empty: (&str, &[u8]) = ("x", &[]);
        assert!(size(&[empty; MAX]).is_some());
        assert_eq!(size(&[empty; MAX + 1]), None);
        assert_eq!(build(&[empty], &mut [0; 8]), None);
    }

    /// The guest's half has the numbers in a C header.
    #[test]
    fn the_guest_has_the_same_numbers() {
        let c = include_str!("../../../m68k/boot-modules/boot_modules.h");
        let value = |name: &str| {
            let line = c
                .lines()
                .find(|l| l.split_whitespace().nth(1) == Some(name));
            let v = line.unwrap().split_whitespace().nth(2).unwrap();
            let v = v.trim_end_matches("UL");
            match v.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).unwrap(),
                None => v.parse().unwrap(),
            }
        };
        assert_eq!(value("BOOTMOD_STORE"), BASE);
        assert_eq!(value("BOOTMOD_STORE_BYTES"), BYTES);
        assert_eq!(value("BOOTMOD_MAGIC"), u32::from_be_bytes(*MAGIC));
        assert_eq!(value("BOOTMOD_MAX"), MAX as u32);
        assert_eq!(value("BOOTMOD_NAME"), NAME as u32);
    }
}
