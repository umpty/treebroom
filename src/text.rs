//! Names, sizes and numbers as text that cannot deceive.

use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// A path or name as one word of a shell. Whatever a terminal would act on or
/// not show is written as an escape, which bash, zsh and ksh turn back into
/// the same bytes.
pub(crate) fn quote(name: impl AsRef<OsStr>) -> String {
    quote_bytes(name.as_ref().as_bytes())
}

pub(crate) fn quote_bytes(bytes: &[u8]) -> String {
    let plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"/._-+,@%=:".contains(byte);
    if !bytes.is_empty() && bytes.iter().all(plain) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) if text.chars().all(is_visible) => {
            let bare = |letter: char| {
                letter.is_alphanumeric() || (letter.is_ascii() && plain(&(letter as u8)))
            };
            if !text.is_empty() && text.chars().all(bare) {
                return text.to_owned();
            }
            format!("'{}'", text.replace('\'', r"'\''"))
        }
        _ => escape(bytes),
    }
}

fn escape(bytes: &[u8]) -> String {
    let mut quoted = String::from("$'");
    for chunk in bytes.utf8_chunks() {
        for letter in chunk.valid().chars() {
            match letter {
                '\n' => quoted.push_str(r"\n"),
                '\t' => quoted.push_str(r"\t"),
                '\\' | '\'' => {
                    quoted.push('\\');
                    quoted.push(letter);
                }
                letter if is_visible(letter) => quoted.push(letter),
                letter => {
                    let mut buffer = [0; 4];
                    octal(&mut quoted, letter.encode_utf8(&mut buffer).as_bytes());
                }
            }
        }
        octal(&mut quoted, chunk.invalid());
    }
    quoted.push('\'');
    quoted
}

fn octal(quoted: &mut String, bytes: &[u8]) {
    for byte in bytes {
        _ = write!(quoted, "\\{byte:03o}");
    }
}

/// Whether a letter shows as itself: no control, no direction mark, no letter
/// without a width, no space that is not the plain one.
fn is_visible(letter: char) -> bool {
    letter == ' '
        || !(letter.is_control()
            || letter.is_whitespace()
            || matches!(letter,
                '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e000}'..='\u{f8ff}'
                | '\u{e0000}'..='\u{10ffff}'))
}

/// A message of another program on one line, without anything a terminal acts on.
pub(crate) fn one_line(text: &str) -> String {
    let mut line = String::new();
    for letter in text.chars() {
        match letter {
            '\n' | '\t' => line.push(' '),
            letter if is_visible(letter) => line.push(letter),
            letter => _ = write!(line, "{}", letter.escape_unicode()),
        }
    }
    line
}

/// A path as short as it can be written from the current directory.
pub(crate) fn short(path: &Path, here: &Path) -> String {
    match path.strip_prefix(here) {
        Ok(rest) if rest.as_os_str().is_empty() => ".".to_owned(),
        Ok(rest) if rest.as_os_str().as_bytes().starts_with(b"-") => {
            quote(Path::new(".").join(rest))
        }
        Ok(rest) => quote(rest),
        Err(_) => quote(nearby(path, here).unwrap_or_else(|| path.to_owned())),
    }
}

/// The way to a path that lies next to the current directory or one above it.
fn nearby(path: &Path, here: &Path) -> Option<PathBuf> {
    const HIGHEST: usize = 2;
    let shared = here.ancestors().skip(1).take(HIGHEST).enumerate();
    let (steps, rest) = shared
        .filter(|(_, above)| above.components().count() > 2)
        .find_map(|(steps, above)| Some((steps + 1, path.strip_prefix(above).ok()?)))?;
    let mut way: PathBuf = std::iter::repeat_n("..", steps).collect();
    way.push(rest);
    Some(way)
}

pub(crate) fn count(number: u64, thing: &str) -> String {
    if number == 1 {
        return format!("1 {thing}");
    }
    let plural = if thing.ends_with("ch") { "es" } else { "s" };
    if let Some(stem) = thing.strip_suffix("py") {
        return format!("{number} {stem}pies");
    }
    if let Some(stem) = thing.strip_suffix("ry") {
        return format!("{number} {stem}ries");
    }
    format!("{number} {thing}{plural}")
}

pub(crate) fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut tenths = u128::from(bytes) * 10;
    let mut unit = "";
    for next in UNITS {
        if tenths < 10235 {
            break;
        }
        tenths = (tenths + 512) / 1024;
        unit = next;
    }
    if tenths < 100 {
        format!("{}.{} {unit}", tenths / 10, tenths % 10)
    } else {
        format!("{} {unit}", (tenths + 5) / 10)
    }
}

/// An age in the largest unit that fits.
pub(crate) fn age(seconds: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(86_400, "day"), (3_600, "hour"), (60, "minute")];
    for (length, name) in UNITS {
        if seconds >= length {
            return count(seconds / length, name);
        }
    }
    "less than a minute".to_owned()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn a_plain_name_stays_as_it_is() {
        assert_eq!(quote("feature/login-2.0"), "feature/login-2.0");
        assert_eq!(quote("na\u{ef}ve"), "na\u{ef}ve");
    }

    #[test]
    fn what_a_shell_reads_is_the_name() {
        let names: [&[u8]; 10] = [
            b"two words",
            b"it's",
            b"",
            b"$(touch x)`y`",
            b"line\nbreak",
            b"\x1b[31mred",
            b"a\\b\n'c'",
            b"\xff\xfe0",
            "right\u{202e}left".as_bytes(),
            "zero\u{200b}7".as_bytes(),
        ];
        for name in names {
            let quoted = quote_bytes(name);
            assert!(quoted.chars().all(is_visible), "{quoted:?}");
            let output = Command::new("bash")
                .args(["-c", &format!("printf %s {quoted}")])
                .output()
                .unwrap();
            assert_eq!(output.stdout, name, "{quoted}");
        }
    }

    #[test]
    fn a_name_like_an_option_gets_a_directory() {
        assert_eq!(short(Path::new("/a/-rf"), Path::new("/a")), "./-rf");
        assert_eq!(short(Path::new("/a/b"), Path::new("/a")), "b");
        assert_eq!(short(Path::new("/a"), Path::new("/a")), ".");
        assert_eq!(short(Path::new("/c d"), Path::new("/a")), "'/c d'");
        let here = Path::new("/home/a/code/shop");
        assert_eq!(short(Path::new("/home/a/code/cart/x"), here), "../cart/x");
        assert_eq!(short(Path::new("/home/a/mail"), here), "../../mail");
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(count(1, "branch"), "1 branch");
        assert_eq!(count(2, "branch"), "2 branches");
        assert_eq!(count(0, "copy"), "0 copies");
        assert_eq!(count(3, "repository"), "3 repositories");
        for (bytes, text) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (10 * 1024 * 1024, "10 MiB"),
            (1024 * 1024 - 1, "1.0 MiB"),
            (5_368_709_120, "5.0 GiB"),
        ] {
            assert_eq!(size(bytes), text);
        }
        assert_eq!(size(u64::MAX), "16777216 TiB");
        assert_eq!(age(59), "less than a minute");
        assert_eq!(age(3600), "1 hour");
        assert_eq!(age(86_400 * 40), "40 days");
    }

    #[test]
    fn a_message_stays_on_its_line() {
        assert_eq!(one_line("a\nb\x1b[2J"), "a b\\u{1b}[2J");
    }
}
