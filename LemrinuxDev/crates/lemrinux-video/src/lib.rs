//! Native video for Lemrinux on Linux.
//!
//! Stream records -> FFmpeg (libavcodec), VAAPI hardware decode on the GPU
//! when the driver offers it (with software fallback), -> RGBA pictures for
//! the Slint UI (see [`Player`]). The decoder publishes the newest picture
//! in system memory as a Slint `Image`.

mod common;
mod stats;

pub use common::{Fit, Hole, PointerEvent, Snapshot};
pub use stats::{Stats, StatsSnapshot};

mod linux;
pub use linux::{decoder_available, Frame, Player, Target};
