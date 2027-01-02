//! `M68K.CFG`, which the boards read from the volume they are started from: one `key = value`
//! per line, and comments after `#`. What the keys mean is each board's own.

/// The settings, in their order. A line that is none is left out. Of one in another character set
/// than UTF-8 only the comment may have such characters: without that it is [`NO_TEXT`].
pub fn settings(file: &[u8]) -> impl Iterator<Item = (&str, &str)> {
    file.split(|b| matches!(b, b'\r' | b'\n'))
        .filter_map(|line| {
            let Ok(line) = core::str::from_utf8(line.split(|&b| b == b'#').next()?) else {
                return Some((NO_TEXT, ""));
            };
            let (key, value) = line.split_once('=')?;
            Some((key.trim(), value.trim()))
        })
}

/// A key that no board has, so it is named as any other that is unknown.
pub const NO_TEXT: &str = "(a line that is not UTF-8 text)";

/// Whether a file can be read by [`settings`]. One in UTF-16 cannot: it has a 0 beside each letter.
pub fn is_text(file: &[u8]) -> bool {
    !file.contains(&0)
}

/// A value that is yes or no, in any case.
pub fn flag(value: &str) -> Option<bool> {
    let is = |words: [&str; 4]| words.iter().any(|w| value.eq_ignore_ascii_case(w));
    match () {
        _ if is(["yes", "true", "1", "on"]) => Some(true),
        _ if is(["no", "false", "0", "off"]) => Some(false),
        _ => None,
    }
}

/// `internal_disks`: whether the guest has the controllers of the disks inside the computer, by the
/// last line that says so. The setting protects them, so a slip in writing it must not undo it: a
/// line whose letters start as its name does, also without the last, is a no, unless it is a
/// setting of that name with a [`flag`] that is a yes. A file that is no text is a no too.
pub fn internal_disks(file: &[u8]) -> bool {
    const NAME: &[u8] = b"internaldisk";
    let mut guests = is_text(file);
    for line in file.split(|b| matches!(b, b'\r' | b'\n')) {
        let mut letters = (line.split(|&b| b == b'#').next().unwrap_or(line).iter())
            .filter(|b| b.is_ascii_alphabetic())
            .map(u8::to_ascii_lowercase);
        if NAME.iter().all(|&b| letters.next() == Some(b)) {
            guests = settings(line)
                .any(|(key, value)| key == "internal_disks" && flag(value) == Some(true));
        }
    }
    guests
}

/// `iso`: the name of the CD's image, or `None` for `no`. Without the setting it is [`ISO`], which
/// need not be there.
pub fn iso(value: &str) -> Option<&str> {
    match flag(value) {
        Some(yes) => yes.then_some(ISO),
        None => Some(value),
    }
}

/// `jit`: whether the guest's hot code becomes native code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jit {
    Off,
    On,
    /// The same, and each block is first tried out against the interpreter.
    Check,
}

/// On, with the CPU core that has it.
impl Default for Jit {
    fn default() -> Jit {
        if cfg!(feature = "m68k-rs") {
            Jit::Off
        } else {
            Jit::On
        }
    }
}

impl Jit {
    /// `None` for a word that is none of its. `auto` is as without the line.
    pub fn from_word(value: &str) -> Option<Jit> {
        match flag(value) {
            Some(true) => Some(Jit::On),
            Some(false) => Some(Jit::Off),
            None if value.eq_ignore_ascii_case("check") => Some(Jit::Check),
            None if value.eq_ignore_ascii_case("auto") => Some(Jit::default()),
            None => None,
        }
    }
}

/// `ppc = yes`: a PowerPC beside the 68k, with the two halves of Emu68's `powerpc.library`, which `scripts/fetch-powerpc-library.sh`
/// gets: the PowerPC's ROM, and the 68k's, which is started like a driver. Both are beside `M68K.CFG`.
pub const PPC_ROM: &str = "PPC.ROM";
pub const PPC_LIBRARY: &str = "POWERPC.LIBRARY";
/// Only this project's own core asks the machine for the doorbells.
pub const PPC_POSSIBLE: bool = !cfg!(feature = "m68k-rs");

/// The image of a CD that a board shows the guest, if it is beside `M68K.CFG`.
pub const ISO: &str = "AMIGA.ISO";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_code_is_the_default_of_the_core_that_has_it() {
        let has_it = !cfg!(feature = "m68k-rs");
        assert_eq!(Jit::default() == Jit::On, has_it);
    }

    #[test]
    fn a_character_of_another_set_costs_no_other_line() {
        let file = b"# caf\xE9\r\nusb = guest # \xFC\rmodule = \xE9.rom\ninternal_disks = no\n";
        let all: [_; 3] = {
            let mut found = settings(file);
            core::array::from_fn(|_| found.next().unwrap())
        };
        assert_eq!(
            all,
            [("usb", "guest"), (NO_TEXT, ""), ("internal_disks", "no")]
        );
        assert!(is_text(file) && !is_text(b"\xFF\xFEu\0s\0b\0"));
    }

    #[test]
    fn a_slip_does_not_open_the_internal_disks() {
        for no in [
            &b"internal_disks = no"[..],
            b"internal_disks = none",
            b"internal_disks =",
            b"internal_disks",
            b"internal_disks: no",
            b"internal_disk = no",
            b"internal_disks = -1",
            b"internal_disks = \"yes\"",
            b"internal disks = yes",
            b"Internal-Disks = No",
            b"\xEF\xBB\xBFinternal_disks = no",
            b"internal_disks\xA0= no",
            b"usb = guest\r  internal_disks = yes\rinternal_disks = no # yes",
            b"\xFF\xFEi\0n\0t\0e\0r\0n\0a\0l\0_\0d\0i\0s\0k\0s\0=\0n\0o\0",
            b"\xFF\xFEu\0s\0b\0",
        ] {
            assert!(!internal_disks(no), "{:?}", no.escape_ascii());
        }
        for yes in [
            &b""[..],
            b"#internal_disks = no",
            b"disk = guest\ninternal_disks = Yes\r\n",
            b"internal_disks = no\ninternal_disks = on",
        ] {
            assert!(internal_disks(yes), "{:?}", yes.escape_ascii());
        }
    }
}
