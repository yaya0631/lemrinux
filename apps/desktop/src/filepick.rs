//! Native "pick files / pick a folder" dialogs for the Files drawer's Upload
//! button (`filewin.rs`). They run on a background thread because the dialogs
//! are modal to the desktop.
//!
//! - `zenity` (GNOME, XFCE), else `kdialog` (KDE). When neither is
//!   installed the caller tells the user to install zenity or drag and drop.

use std::path::PathBuf;

#[derive(Debug)]
pub enum PickError {
    /// The user closed the dialog without choosing anything.
    Cancelled,
    /// No dialog program (`zenity` or `kdialog`) is installed.
    Unavailable,
    Failed(String),
}

/// Picker output shape: one path, values separated by a byte (zenity), or
/// one path per line (kdialog `--separate-output`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Split {
    Single,
    Byte(u8),
    Lines,
}

/// Splits picker output into raw path bytes, dropping empty entries.
fn split_paths(output: &[u8], mode: Split) -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = match mode {
        Split::Single => {
            let end = output
                .iter()
                .position(|&b| b == b'\n' || b == b'\r')
                .unwrap_or(output.len());
            vec![output[..end].to_vec()]
        }
        Split::Byte(sep) => output.split(|&b| b == sep).map(|s| s.to_vec()).collect(),
        Split::Lines => output
            .split(|&b| b == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line).to_vec())
            .collect(),
    };
    v.retain(|p| !p.is_empty());
    v
}

/// `folder`: pick one folder instead of one or more files.
pub fn pick(folder: bool) -> Result<Vec<PathBuf>, PickError> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::process::{Command, Stdio};

    const SEP: char = '\u{1f}';
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| OsString::from("."));
    let start = format!("--filename={}/", home.to_string_lossy());
    let attempts: Vec<(&str, Vec<OsString>, Split)> = if folder {
        vec![
            (
                "zenity",
                vec![
                    "--file-selection".into(),
                    "--directory".into(),
                    start.clone().into(),
                ],
                Split::Single,
            ),
            (
                "kdialog",
                vec!["--getexistingdirectory".into(), home.clone()],
                Split::Single,
            ),
        ]
    } else {
        vec![
            (
                "zenity",
                vec![
                    "--file-selection".into(),
                    "--multiple".into(),
                    format!("--separator={SEP}").into(),
                    start.clone().into(),
                ],
                Split::Byte(SEP as u8),
            ),
            (
                "kdialog",
                vec![
                    "--getopenfilename".into(),
                    home.clone(),
                    "--multiple".into(),
                    "--separate-output".into(),
                ],
                Split::Lines,
            ),
        ]
    };
    for (program, args, mode) in attempts {
        let out = match Command::new(program)
            .args(&args)
            .stdin(Stdio::null())
            .output()
        {
            Ok(o) => o,
            // Not installed: try the next dialog program.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(PickError::Failed(e.to_string())),
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            // Both programs exit with 1 (and no message) when cancelled.
            if out.status.code() == Some(1) || err.is_empty() {
                return Err(PickError::Cancelled);
            }
            return Err(PickError::Failed(err));
        }
        let paths: Vec<PathBuf> = split_paths(&out.stdout, mode)
            .into_iter()
            .map(|b| PathBuf::from(OsString::from_vec(b)))
            .collect();
        return if paths.is_empty() {
            Err(PickError::Cancelled)
        } else {
            Ok(paths)
        };
    }
    Err(PickError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_path_keeps_spaces_and_drops_the_newline() {
        assert_eq!(
            split_paths(b"/home/me/My Folder\r\n", Split::Single),
            [b"/home/me/My Folder".to_vec()]
        );
        assert_eq!(split_paths(b"/home/me/dl", Split::Single), [b"/home/me/dl".to_vec()]);
        assert!(split_paths(b"", Split::Single).is_empty());
        assert!(split_paths(b"\n", Split::Single).is_empty());
    }

    #[test]
    fn zenity_separator_keeps_newlines_in_names() {
        let out = split_paths(b"/x/a b\x1f/y/c\nd\x1f", Split::Byte(0x1f));
        assert_eq!(out, [b"/x/a b".to_vec(), b"/y/c\nd".to_vec()]);
        assert!(split_paths(b"\x1f", Split::Byte(0x1f)).is_empty());
    }

    #[test]
    fn kdialog_lines_handle_crlf_and_blank_lines() {
        let out = split_paths(b"/x/a\r\n\n/x/b b\n/x/c\n", Split::Lines);
        assert_eq!(
            out,
            [b"/x/a".to_vec(), b"/x/b b".to_vec(), b"/x/c".to_vec()]
        );
    }
}
