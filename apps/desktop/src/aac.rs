//! AAC / AAC-ELD decoding through the system FFmpeg libraries (libavcodec +
//! libswresample). Output: interleaved s16le stereo at 48 kHz.

use std::path::{Path, PathBuf};

use ffmpeg::util::error::EAGAIN;
use ffmpeg::util::format::sample::Type;
use ffmpeg::util::format::Sample;
use ffmpeg::{ChannelLayout, codec, frame, software::resampling};
use ffmpeg_next as ffmpeg;

/// Largest output of one access unit in frames (aac.py `_CAP`).
const CAP: usize = 8192;

/// Finds a native helper `lib<name>.so` next to the exe, in the source
/// checkout's resource folder, or in `resources/native/<sub>/`.
pub fn find_native(sub: &str, name: &str) -> Option<PathBuf> {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let file = format!("lib{stem}.so");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(me) = std::env::current_exe() {
        for dir in me.ancestors().skip(1).take(5) {
            candidates.push(dir.join(&file));
            candidates.push(
                dir.join("LemrinuxDev")
                    .join("resources")
                    .join("native")
                    .join(sub)
                    .join(&file),
            );
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub struct Aac {
    decoder: ffmpeg::decoder::Audio,
    resampler: Option<resampling::Context>,
    in_frame: frame::Audio,
    buf: Vec<u8>,
}

// The handle is only used by the one task that owns the decoder.
unsafe impl Send for Aac {}

impl Aac {
    /// A decoder for one stream with this AudioSpecificConfig.
    pub fn new(asc: &[u8], rate: i32) -> Result<Self, String> {
        Self::open(asc, rate)
    }

    fn open(asc: &[u8], rate: i32) -> Result<Self, String> {
        if asc.is_empty() {
            return Err("AAC decoder did not open (bad codec config)".into());
        }
        ffmpeg::init().map_err(|e| format!("FFmpeg init: {e}"))?;
        let codec = ffmpeg::decoder::find(codec::Id::AAC).ok_or("FFmpeg has no AAC decoder")?;
        let mut ctx = codec::context::Context::new_with_codec(codec);
        ctx.set_extradata(Some(asc));
        if rate > 0 {
            ctx.set_time_base((1, rate));
            // Tell the context the stream's rate: FFmpeg 6's AAC-ELD (ER)
            // decoder copies it into each frame instead of deriving it from
            // the AudioSpecificConfig.
            unsafe {
                (*ctx.as_mut_ptr()).sample_rate = rate;
            }
        }
        let decoder = ctx
            .decoder()
            .audio()
            .map_err(|_| "AAC decoder did not open (bad codec config)".to_string())?;
        Ok(Self {
            decoder,
            resampler: None,
            in_frame: frame::Audio::empty(),
            buf: Vec::with_capacity(CAP * 4),
        })
    }

    /// s16le stereo bytes of one access unit (empty on a decode error).
    pub fn decode(&mut self, au: &[u8]) -> &[u8] {
        self.buf.clear();
        if au.is_empty() {
            return &[];
        }
        let packet = ffmpeg::packet::Packet::copy(au);
        // A full decoder needs draining before it takes another packet.
        loop {
            match self.decoder.send_packet(&packet) {
                Ok(()) => break,
                Err(ffmpeg::Error::Other { errno }) if errno == EAGAIN => {
                    if !self.drain() {
                        log::warn!("aac: decoder is full");
                        return &self.buf;
                    }
                }
                Err(e) => {
                    log::warn!("aac: send failed: {e}");
                    return &self.buf;
                }
            }
        }
        self.drain();
        &self.buf
    }

    /// Receives every ready frame; true when at least one came out.
    fn drain(&mut self) -> bool {
        let mut any = false;
        loop {
            match self.decoder.receive_frame(&mut self.in_frame) {
                Ok(()) => {
                    any = true;
                    self.convert();
                }
                Err(ffmpeg::Error::Eof) => break,
                Err(ffmpeg::Error::Other { errno }) if errno == EAGAIN => break,
                Err(e) => {
                    log::warn!("aac: decode failed: {e}");
                    break;
                }
            }
        }
        any
    }

    /// Resamples the decoded frame to stereo s16le 48 kHz and appends it.
    fn convert(&mut self) {
        let fmt = self.in_frame.format();
        let layout = {
            let l = self.in_frame.channel_layout();
            if l.is_empty() {
                ChannelLayout::default(self.in_frame.channels() as i32)
            } else {
                l
            }
        };
        let rate = self.in_frame.rate().max(1);
        let need = match self.resampler.as_ref() {
            Some(r) => {
                let d = r.input();
                d.format != fmt || d.channel_layout != layout || d.rate != rate
            }
            None => true,
        };
        if need {
            if fmt == Sample::None || layout.is_empty() {
                return;
            }
            match resampling::Context::get(
                fmt,
                layout,
                rate,
                Sample::I16(Type::Packed),
                ChannelLayout::STEREO,
                48000,
            ) {
                Ok(r) => self.resampler = Some(r),
                Err(e) => {
                    log::warn!("aac: resampler: {e}");
                    return;
                }
            }
        }
        let Some(resampler) = self.resampler.as_mut() else {
            return;
        };
        let mut out = frame::Audio::empty();
        if let Err(e) = resampler.run(&self.in_frame, &mut out) {
            log::warn!("aac: resample: {e}");
            return;
        }
        let want = out.samples().min(CAP) * 4;
        if want == 0 || out.planes() == 0 {
            return;
        }
        let data = out.data(0);
        let n = want.min(data.len());
        self.buf.extend_from_slice(&data[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_eld_fixture() {
        if ffmpeg::init().is_err() || ffmpeg::decoder::find(codec::Id::AAC).is_none() {
            eprintln!("skipping: FFmpeg has no AAC decoder");
            return;
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../LemrinuxDev");
        let data = std::fs::read(root.join("tooling/dev/fixtures/eld_48000.aac")).unwrap();
        assert_eq!(&data[..4], b"LMRX");
        let n = data[4] as usize;
        let asc = &data[5..5 + n];
        let mut pos = 9 + n; // LMRX, length, ASC, u32 rate
        let mut dec = Aac::new(asc, 48000).unwrap();
        let mut bytes = 0;
        while pos + 2 <= data.len() {
            let size = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            bytes += dec.decode(&data[pos + 2..pos + 2 + size]).len();
            pos += 2 + size;
        }
        assert!(bytes > 48000 * 4 / 10, "only {bytes} bytes of sound");
    }
}
