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
/// Nobody knows what such a file asks for, so the board then keeps the internal disks from the guest.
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

/// `internal_disks`: whether the guest has the controllers of the disks inside the computer. The setting
/// protects them, so a value that is neither yes nor no is a no. The board says so: the second is
/// whether it was understood.
pub fn internal_disks(value: &str) -> (bool, bool) {
    let flag = flag(value);
    (flag.unwrap_or(false), flag.is_some())
}

/// `iso`: the name of the CD's image, or `None` for `no`. Without the setting it is [`ISO`], which
/// need not be there.
pub fn iso(value: &str) -> Option<&str> {
    match flag(value) {
        Some(yes) => yes.then_some(ISO),
        None => Some(value),
    }
}

/// The image of a CD that a board shows the guest, if it is beside `M68K.CFG`.
pub const ISO: &str = "AMIGA.ISO";

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_value_that_is_not_understood_protects_the_internal_disks() {
        assert_eq!(internal_disks("yes"), (true, true));
        assert_eq!(internal_disks("No"), (false, true));
        for other in ["", "none", "hots", "read-only"] {
            assert_eq!(internal_disks(other), (false, false), "{other:?}");
        }
    }
}
