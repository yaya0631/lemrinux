//! Copy text from the device's screen on Linux: a BGRA picture goes to
//! Tesseract through a temporary 24-bit BMP, and the text comes back on
//! stdout. Captures of a scrolled page are stitched: the
//! longest run of lines that ends the stored text and starts the new capture
//! is kept once. Alt+R clears the stitch.
//!
//! Tesseract is packaged on Mint (`tesseract-ocr`, `tesseract-ocr-eng`); the
//! build script and CI install it. Without it the shortcut says so instead of
//! failing silently.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// A 24-bit, bottom-up, uncompressed BMP of a BGRA (top row first) picture.
/// BMP rows are padded to a multiple of four bytes; the alpha byte is not
/// stored.
fn bmp(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("empty picture".into());
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or("picture too large")?;
    if bgra.len() != pixels * 4 {
        return Err(format!(
            "picture is {} bytes, expected {}",
            bgra.len(),
            pixels * 4
        ));
    }
    let stride = (width as usize * 3 + 3) & !3;
    let image = stride
        .checked_mul(height as usize)
        .ok_or("picture too large")?;
    let size = 54usize.checked_add(image).ok_or("picture too large")?;
    let mut out = Vec::with_capacity(size);
    // BITMAPFILEHEADER
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(image as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    // Rows bottom first; BGR inside the row, padding zeroed.
    for y in (0..height as usize).rev() {
        let row = y * width as usize * 4;
        for x in 0..width as usize {
            let i = row + x * 4;
            out.extend_from_slice(&[bgra[i], bgra[i + 1], bgra[i + 2]]);
        }
        out.resize(out.len() + stride - width as usize * 3, 0);
    }
    Ok(out)
}

/// Tesseract's stdout: one line per recognized line. It ends pages with a
/// form feed and uses CRLF on some builds, so split on all three and drop
/// empty lines.
fn parse(stdout: &str) -> Vec<String> {
    stdout
        .split(['\n', '\r', '\x0c'])
        .map(str::trim_end)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .collect()
}

fn temp_path() -> PathBuf {
    let id = TEMP_ID.fetch_add(1, Relaxed);
    std::env::temp_dir().join(format!("lemrinux-ocr-{}-{id}.bmp", std::process::id()))
}

fn recognize(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<String>, String> {
    let path = temp_path();
    let data = bmp(width, height, bgra)?;
    std::fs::write(&path, data).map_err(|e| format!("{}: {e}", path.display()))?;
    let result = Command::new("tesseract")
        .arg(&path)
        .arg("stdout")
        .output()
        .map_err(|e| format!("tesseract: {e}"));
    let _ = std::fs::remove_file(&path);
    let out = result?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim();
        return Err(if msg.is_empty() {
            format!("tesseract exited with {}", out.status)
        } else {
            format!("tesseract: {msg}")
        });
    }
    Ok(parse(&String::from_utf8_lossy(&out.stdout)))
}

fn norm(line: &str) -> String {
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Appends `new` to `old`, skipping lines already at the end of `old`. Returns how many
/// lines were added.
fn merge(old: &mut Vec<String>, new: Vec<String>) -> usize {
    let a: Vec<String> = old.iter().map(|x| norm(x)).collect();
    let b: Vec<String> = new.iter().map(|x| norm(x)).collect();
    let best = (1..=a.len().min(b.len()))
        .rev()
        .find(|&k| a[a.len() - k..] == b[..k])
        .unwrap_or(0);
    if !old.is_empty() && best == 0 && !b.is_empty() && b.iter().all(|x| a.contains(x)) {
        return 0; // same screen again
    }
    let added = new.len() - best;
    old.extend(new.into_iter().skip(best));
    added
}

/// Reads a capture: (stitched text, lines added, lines in total).
pub fn add_capture(width: u32, height: u32, bgra: &[u8]) -> Result<(String, usize, usize), String> {
    let lines = recognize(width, height, bgra)?;
    let read = lines.len();
    let mut all = LINES.lock().unwrap();
    let added = merge(&mut all, lines);
    log::info!(
        "ocr: {read} lines read, {added} new, {} stitched",
        all.len()
    );
    Ok((all.join("\n"), added, all.len()))
}

pub fn clear() {
    LINES.lock().unwrap().clear();
}

/// The BMP bytes for a test picture: kept here so the layout tests do not
/// depend on Tesseract.
#[cfg(test)]
fn test_bmp(width: u32, height: u32, bgra: &[u8]) -> Vec<u8> {
    bmp(width, height, bgra).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    /// A tiny picture with a different colour in every pixel.
    fn picture(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                out.extend_from_slice(&[200, (y * 10) as u8, (x * 10) as u8, 255]);
            }
        }
        out
    }

    #[test]
    fn bmp_header_and_row_layout() {
        let (w, h) = (3u32, 2u32);
        let data = test_bmp(w, h, &picture(w, h));
        assert_eq!(&data[..2], b"BM");
        assert_eq!(u32::from_le_bytes(data[2..6].try_into().unwrap()) as usize, data.len());
        assert_eq!(u32::from_le_bytes(data[10..14].try_into().unwrap()), 54);
        assert_eq!(u32::from_le_bytes(data[14..18].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(data[18..22].try_into().unwrap()), 3);
        assert_eq!(i32::from_le_bytes(data[22..26].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(data[28..30].try_into().unwrap()), 24);
        // 3 px * 3 bytes = 9, padded to 12; two rows.
        assert_eq!(u32::from_le_bytes(data[34..38].try_into().unwrap()), 24);
        assert_eq!(data.len(), 54 + 24);
    }

    #[test]
    fn bmp_is_bottom_up_bgr_with_padding() {
        let (w, h) = (3u32, 2u32);
        let data = test_bmp(w, h, &picture(w, h));
        // Bottom row first: y=1, x=0..2; B,G,R = 200,10,0.
        assert_eq!(&data[54..57], &[200, 10, 0]);
        assert_eq!(&data[57..60], &[200, 10, 10]);
        assert_eq!(&data[60..63], &[200, 10, 20]);
        assert_eq!(&data[63..66], &[0, 0, 0], "row padding");
        // Then the top row: y=0.
        assert_eq!(&data[66..69], &[200, 0, 0]);
    }

    #[test]
    fn bmp_rejects_a_short_picture() {
        assert!(bmp(2, 2, &[0; 15]).is_err());
        assert!(bmp(0, 2, &[]).is_err());
    }

    #[test]
    fn tesseract_output_is_split_into_trimmed_lines() {
        assert_eq!(
            parse("first line\r\nsecond line  \n\nthird\x0c"),
            v(&["first line", "second line", "third"])
        );
        assert_eq!(parse("  \n\x0c"), Vec::<String>::new());
    }

    #[test]
    fn stitches_scrolled_captures() {
        let mut all = Vec::new();
        assert_eq!(merge(&mut all, v(&["a", "b", "c"])), 3);
        assert_eq!(merge(&mut all, v(&["B", "c ", "d"])), 1);
        assert_eq!(all, v(&["a", "b", "c", "d"]));
        assert_eq!(merge(&mut all, v(&["a", "b"])), 0, "same screen again");
        assert_eq!(merge(&mut all, v(&["x"])), 1);
    }

    /// Needs Tesseract on the machine (`tesseract-ocr`). A blank picture
    /// must read no lines; skipped when Tesseract is not installed.
    #[test]
    fn tesseract_reads_a_blank_picture() {
        if Command::new("tesseract").arg("--version").output().is_err() {
            eprintln!("tesseract not installed; skipping");
            return;
        }
        assert_eq!(
            recognize(64, 64, &[255; 64 * 64 * 4]).unwrap(),
            Vec::<String>::new()
        );
    }

}
