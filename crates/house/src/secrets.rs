//! Files that hold one secret each. Only their owner may read them, and no error quotes them.

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use zeroize::Zeroizing;

/// More than this isn't a secret that anybody made.
const MAX: u64 = 512;

/// Reads a secret that is one word.
///
/// # Errors
/// When it isn't there, others may read it, or there is anything else in it.
pub(crate) fn read_word(file: &Path) -> Result<String, String> {
    read(file, word)
}

/// The same, from a file that is open.
pub(crate) fn read_from(open: fs::File) -> Result<String, String> {
    parse_file(open, word)
}

fn word(text: &str) -> Option<String> {
    text.bytes()
        .all(|it| it.is_ascii_graphic())
        .then(|| text.to_owned())
}

/// The keys of a TV have spaces in them. Let the reader check the whole line.
pub(crate) fn read<T>(file: &Path, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, String> {
    parse_file(
        fs::File::open(file).map_err(|error| error.to_string())?,
        parse,
    )
}

fn parse_file<T>(open: fs::File, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, String> {
    let about = open.metadata().map_err(|error| error.to_string())?;
    if about.permissions().mode() & 0o077 != 0 {
        return Err("other users may read it: chmod 600".into());
    }
    // As long as it gets, so that no half of it is left behind when it grows.
    let mut text = Zeroizing::new(String::with_capacity(2 * 512));
    let read = open.take(MAX + 1).read_to_string(&mut text);
    let secret = text.trim();
    let fits = u64::try_from(text.len()).is_ok_and(|length| length <= MAX);
    if read.is_ok()
        && fits
        && !secret.is_empty()
        && let Some(value) = parse(secret)
    {
        return Ok(value);
    }
    Err("it should hold the secret and nothing else".into())
}
