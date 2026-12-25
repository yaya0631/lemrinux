//! The picture view.
//!
//! The decoder publishes RGBA frames; this module crops and turns them and
//! Slint paints them inside the stage (`present` for the main window,
//! `present_win` for the separate app views).

pub use linux::VideoView;

use slint::ComponentHandle;

mod linux {
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    use lemrinux_core::source::VideoSource;
    use lemrinux_video::{Fit, Frame, Hole, Player, PointerEvent, Snapshot, StatsSnapshot, Target};

    /// The FFmpeg decoder plus the geometry the app sets.
    #[allow(dead_code)]
    pub struct VideoView {
        player: Player,
        pointer: RefCell<Option<Box<dyn Fn(PointerEvent) + Send + 'static>>>,
        rotation: Cell<u32>,
        fit: Cell<Fit>,
        crop: [Cell<u32>; 4],
        bounds: Cell<(i32, i32, i32, i32)>,
        visible: Cell<bool>,
        pressed: Cell<bool>,
        radius: Cell<i32>,
        holes: RefCell<Vec<Hole>>,
        background: Cell<u32>,
    }

    impl VideoView {
        /// `_parent` is kept in the signature for the callers; the Slint
        /// image bridge does not need a native window handle.
        pub fn new(_parent: isize) -> Result<Self, String> {
            Ok(Self {
                player: Player::new()?,
                pointer: RefCell::new(None),
                rotation: Cell::new(0),
                fit: Cell::new(Fit::Contain),
                crop: std::array::from_fn(|_| Cell::new(0)),
                bounds: Cell::new((0, 0, 0, 0)),
                visible: Cell::new(false),
                pressed: Cell::new(false),
                radius: Cell::new(0),
                holes: RefCell::new(Vec::new()),
                background: Cell::new(0),
            })
        }

        pub fn on_pointer(&self, cb: impl Fn(PointerEvent) + Send + 'static) {
            *self.pointer.borrow_mut() = Some(Box::new(cb));
        }

        pub fn set_bounds(
            &self,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            visible: bool,
            radius: i32,
        ) {
            self.bounds.set((x, y, w, h));
            self.visible.set(visible);
            self.radius.set(radius);
        }

        pub fn set_holes(&self, holes: &[Hole]) {
            *self.holes.borrow_mut() = holes.to_vec();
        }

        pub fn set_rotation(&self, deg: u32) {
            self.rotation.set(deg % 360);
        }

        pub fn set_fit(&self, fit: Fit) {
            self.fit.set(fit);
        }

        pub fn set_crop(&self, l: u32, t: u32, r: u32, b: u32) {
            for (c, v) in self.crop.iter().zip([l, t, r, b]) {
                c.set(v);
            }
        }

        /// The visible part of the source after crop, and the crop's
        /// left/top offset (each side clamped to half).
        fn visible(&self) -> (u32, u32, u32, u32) {
            let (w, h) = self.frame_size();
            let l = self.crop[0].get().min(w / 2);
            let t = self.crop[1].get().min(h / 2);
            let r = self.crop[2].get().min(w / 2);
            let b = self.crop[3].get().min(h / 2);
            (w.saturating_sub(l + r), h.saturating_sub(t + b), l, t)
        }

        /// Picture size after crop, before rotation.
        pub fn source_size(&self) -> (u32, u32) {
            let (w, h, _, _) = self.visible();
            (w, h)
        }

        /// Picture size as shown: after crop and rotation.
        pub fn shown_size(&self) -> (u32, u32) {
            let (w, h) = self.source_size();
            if matches!(self.rotation.get(), 90 | 270) {
                (h, w)
            } else {
                (w, h)
            }
        }

        /// Tell the decoder which crop and which physical on-screen size to
        /// output for the current view, so every picture arrives at exactly
        /// the size Slint paints it (1:1 pixels, no second scaling in the
        /// UI). Before the first frame the source size is unknown; the
        /// decoder then sends the native cropped size (width/height 0).
        pub fn update_target(&self) {
            let (_, _, vw, vh) = self.bounds.get();
            let (cw, ch) = self.source_size();
            let (width, height) = target_output(
                vw.max(0) as f32,
                vh.max(0) as f32,
                cw,
                ch,
                self.rotation.get(),
                self.fit.get(),
            )
            .unwrap_or((0, 0));
            self.player.set_target(Some(Target {
                crop: self.crop(),
                width,
                height,
            }));
        }

        pub fn set_background(&self, rgb: u32) {
            self.background.set(rgb);
        }

        /// The newest decoded picture as shown (crop and rotation applied),
        /// as BGRA for OCR and the snapshot action. Unlike `latest`, the
        /// frame stays in place for the display step, so Alt+C does not
        /// freeze the picture. Waits at most `timeout` for a picture.
        pub fn snapshot(&self, timeout: Duration) -> Option<Snapshot> {
            let frame = self.player.peek_frame(timeout)?;
            let (sw, sh, rgba) = turned_frame(&frame, self.rotation.get());
            if sw == 0 || sh == 0 || rgba.len() != sw as usize * sh as usize * 4 {
                return None;
            }
            Some(Snapshot {
                width: sw,
                height: sh,
                bgra: bgra_from_rgba(&rgba),
            })
        }

        /// Decoded picture size (before rotation).
        pub fn frame_size(&self) -> (u32, u32) {
            self.player.frame_size()
        }

        pub fn stats(&self) -> StatsSnapshot {
            self.player.stats()
        }

        pub fn start_source(&mut self, source: Box<dyn VideoSource>) {
            self.player.start_source(source);
        }

        pub fn stop(&mut self) {
            self.player.stop();
        }

        /// The newest picture not shown yet (used by the Slint image bridge).
        pub fn latest(&self) -> Option<lemrinux_video::Frame> {
            self.player.latest()
        }

        /// Tell the decoder the picture reached the screen.
        pub fn note_presented(&self) {
            self.player.note_presented();
        }

        /// Calls `cb` on the decode thread whenever a picture is published, so
        /// the window can paint it at once instead of waiting for the next 16 ms tick.
        pub fn on_frame(&self, cb: impl Fn() + Send + Sync + 'static) {
            self.player.set_frame_callback(cb);
        }

        /// The geometry the app set, for the display step.
        pub fn layout(&self) -> ((i32, i32, i32, i32), bool, i32) {
            (self.bounds.get(), self.visible.get(), self.radius.get())
        }

        /// The edge crop in source pixels (left, top, right, bottom).
        pub fn crop(&self) -> [u32; 4] {
            std::array::from_fn(|i| self.crop[i].get())
        }

        /// Clockwise rotation in degrees (0, 90, 180, 270).
        pub fn rotation(&self) -> u32 {
            self.rotation.get()
        }

        /// The shown picture's rectangle inside the view: x, y, w, h.
        fn shown_rect(&self, vw: f32, vh: f32) -> (f32, f32, f32, f32) {
            let (cw, ch, _, _) = self.visible();
            picture_rect(vw, vh, cw, ch, self.rotation.get(), self.fit.get())
        }

        /// Position over the view (0..1) -> position on the full, uncropped
        /// picture (0..1).
        fn to_uv(&self, u: f32, v: f32, vw: f32, vh: f32) -> (f32, f32) {
            let (fw, fh) = self.frame_size();
            view_to_source(
                u,
                v,
                vw,
                vh,
                fw,
                fh,
                self.crop(),
                self.rotation.get(),
                self.fit.get(),
            )
        }

        /// An event from the Slint picture's touch area. The touch area is
        /// the video rectangle; map its position to the picture.
        pub fn dispatch_pointer(&self, e: PointerEvent) {
            let guard = self.pointer.borrow();
            let Some(cb) = guard.as_ref() else {
                return;
            };
            let (_, _, w, h) = self.bounds.get();
            let (vw, vh) = (w.max(1) as f32, h.max(1) as f32);
            let e = match e {
                PointerEvent::Down(u, v) => {
                    // A click on the letterbox bars is not on the picture.
                    // Test the view rectangle first: with a crop, the bars
                    // map into the cropped-away part of the full picture,
                    // still inside its 0..1 range.
                    let rect = self.shown_rect(vw, vh);
                    if !on_shown_picture(u, v, vw, vh, rect) {
                        return;
                    }
                    let (u, v) = self.to_uv(u, v, vw, vh);
                    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                        return;
                    }
                    self.pressed.set(true);
                    PointerEvent::Down(u, v)
                }
                PointerEvent::Move(u, v) => {
                    // Moves only while the button is down.
                    if !self.pressed.get() {
                        return;
                    }
                    let (u, v) = self.to_uv(u, v, vw, vh);
                    PointerEvent::Move(u.clamp(0.0, 1.0), v.clamp(0.0, 1.0))
                }
                PointerEvent::Up(u, v) => {
                    if !self.pressed.replace(false) {
                        return;
                    }
                    let (u, v) = self.to_uv(u, v, vw, vh);
                    PointerEvent::Up(u.clamp(0.0, 1.0), v.clamp(0.0, 1.0))
                }
                PointerEvent::Wheel(u, v, d) => {
                    let (u, v) = self.to_uv(u, v, vw, vh);
                    PointerEvent::Wheel(u, v, d)
                }
                PointerEvent::Pinch(u, v, d) => {
                    let (u, v) = self.to_uv(u, v, vw, vh);
                    PointerEvent::Pinch(u, v, d)
                }
                other => other,
            };
            cb(e);
        }
    }

    /// Where the picture lands inside a `cw` x `ch` view: x, y, width, height.
    fn picture_rect(cw: f32, ch: f32, sw: u32, sh: u32, rotation: u32, fit: Fit) -> (f32, f32, f32, f32) {
        let (mut pw, mut ph) = (sw as f32, sh as f32);
        if rotation == 90 || rotation == 270 {
            std::mem::swap(&mut pw, &mut ph);
        }
        if pw <= 0.0 || ph <= 0.0 || cw <= 0.0 || ch <= 0.0 || fit == Fit::Fill {
            return (0.0, 0.0, cw, ch);
        }
        let (sx, sy) = (cw / pw, ch / ph);
        let s = if fit == Fit::Cover { sx.max(sy) } else { sx.min(sy) };
        let (dw, dh) = ((pw * s).round(), (ph * s).round());
        ((cw - dw) / 2.0, (ch - dh) / 2.0, dw, dh)
    }

    /// Whether a position over the view (0..1) lands on the shown picture
    /// rectangle (and the rectangle has an area).
    fn on_shown_picture(u: f32, v: f32, vw: f32, vh: f32, rect: (f32, f32, f32, f32)) -> bool {
        let (rx, ry, rw, rh) = rect;
        let (px, py) = (u * vw, v * vh);
        rw > 0.0 && rh > 0.0 && px >= rx && px <= rx + rw && py >= ry && py <= ry + rh
    }

    /// Position over the view (0..1 of the view) -> position on the full,
    /// uncropped picture (0..1). Crop is in source pixels (left, top, right,
    /// bottom), clamped per side to half of the picture; rotation is
    /// clockwise in degrees. Matches `turned_frame`.
    fn view_to_source(
        u: f32,
        v: f32,
        vw: f32,
        vh: f32,
        fw: u32,
        fh: u32,
        crop: [u32; 4],
        rot: u32,
        fit: Fit,
    ) -> (f32, f32) {
        let l = crop[0].min(fw / 2);
        let r = crop[2].min(fw / 2);
        let t = crop[1].min(fh / 2);
        let b = crop[3].min(fh / 2);
        let cw = fw.saturating_sub(l + r);
        let ch = fh.saturating_sub(t + b);
        let (rx, ry, rw, rh) = picture_rect(vw, vh, cw, ch, rot, fit);
        // Position on the shown (cropped, turned) picture.
        let pu = (u * vw - rx) / rw.max(1.0);
        let pv = (v * vh - ry) / rh.max(1.0);
        // Back to the crop's own orientation (inverse of the turn).
        let (xc, yc) = match rot % 360 {
            90 => (pv, 1.0 - pu),
            180 => (1.0 - pu, 1.0 - pv),
            270 => (1.0 - pv, pu),
            _ => (pu, pv),
        };
        (
            (l as f32 + xc * cw as f32) / fw.max(1) as f32,
            (t as f32 + yc * ch as f32) / fh.max(1) as f32,
        )
    }

    /// One decoder picture (already cropped and scaled to its output size
    /// `frame.width` x `frame.height`), turned clockwise as shown. Borrows
    /// the decoded buffer when there is no rotation. Rows are copied whole:
    /// 180 degrees reverses the pixels of each row; a quarter turn maps one
    /// source column to one destination row.
    pub(super) fn turned_frame(frame: &Frame, rot: u32) -> (u32, u32, std::borrow::Cow<'_, [u8]>) {
        let (w, h) = (frame.width, frame.height);
        if w == 0 || h == 0 {
            return (0, 0, std::borrow::Cow::Borrowed(&[]));
        }
        let rot = rot % 360;
        if rot == 0 {
            return (w, h, std::borrow::Cow::Borrowed(frame.rgba.as_slice()));
        }
        let (w16, h16) = (w as usize, h as usize);
        let (dw, dh) = if rot == 90 || rot == 270 {
            (h16, w16)
        } else {
            (w16, h16)
        };
        let row = w16 * 4;
        let src = frame.rgba.as_slice();
        let mut out = vec![0u8; dw * dh * 4];
        match rot {
            90 => {
                // Destination row dy is source column dy, read bottom to top.
                for (dy, dst) in out.chunks_exact_mut(dw * 4).enumerate() {
                    for (dx, px) in dst.chunks_exact_mut(4).enumerate() {
                        let si = (h16 - 1 - dx) * row + dy * 4;
                        px.copy_from_slice(&src[si..si + 4]);
                    }
                }
            }
            180 => {
                // Destination row dy is source row h - 1 - dy, read right to left.
                for (dy, dst) in out.chunks_exact_mut(row).enumerate() {
                    let sy = h16 - 1 - dy;
                    let src_row = &src[sy * row..(sy + 1) * row];
                    for (s, d) in src_row
                        .chunks_exact(4)
                        .rev()
                        .zip(dst.chunks_exact_mut(4))
                    {
                        d.copy_from_slice(s);
                    }
                }
            }
            270 => {
                // Destination row dy is source column w - 1 - dy, read top to bottom.
                for (dy, dst) in out.chunks_exact_mut(dw * 4).enumerate() {
                    let sx = w16 - 1 - dy;
                    for (dx, px) in dst.chunks_exact_mut(4).enumerate() {
                        let si = dx * row + sx * 4;
                        px.copy_from_slice(&src[si..si + 4]);
                    }
                }
            }
            _ => out.copy_from_slice(&src[..w16 * h16 * 4]),
        }
        (dw as u32, dh as u32, std::borrow::Cow::Owned(out))
    }

    /// Wrap one decoded picture as a Slint image, turned as shown.
    /// FFmpeg's RGBA output is opaque (alpha 255), so premultiplied equals straight RGBA and
    /// the renderer can upload the pixels without another pass.
    pub(super) fn image_from_frame(frame: &Frame, rot: u32) -> Option<slint::Image> {
        use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

        let need = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|px| px.checked_mul(4));
        if frame.width == 0 || frame.height == 0 || need != Some(frame.rgba.len()) {
            log::warn!(
                "video: picture {}x{} has {} RGBA bytes; dropped",
                frame.width,
                frame.height,
                frame.rgba.len()
            );
            return None;
        }
        let (sw, sh, rgba) = turned_frame(frame, rot);
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_ref(), sw, sh);
        Some(Image::from_rgba8_premultiplied(buffer))
    }

    /// RGBA bytes -> the BGRA order the snapshot and OCR use.
    pub(super) fn bgra_from_rgba(rgba: &[u8]) -> Vec<u8> {
        let mut bgra = rgba.to_vec();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        bgra
    }

    /// Cropped source size after rotation for a `src_w` x `src_h` picture
    /// with the given edge crop.
    pub(super) fn shown_source_size(src_w: u32, src_h: u32, crop: [u32; 4], rot: u32) -> (u32, u32) {
        let l = crop[0].min(src_w / 2);
        let r = crop[2].min(src_w / 2);
        let t = crop[1].min(src_h / 2);
        let b = crop[3].min(src_h / 2);
        let cw = src_w.saturating_sub(l + r);
        let ch = src_h.saturating_sub(t + b);
        if matches!(rot % 360, 90 | 270) {
            (ch, cw)
        } else {
            (cw, ch)
        }
    }

    /// Decoder output size (before rotation, physical screen pixels) that
    /// makes the picture land at exactly the size it is shown inside a
    /// `vw` x `vh` view, so Slint can paint it without scaling it again.
    /// `cw` x `ch` is the cropped source size. `None` when the view or the
    /// picture has no area yet.
    fn target_output(vw: f32, vh: f32, cw: u32, ch: u32, rot: u32, fit: Fit) -> Option<(u32, u32)> {
        if vw <= 0.0 || vh <= 0.0 || cw == 0 || ch == 0 {
            return None;
        }
        let (_, _, dw, dh) = picture_rect(vw, vh, cw, ch, rot, fit);
        if dw < 1.0 || dh < 1.0 {
            return None;
        }
        // The picture is shown turned; the decoder outputs it before the turn.
        let (ow, oh) = if matches!(rot % 360, 90 | 270) {
            (dh, dw)
        } else {
            (dw, dh)
        };
        Some(((ow.round() as u32).max(1), (oh.round() as u32).max(1)))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const CROP: [u32; 4] = [40, 60, 50, 70];
        const NONE: [u32; 4] = [0; 4];

        fn close(a: (f32, f32), b: (f32, f32)) {
            assert!(
                (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4,
                "got {a:?}, want {b:?}"
            );
        }

        fn test_frame(w: u32, h: u32) -> Frame {
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    rgba.extend_from_slice(&[x as u8, y as u8, (x + y) as u8, 255]);
                }
            }
            Frame {
                src_width: w,
                src_height: h,
                width: w,
                height: h,
                rgba,
                seq: 0,
                pts_us: 0,
            }
        }

        #[test]
        fn contain_letterboxes_and_maps_to_full_picture() {
            // 360x640 in 300x500: full height, centred horizontally.
            let (x, y, w, h) = picture_rect(300.0, 500.0, 360, 640, 0, Fit::Contain);
            assert!((x - 9.5).abs() < 1e-4 && y == 0.0 && w == 281.0 && h == 500.0);
            let map = |u, v| view_to_source(u, v, 300.0, 500.0, 360, 640, NONE, 0, Fit::Contain);
            close(map(0.5, 0.5), (0.5, 0.5));
            close(map(9.5 / 300.0, 0.0), (0.0, 0.0));
            close(map((9.5 + 281.0) / 300.0, 1.0), (1.0, 1.0));
            // The letterbox bar is outside the picture.
            assert!(map(0.01, 0.5).0 < 0.0);
        }

        #[test]
        fn cover_crops_vertically_and_keeps_centre() {
            // 360x640 in 300x500: full width, 533 tall, 16.5 px cut top/bottom.
            let (x, y, w, h) = picture_rect(300.0, 500.0, 360, 640, 0, Fit::Cover);
            assert!(x == 0.0 && (y + 16.5).abs() < 1e-4 && w == 300.0 && h == 533.0);
            let map = |u, v| view_to_source(u, v, 300.0, 500.0, 360, 640, NONE, 0, Fit::Cover);
            close(map(0.5, 0.5), (0.5, 0.5));
            // The top of the view is 16.5 shown px into the 533 px picture.
            close(map(0.5, 0.0), (0.5, 16.5 / 533.0));
            close(map(0.5, 1.0), (0.5, 1.0 - 16.5 / 533.0));
        }

        #[test]
        fn fill_is_identity() {
            let (x, y, w, h) = picture_rect(300.0, 500.0, 360, 640, 0, Fit::Fill);
            assert!(x == 0.0 && y == 0.0 && w == 300.0 && h == 500.0);
            let map = |u, v| view_to_source(u, v, 300.0, 500.0, 360, 640, NONE, 0, Fit::Fill);
            close(map(0.0, 0.0), (0.0, 0.0));
            close(map(1.0, 1.0), (1.0, 1.0));
            close(map(0.25, 0.75), (0.25, 0.75));
        }

        #[test]
        fn crop_maps_corners_and_centre_to_the_full_picture() {
            // Crop 40 left, 60 top, 50 right, 70 bottom: shown source is
            // 270x510 starting at (40, 60) of the 360x640 picture.
            let map = |u, v| view_to_source(u, v, 270.0, 510.0, 360, 640, CROP, 0, Fit::Fill);
            close(map(0.0, 0.0), (40.0 / 360.0, 60.0 / 640.0));
            close(map(1.0, 1.0), (310.0 / 360.0, 570.0 / 640.0));
            close(map(0.5, 0.5), (175.0 / 360.0, 315.0 / 640.0));
        }

        #[test]
        fn quarter_turns_map_corners_and_centre() {
            let centre = (175.0 / 360.0, 315.0 / 640.0);
            // 90° clockwise, 510x270: top-left is source bottom-left.
            let map = |u, v| view_to_source(u, v, 510.0, 270.0, 360, 640, CROP, 90, Fit::Fill);
            close(map(0.0, 0.0), (40.0 / 360.0, 570.0 / 640.0));
            close(map(1.0, 1.0), (310.0 / 360.0, 60.0 / 640.0));
            close(map(0.5, 0.5), centre);
            // 180°, 270x510: top-left is source bottom-right.
            let map = |u, v| view_to_source(u, v, 270.0, 510.0, 360, 640, CROP, 180, Fit::Fill);
            close(map(0.0, 0.0), (310.0 / 360.0, 570.0 / 640.0));
            close(map(1.0, 1.0), (40.0 / 360.0, 60.0 / 640.0));
            close(map(0.5, 0.5), centre);
            // 270° clockwise, 510x270: top-left is source top-right.
            let map = |u, v| view_to_source(u, v, 510.0, 270.0, 360, 640, CROP, 270, Fit::Fill);
            close(map(0.0, 0.0), (310.0 / 360.0, 60.0 / 640.0));
            close(map(1.0, 1.0), (40.0 / 360.0, 570.0 / 640.0));
            close(map(0.5, 0.5), centre);
        }

        #[test]
        fn bar_click_with_crop_maps_inside_full_picture_and_is_refused() {
            // 360x640 with 100 px cut from the left: shown 260x640, contained
            // in 600x600 at x=178..422. A click on the left bar at x=177 maps
            // to 98.9 px of the full picture (inside 0..1) but is in the
            // cropped-away margin, so it must not count as a picture click.
            let crop = [100, 0, 0, 0];
            let rect = picture_rect(600.0, 600.0, 260, 640, 0, Fit::Contain);
            assert!((rect.0 - 178.0).abs() < 1e-4 && rect.1 == 0.0);
            let (u, v) =
                view_to_source(177.0 / 600.0, 0.5, 600.0, 600.0, 360, 640, crop, 0, Fit::Contain);
            assert!((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v));
            assert!(u < 100.0 / 360.0, "mapped u {u} should be in the cropped-off margin");
            assert!(!on_shown_picture(177.0 / 600.0, 0.5, 600.0, 600.0, rect));
            assert!(on_shown_picture(0.5, 0.5, 600.0, 600.0, rect));
        }

        #[test]
        fn crop_is_clamped_to_half_of_each_side() {
            // 200 px from the left of a 360 px picture is clamped to 180.
            let crop = [200, 0, 0, 0];
            let map = |u, v| view_to_source(u, v, 180.0, 640.0, 360, 640, crop, 0, Fit::Fill);
            close(map(0.0, 0.0), (0.5, 0.0));
            close(map(1.0, 1.0), (1.0, 1.0));
            // Both horizontal sides at the limit leave no shown width: the
            // mapping stays finite and never divides by zero.
            let zero = view_to_source(0.5, 0.5, 100.0, 100.0, 360, 640, [300, 0, 300, 0], 0, Fit::Contain);
            assert!(zero.0.is_finite() && zero.1.is_finite());
        }

        #[test]
        fn turned_frame_pixels_agree_with_pointer_mapping() {
            // Full source 6x5 with each pixel's colour encoding (x, y).
            let (fw, fh) = (6u32, 5u32);
            let source = test_frame(fw, fh);
            // Crop 1 from the left and 1 from the top: the cropped 5x4
            // picture at (1, 1) is what the decoder now outputs.
            let crop = [1, 1, 0, 0];
            let (l, t, cw, ch) = (1u32, 1u32, fw - 1, fh - 1);
            let mut rgba = Vec::with_capacity((cw * ch * 4) as usize);
            for y in t..fh {
                for x in l..fw {
                    let si = ((y * fw + x) * 4) as usize;
                    rgba.extend_from_slice(&source.rgba[si..si + 4]);
                }
            }
            let frame = Frame {
                src_width: fw,
                src_height: fh,
                width: cw,
                height: ch,
                rgba,
                seq: 0,
                pts_us: 0,
            };
            for (rot, want) in [(0u32, (5u32, 4u32)), (90, (4, 5)), (180, (5, 4)), (270, (4, 5))] {
                let (sw, sh, shown) = turned_frame(&frame, rot);
                assert_eq!((sw, sh), want, "rot {rot}");
                assert_eq!(shown.len(), (sw * sh * 4) as usize, "rot {rot}");
                if rot == 0 {
                    assert!(matches!(shown, std::borrow::Cow::Borrowed(_)), "no turn borrows");
                }
                for dy in 0..sh {
                    for dx in 0..sw {
                        let di = ((dy * sw + dx) * 4) as usize;
                        let got = &shown[di..di + 4];
                        let (u, v) = view_to_source(
                            (dx as f32 + 0.5) / sw as f32,
                            (dy as f32 + 0.5) / sh as f32,
                            sw as f32,
                            sh as f32,
                            fw,
                            fh,
                            crop,
                            rot,
                            Fit::Fill,
                        );
                        let sx = (u * fw as f32).floor() as u32;
                        let sy = (v * fh as f32).floor() as u32;
                        assert!(
                            (l..fw).contains(&sx) && (t..fh).contains(&sy),
                            "rot {rot} at ({dx},{dy}) mapped outside the crop: ({sx},{sy})"
                        );
                        let si = ((sy * fw + sx) * 4) as usize;
                        assert_eq!(got, &source.rgba[si..si + 4], "rot {rot} at ({dx},{dy})");
                    }
                }
            }
        }

        #[test]
        fn target_output_matches_the_size_shown_on_screen() {
            // Upright 360x640 contained in 300x500 is drawn 281x500.
            assert_eq!(target_output(300.0, 500.0, 360, 640, 0, Fit::Contain), Some((281, 500)));
            // Fill: the whole view; a quarter turn outputs the swapped size
            // so the decoder's picture turns into the view 1:1.
            assert_eq!(target_output(300.0, 500.0, 360, 640, 0, Fit::Fill), Some((300, 500)));
            assert_eq!(target_output(300.0, 500.0, 360, 640, 90, Fit::Fill), Some((500, 300)));
            // 270x510 cropped and turned 90 filling 510x270: native 1:1.
            assert_eq!(target_output(510.0, 270.0, 270, 510, 90, Fit::Fill), Some((270, 510)));
            // Turned 90, 360x640 shown 640x360 contained in 300x500 is
            // 300x169 on screen; before the turn that is 169x300.
            assert_eq!(target_output(300.0, 500.0, 360, 640, 90, Fit::Contain), Some((169, 300)));
            // Cover fills the width and overflows the height.
            assert_eq!(target_output(300.0, 500.0, 360, 640, 0, Fit::Cover), Some((300, 533)));
            // No frame yet, or no view area.
            assert_eq!(target_output(300.0, 500.0, 0, 0, 0, Fit::Contain), None);
            assert_eq!(target_output(0.0, 500.0, 360, 640, 0, Fit::Contain), None);
        }

        #[test]
        fn turned_frame_rows_match_clockwise_turns() {
            let frame = test_frame(3, 2);
            let px = |x: u32, y: u32| {
                let i = ((y * 3 + x) * 4) as usize;
                frame.rgba[i..i + 4].to_vec()
            };
            let a = px(0, 0);
            let b = px(1, 0);
            let c = px(2, 0);
            let d = px(0, 1);
            let e = px(1, 1);
            let f = px(2, 1);
            // Rows of the shown picture, top to bottom (clockwise quarter turns).
            let rows = |rot: u32| {
                let (sw, sh, bytes) = turned_frame(&frame, rot);
                (0..sh)
                    .map(|y| {
                        (0..sw)
                            .map(|x| {
                                let i = ((y * sw + x) * 4) as usize;
                                bytes[i..i + 4].to_vec()
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
            // 0: [A B C] / [D E F]
            assert_eq!(rows(0), vec![vec![a.clone(), b.clone(), c.clone()], vec![d.clone(), e.clone(), f.clone()]]);
            // 90: [D A] / [E B] / [F C]
            assert_eq!(rows(90), vec![vec![d.clone(), a.clone()], vec![e.clone(), b.clone()], vec![f.clone(), c.clone()]]);
            // 180: [F E D] / [C B A]
            assert_eq!(rows(180), vec![vec![f.clone(), e.clone(), d.clone()], vec![c.clone(), b.clone(), a.clone()]]);
            // 270: [C F] / [B E] / [A D]
            assert_eq!(rows(270), vec![vec![c.clone(), f.clone()], vec![b.clone(), e.clone()], vec![a.clone(), d.clone()]]);
            // 360 is upright again; a non-quarter angle leaves the pixels as they are.
            let (sw, sh, bytes) = turned_frame(&frame, 360);
            assert_eq!((sw, sh), (3, 2));
            assert!(matches!(bytes, std::borrow::Cow::Borrowed(_)));
            assert_eq!(rows(45), rows(0));
        }

        #[test]
        fn image_from_frame_keeps_pixels_and_drops_bad_buffers() {
            let frame = test_frame(6, 5);
            for rot in [0u32, 90, 180, 270] {
                let img = image_from_frame(&frame, rot).expect("valid frame");
                let (sw, sh, want) = turned_frame(&frame, rot);
                assert_eq!(
                    (img.size().width as u32, img.size().height as u32),
                    (sw, sh),
                    "rot {rot}"
                );
                let got = img.to_rgba8_premultiplied().expect("CPU image");
                assert_eq!(got.as_bytes(), want.as_ref(), "rot {rot}");
            }
            // The buffer must cover the declared size; a short one is dropped.
            let mut bad = test_frame(6, 5);
            bad.rgba.truncate(100);
            assert!(image_from_frame(&bad, 0).is_none());
            assert!(image_from_frame(&bad, 90).is_none());
            // No size at all is dropped too.
            assert!(image_from_frame(&test_frame(0, 0), 0).is_none());
        }

        #[test]
        fn snapshot_bytes_swap_red_and_blue_only() {
            let rgba = [1u8, 2, 3, 255, 9, 8, 7, 0];
            assert_eq!(bgra_from_rgba(&rgba), vec![3, 2, 1, 255, 7, 8, 9, 0]);
        }

        #[test]
        fn wheel_and_ctrl_wheel_scale_to_notches() {
            use super::super::scroll_event;
            use lemrinux_video::PointerEvent;
            let wheel = |dx, dy, ctrl, u, v| match scroll_event(dx, dy, ctrl, u, v) {
                Some(PointerEvent::Wheel(u, v, d)) => Some((u, v, d)),
                _ => None,
            };
            let pinch = |dx, dy, ctrl, u, v| match scroll_event(dx, dy, ctrl, u, v) {
                Some(PointerEvent::Pinch(u, v, d)) => Some((u, v, d)),
                _ => None,
            };
            // Slint/winit report 60 per wheel notch: up is +60, down -60.
            assert_eq!(wheel(0.0, 60.0, false, 0.25, 0.75), Some((0.25, 0.75, 1.0)));
            assert_eq!(wheel(0.0, 120.0, false, 0.5, 0.5), Some((0.5, 0.5, 2.0)));
            assert_eq!(wheel(0.0, -60.0, false, 0.5, 0.5), Some((0.5, 0.5, -1.0)));
            // Trackpad pixel deltas are fractions of a notch.
            let Some((_, _, d)) = wheel(0.0, 15.0, false, 0.5, 0.5) else { panic!() };
            assert!((d - 0.25).abs() < 1e-6);
            // Ctrl+wheel is a pinch (positive = zoom in).
            assert_eq!(pinch(0.0, 60.0, true, 0.4, 0.6), Some((0.4, 0.6, 1.0)));
            assert_eq!(pinch(0.0, -120.0, true, 0.4, 0.6), Some((0.4, 0.6, -2.0)));
            // Pointer position is clamped to the view.
            assert_eq!(wheel(0.0, 60.0, false, 1.5, -0.2), Some((1.0, 0.0, 1.0)));
        }

        #[test]
        fn wheel_ignores_zero_horizontal_and_nonsense() {
            use super::super::scroll_event;
            assert!(scroll_event(0.0, 0.0, false, 0.5, 0.5).is_none());
            assert!(scroll_event(60.0, 0.0, false, 0.5, 0.5).is_none(), "horizontal only");
            assert!(scroll_event(60.0, 0.0, true, 0.5, 0.5).is_none());
            assert!(scroll_event(0.0, f32::NAN, false, 0.5, 0.5).is_none());
            assert!(scroll_event(0.0, f32::INFINITY, false, 0.5, 0.5).is_none());
            assert!(scroll_event(0.0, 60.0, false, f32::NAN, 0.5).is_none());
            assert!(scroll_event(f32::NAN, 60.0, false, 0.5, 0.5).is_none());
        }

        #[test]
        fn shown_source_size_is_cropped_then_turned() {
            assert_eq!(shown_source_size(360, 640, NONE, 0), (360, 640));
            assert_eq!(shown_source_size(360, 640, CROP, 0), (270, 510));
            assert_eq!(shown_source_size(360, 640, CROP, 90), (510, 270));
            assert_eq!(shown_source_size(360, 640, CROP, 180), (270, 510));
            assert_eq!(shown_source_size(360, 640, CROP, 270), (510, 270));
        }

        #[test]
        fn pointer_buttons_act_like_the_native_window() {
            use super::super::pointer_event;
            use lemrinux_video::PointerEvent;
            assert!(matches!(
                pointer_event("down", 0.25, 0.75, 0),
                Some(PointerEvent::Down(u, v)) if (u - 0.25).abs() < 1e-6 && (v - 0.75).abs() < 1e-6
            ));
            assert!(matches!(pointer_event("move", 0.2, 0.3, 0), Some(PointerEvent::Move(..))));
            assert!(matches!(pointer_event("up", 0.2, 0.3, 0), Some(PointerEvent::Up(..))));
            // Right, middle and back (and ignored forward) act only on release;
            // their press must not become a left-button touch.
            for (button, _) in [(1, ()), (2, ()), (3, ()), (4, ())] {
                assert!(pointer_event("down", 0.5, 0.5, button).is_none(), "button {button}");
                assert!(pointer_event("move", 0.5, 0.5, button).is_none(), "button {button}");
            }
            assert!(matches!(pointer_event("up", 0.5, 0.5, 1), Some(PointerEvent::Secondary)));
            assert!(matches!(pointer_event("up", 0.5, 0.5, 2), Some(PointerEvent::Middle)));
            assert!(matches!(pointer_event("up", 0.5, 0.5, 3), Some(PointerEvent::Back)));
            assert!(pointer_event("up", 0.5, 0.5, 4).is_none());
            assert!(pointer_event("up", 0.5, 0.5, 99).is_none());
            assert!(pointer_event("bogus", 0.5, 0.5, 0).is_none());
            assert!(pointer_event("down", f32::NAN, 0.5, 0).is_none());
            assert!(pointer_event("up", 0.5, f32::INFINITY, 0).is_none());
        }
    }
}

/// A wheel event from the Slint picture's touch area -> a pointer event.
/// Slint/winit report 60 per wheel notch (positive is away from the user).
/// Ctrl+wheel is a pinch. Horizontal-only scrolling, zeros and non-finite
/// values are ignored; the pointer position is clamped to the view.
pub fn scroll_event(
    delta_x: f32,
    delta_y: f32,
    control: bool,
    u: f32,
    v: f32,
) -> Option<lemrinux_video::PointerEvent> {
    if !delta_x.is_finite() || !delta_y.is_finite() || !u.is_finite() || !v.is_finite() {
        return None;
    }
    if delta_y == 0.0 {
        return None;
    }
    let d = delta_y / 60.0;
    let (u, v) = (u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    Some(if control {
        lemrinux_video::PointerEvent::Pinch(u, v, d)
    } else {
        lemrinux_video::PointerEvent::Wheel(u, v, d)
    })
}

/// A mouse event from the Slint picture -> the view's pointer event.
/// Left button is the finger; right, middle and mouse-back act on release
/// (Android BACK / HOME, and Apple Back), as the original native window did.
/// Pressing or releasing those buttons must not emit a finger-up event.
/// `button` is 0 left, 1 right, 2 middle, 3 back, 4 forward.
pub fn pointer_event(
    kind: &str,
    u: f32,
    v: f32,
    button: i32,
) -> Option<lemrinux_video::PointerEvent> {
    if !u.is_finite() || !v.is_finite() {
        return None;
    }
    use lemrinux_video::PointerEvent;
    match (kind, button) {
        ("down", 0) => Some(PointerEvent::Down(u, v)),
        ("move", 0) => Some(PointerEvent::Move(u, v)),
        ("up", 0) => Some(PointerEvent::Up(u, v)),
        ("up", 1) => Some(PointerEvent::Secondary),
        ("up", 2) => Some(PointerEvent::Middle),
        ("up", 3) => Some(PointerEvent::Back),
        _ => None,
    }
}

/// Paints the newest decoded picture in the Slint image and keeps its place
/// in sync with the bounds the shared tick computed. The bounds are window
/// client pixels; the UI works in logical pixels inside the stage.
pub fn present(ui: &crate::AppWindow, v: &VideoView, sf: f32) {
    // The decoder reads the geometry before the picture is taken; the
    // picture that arrives next is already at the on-screen pixel size.
    v.update_target();
    let ((x, y, w, h), visible, radius) = v.layout();
    let on = visible && w > 0 && h > 0;
    let mut changed = ui.get_video_on() != on;
    if changed {
        ui.set_video_on(on);
    }
    if visible {
        let vx = x as f32 / sf - ui.get_stage_x();
        let vy = y as f32 / sf - ui.get_stage_y();
        let vw = w as f32 / sf;
        let vh = h as f32 / sf;
        let vr = radius as f32 / sf;
        if ui.get_video_x() != vx
            || ui.get_video_y() != vy
            || ui.get_video_w() != vw
            || ui.get_video_h() != vh
            || ui.get_video_radius() != vr
        {
            changed = true;
            ui.set_video_x(vx);
            ui.set_video_y(vy);
            ui.set_video_w(vw);
            ui.set_video_h(vh);
            ui.set_video_radius(vr);
        }
        let p = ui.get_prefs();
        let cover = p.fit == "cover";
        let fill = p.fit == "fill";
        if ui.get_video_cover() != cover {
            changed = true;
            ui.set_video_cover(cover);
        }
        if ui.get_video_fill() != fill {
            changed = true;
            ui.set_video_fill(fill);
        }
    }
    if changed {
        // The picture is a conditional child item: its geometry is read
        // straight from the root properties during traversal, without a
        // bound property Slint can dirty. Wake the renderer ourselves.
        ui.window().request_redraw();
    }
    if let Some(img) = frame_image(v) {
        ui.set_video_source(img);
    }
}

/// Paints a newly decoded picture right away. Called on the UI thread from
/// the decoder's frame-arrival wake-up; the 16 ms timer stays as the fallback.
pub fn present_frame(ui: &crate::AppWindow, v: &VideoView) {
    if let Some(img) = frame_image(v) {
        ui.set_video_source(img);
    }
}

/// The same picture in a second window (`appwin.slint`), whose bounds are
/// already the picture's own rectangle in client pixels.
pub fn present_win(ui: &crate::AppWin, v: &VideoView, sf: f32) {
    v.update_target();
    let ((x, y, w, h), visible, radius) = v.layout();
    let on = visible && w > 0 && h > 0;
    let mut changed = ui.get_video_on() != on;
    if changed {
        ui.set_video_on(on);
    }
    if visible {
        let vx = x as f32 / sf;
        let vy = y as f32 / sf;
        let vw = w as f32 / sf;
        let vh = h as f32 / sf;
        let vr = radius as f32 / sf;
        if ui.get_video_x() != vx
            || ui.get_video_y() != vy
            || ui.get_video_w() != vw
            || ui.get_video_h() != vh
            || ui.get_video_radius() != vr
        {
            changed = true;
            ui.set_video_x(vx);
            ui.set_video_y(vy);
            ui.set_video_w(vw);
            ui.set_video_h(vh);
            ui.set_video_radius(vr);
        }
    }
    if changed {
        // As in `present`: the conditional picture item's geometry reads
        // the root properties without a tracked binding, so a resize/move
        // that only changes the picture rectangle needs an explicit redraw.
        ui.window().request_redraw();
    }
    if let Some(img) = frame_image(v) {
        ui.set_video_source(img);
    }
}

/// The newest decoded picture as a Slint image, turned as shown. The decoder
/// already cropped and scaled it to the size it is painted at. `None` when no
/// new picture is waiting.
fn frame_image(v: &VideoView) -> Option<slint::Image> {
    let frame = v.latest()?;
    let crop = v.crop();
    let rot = v.rotation();
    let img = linux::image_from_frame(&frame, rot)?;
    let (sw, sh) = (img.size().width, img.size().height);
    v.note_presented();
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    if FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let (shown_w, shown_h) =
            linux::shown_source_size(frame.src_width, frame.src_height, crop, rot);
        log::info!(
            "video: first picture {shown_w}x{shown_h} (cropped source; display frame {sw}x{sh}, source {}x{})",
            frame.src_width,
            frame.src_height
        );
    }
    Some(img)
}
