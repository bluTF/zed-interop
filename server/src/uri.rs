//! Conversion between `file://` URIs and paths.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use lsp_types::Uri;

pub(crate) fn from_path(path: &Path) -> Option<Uri> {
    encode(path.to_str()?, cfg!(windows))
}

fn drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..])
}

fn encode(path: &str, windows: bool) -> Option<Uri> {
    let normalized;
    let path = if windows {
        normalized = path.replace('\\', "/");
        normalized.as_str()
    } else {
        path
    };
    let mut uri = String::with_capacity(path.len() + 8);
    uri.push_str("file://");
    let path = if windows && drive_path(path) {
        uri.push('/');
        uri.push_str(&path[..2]);
        &path[2..]
    } else if windows {
        // A UNC host is the authority in file://host/share/path.
        path.strip_prefix("//").unwrap_or(path)
    } else {
        path
    };
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").expect("writing to a String cannot fail");
        }
    }
    Uri::from_str(&uri).ok()
}

pub(crate) fn to_path(uri: &Uri) -> Option<PathBuf> {
    decode(uri, cfg!(windows)).map(PathBuf::from)
}

fn decode(uri: &Uri, windows: bool) -> Option<String> {
    let encoded = uri.as_str().strip_prefix("file://")?;
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(byte) = encoded
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let mut path = String::from_utf8(decoded).ok()?;
    if windows {
        if path.strip_prefix('/').is_some_and(drive_path) {
            path.remove(0);
        } else if !path.starts_with('/') {
            path.insert_str(0, "//");
        }
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_drive_paths_and_network_shares() {
        for (path, expected, decoded) in [
            (
                r"C:\my project\ä#1.kt",
                "file:///C:/my%20project/%C3%A4%231.kt",
                "C:/my project/ä#1.kt",
            ),
            (
                r"\\host\share\a b.cs",
                "file://host/share/a%20b.cs",
                "//host/share/a b.cs",
            ),
        ] {
            let uri = encode(path, true).unwrap();
            assert_eq!(uri.as_str(), expected);
            assert_eq!(decode(&uri, true).unwrap(), decoded);
        }
        let uri = Uri::from_str("file:///c%3A/project/a.rs").unwrap();
        assert_eq!(decode(&uri, true).unwrap(), "c:/project/a.rs");
    }

    #[test]
    fn round_trips_paths_with_special_characters() {
        let path = Path::new("/home/user/my project/ä#1.kt");
        let uri = from_path(path).unwrap();
        assert_eq!(uri.as_str(), "file:///home/user/my%20project/%C3%A4%231.kt");
        assert_eq!(to_path(&uri).unwrap(), path);
    }
}
