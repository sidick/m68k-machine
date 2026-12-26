//! `M68K.CFG`, which the boards read from the volume they are started from: one `key = value`
//! per line, and comments after `#`. What the keys mean is each board's own.

/// The settings, in their order. A line that is none is left out.
pub fn settings(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let (key, value) = line.split('#').next()?.split_once('=')?;
        Some((key.trim(), value.trim()))
    })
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
