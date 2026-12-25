//! Types shared by the video player API.

/// How the picture fills the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// Whole picture, letterboxed.
    Contain = 0,
    /// Fill the view, cropping the edges.
    Cover = 1,
    /// Stretch.
    Fill = 2,
}

#[derive(Clone, Copy, Debug)]
pub enum PointerEvent {
    /// u, v: position on the picture as the user sees it, 0..1.
    Down(f32, f32),
    Move(f32, f32),
    Up(f32, f32),
    /// Mouse back button.
    Back,
    /// Right click (Android: BACK, like scrcpy).
    Secondary,
    /// Middle click (Android: HOME, like scrcpy).
    Middle,
    /// Wheel notches (positive = away from the user).
    Wheel(f32, f32, f32),
    /// Ctrl + wheel, or a touchpad pinch (a trackpad pinch arrives as Ctrl + wheel):
    /// notches, positive = zoom in.
    Pinch(f32, f32, f32),
}

/// The picture as shown (rotated, cropped), 32-bit BGRA rows, top first.
pub struct Snapshot {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// A rectangle in the parent window's client pixels: x, y, width, height.
pub type Hole = (i32, i32, i32, i32);
