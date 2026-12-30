//! Files that hold one secret each. Only their owner may read them, and no error quotes them.

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

/// More than this isn't a secret that anybody made.
const MAX: u64 = 512;

/// Reads the secret, without the spaces and the line end around it.
///
/// # Errors
/// When it isn't there, others may read it, or there is anything else in it.
pub(crate) fn read(file: &Path) -> Result<String, String> {
    read_from(fs::File::open(file).map_err(|error| error.to_string())?)
}

/// The same, from a file that is open.
pub(crate) fn read_from(open: fs::File) -> Result<String, String> {
    let about = open.metadata().map_err(|error| error.to_string())?;
    if about.permissions().mode() & 0o077 != 0 {
        return Err("other users may read it: chmod 600".into());
    }
    let mut text = String::new();
    let read = open.take(MAX + 1).read_to_string(&mut text);
    let secret = text.trim();
    let fits = u64::try_from(text.len()).is_ok_and(|length| length <= MAX);
    if read.is_err()
        || !fits
        || secret.is_empty()
        || !secret.bytes().all(|it| it.is_ascii_graphic())
    {
        return Err("it should hold the secret and nothing else".into());
    }
    Ok(secret.to_owned())
}
