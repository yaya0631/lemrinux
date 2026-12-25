//! A small window that proves the stage-2 picture path: Android
//! scrcpy stream (real phone or recording) -> lemrinux-video FFmpeg decoder ->
//! RGBA picture -> Slint image.
//!
//! Run with `--fixture <file.scrcpy>` to play a recording, or with a phone
//! connected by USB (`--serial` to choose one). `--headless` decodes without
//! opening a window, which is what CI uses.

mod app;
mod source;

fn main() {
    if let Err(e) = app::run() {
        eprintln!("lemrinux-phone-viewer: {e}");
        std::process::exit(1);
    }
}
