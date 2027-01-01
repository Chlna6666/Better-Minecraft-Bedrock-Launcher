//! Native pointer-frame scroll accumulation. Do not invent a second motion
//! scale or infer successive frame sources from an earlier device.
use gpui::TouchPhase;

#[derive(Clone, Copy, Debug)]
pub(super) enum ScrollAxis {
    Horizontal = 0,
    Vertical = 1,
}

impl ScrollAxis {
    fn bit(self) -> u8 {
        1 << self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ScrollSample {
    Lines([f32; 2]),
    Pixels([f32; 2], TouchPhase),
}

#[derive(Default)]
struct AxisFrame {
    pixels: Option<f64>,
    detents: Option<f64>,
}

#[derive(Default)]
struct Frame {
    // The protocol only guarantees this metadata within this frame.
    finger: Option<bool>,
    axes: [AxisFrame; 2],
    stopped: u8,
}

#[derive(Default)]
pub(super) struct NativeScroll {
    frame: Frame,
    finger_axes: u8,
    pending_frame: bool,
}

impl NativeScroll {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Ordinary pointer motion and button frames do not enter the scroll path.
    pub(super) fn has_pending_frame(&self) -> bool {
        self.pending_frame
    }

    pub(super) fn source(&mut self, finger: bool) {
        self.pending_frame = true;
        self.frame.finger = Some(finger);
    }

    pub(super) fn pixels(&mut self, axis: ScrollAxis, pixels: f64) {
        self.pending_frame = true;
        *self.frame.axes[axis as usize].pixels.get_or_insert(0.) += pixels;
    }

    pub(super) fn detents(&mut self, axis: ScrollAxis, detents: f64) {
        self.pending_frame = true;
        *self.frame.axes[axis as usize].detents.get_or_insert(0.) += detents;
    }

    pub(super) fn stop(&mut self, axis: ScrollAxis) {
        self.pending_frame = true;
        self.frame.stopped |= axis.bit();
    }

    pub(super) fn finish(&mut self, shift: bool, lines: f32) -> [Option<ScrollSample>; 3] {
        if !std::mem::take(&mut self.pending_frame) {
            return [None; 3];
        }
        let frame = std::mem::take(&mut self.frame);
        let mut output = [None; 3];
        let mut count = 0;
        let mut add = |sample| {
            output[count] = Some(sample);
            count += 1;
        };
        let mut motion_axes = 0u8;
        let has_detents = frame.axes.iter().any(|axis| axis.detents.is_some());
        let has_motion = frame
            .axes
            .iter()
            .any(|axis| axis.pixels.is_some() || axis.detents.is_some());
        if !has_motion && frame.stopped == 0 {
            return output;
        }
        for (i, axis) in frame.axes.iter().enumerate() {
            if axis.pixels.is_some_and(|p| p != 0.) {
                motion_axes |= 1 << i;
            }
        }
        // Missing source metadata is normal, in particular on stop-only frames.
        // Continue a known finger gesture until its own axes stop. An actual
        // discrete wheel event always supersedes that gesture.
        let finger = !has_detents && frame.finger.unwrap_or(self.finger_axes != 0);

        if !finger && self.finger_axes != 0 && has_motion {
            add(ScrollSample::Pixels([0., 0.], TouchPhase::Ended));
            self.finger_axes = 0;
        }

        let shift_axes = |mut delta: [f32; 2]| {
            if shift {
                delta[0] += delta[1];
                delta[1] = 0.;
            }
            delta
        };
        // A high-resolution wheel detent and its coupled raw axis value report
        // the same motion in different units. Use the detent once; if an
        // additional axis has only pixels and both axes have native pixel
        // values, preserve one coherent diagonal pixel motion instead.
        let mixed = has_detents
            && frame
                .axes
                .iter()
                .any(|axis| axis.detents.is_none() && axis.pixels.is_some_and(|p| p != 0.));
        let pixel_only = !has_detents
            || (mixed
                && frame
                    .axes
                    .iter()
                    .all(|axis| axis.detents.is_none() || axis.pixels.is_some()));
        let pixel_delta = shift_axes(std::array::from_fn(|i| {
            let axis = &frame.axes[i];
            if pixel_only || axis.detents.is_none() {
                -axis.pixels.unwrap_or(0.) as f32
            } else {
                0.
            }
        }));
        if pixel_delta != [0., 0.] {
            let phase = if finger && self.finger_axes == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            };
            add(ScrollSample::Pixels(pixel_delta, phase));
        }
        if !pixel_only {
            let delta = shift_axes(std::array::from_fn(|i| {
                -(frame.axes[i].detents.unwrap_or(0.) * f64::from(lines)) as f32
            }));
            if delta != [0., 0.] {
                add(ScrollSample::Lines(delta));
            }
        }

        if finger {
            // AxisStop ends just that native axis, not the entire diagonal
            // gesture. Deliver any final movement before its terminal phase.
            self.finger_axes |= motion_axes;
            let before = self.finger_axes;
            self.finger_axes &= !frame.stopped;
            if before != 0 && self.finger_axes == 0 {
                add(ScrollSample::Pixels([0., 0.], TouchPhase::Ended));
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ScrollAxis::*;
    use ScrollSample::*;
    use TouchPhase::*;

    fn take(state: &mut NativeScroll, shift: bool) -> Vec<ScrollSample> {
        let samples = state.finish(shift, 3.).into_iter().flatten().collect();
        assert!(!state.has_pending_frame());
        samples
    }

    #[test]
    fn ordinary_motion_and_button_frames_do_not_enter_scroll_dispatch() {
        let mut s = NativeScroll::default();
        assert!(!s.has_pending_frame());
        s.source(true);
        assert!(s.has_pending_frame());
        s.pixels(Vertical, 1.);
        take(&mut s, false);
        assert!(!s.has_pending_frame());
        s.stop(Vertical);
        assert!(s.has_pending_frame());
        assert_eq!(take(&mut s, false), [Pixels([0., 0.], Ended)]);
    }

    #[test]
    fn late_source_uses_one_native_pixel_vector_without_scaling() {
        let mut s = NativeScroll::default();
        s.pixels(Horizontal, 1.25);
        s.pixels(Vertical, -2.5);
        s.source(true);
        assert_eq!(take(&mut s, false), [Pixels([-1.25, 2.5], Started)]);
        s.pixels(Vertical, -1.0);
        assert_eq!(take(&mut s, false), [Pixels([0., 1.], Moved)]);
        s.stop(Horizontal);
        assert!(take(&mut s, false).is_empty());
        s.stop(Vertical);
        assert_eq!(take(&mut s, false), [Pixels([0., 0.], Ended)]);
        s.source(true);
        s.pixels(Vertical, 0.25);
        assert_eq!(take(&mut s, false), [Pixels([0., -0.25], Started)]);
    }

    #[test]
    fn value120_and_raw_pixels_are_not_counted_twice() {
        let mut s = NativeScroll::default();
        s.pixels(Vertical, -15.);
        s.detents(Vertical, -0.25);
        s.source(false);
        assert_eq!(take(&mut s, false), [Lines([0., 0.75])]);
        s.detents(Horizontal, 0.125);
        s.pixels(Horizontal, 8.);
        assert_eq!(take(&mut s, false), [Lines([-0.375, 0.])]);
    }

    #[test]
    fn unknown_or_wheel_source_with_no_detents_keeps_continuous_value() {
        let mut s = NativeScroll::default();
        s.source(false);
        s.pixels(Vertical, -4.);
        assert_eq!(take(&mut s, false), [Pixels([0., 4.], Moved)]);
        s.pixels(Vertical, 1.5);
        assert_eq!(take(&mut s, false), [Pixels([0., -1.5], Moved)]);
        s.stop(Vertical);
        assert!(take(&mut s, false).is_empty());
    }

    #[test]
    fn two_axes_can_end_separately_and_shift_keeps_horizontal_motion() {
        let mut s = NativeScroll::default();
        s.source(true);
        s.pixels(Horizontal, 0.5);
        s.pixels(Vertical, 2.);
        assert_eq!(take(&mut s, true), [Pixels([-2.5, 0.], Started)]);
        s.stop(Horizontal);
        s.pixels(Vertical, 1.);
        assert_eq!(take(&mut s, true), [Pixels([-1., 0.], Moved)]);
        s.stop(Vertical);
        assert_eq!(take(&mut s, true), [Pixels([0., 0.], Ended)]);
    }

    #[test]
    fn mixed_axes_preserve_pixels_not_two_units_or_dropped_axis() {
        let mut s = NativeScroll::default();
        s.detents(Vertical, 0.5);
        s.pixels(Vertical, 5.);
        s.pixels(Horizontal, 1.25);
        assert_eq!(take(&mut s, false), [Pixels([-1.25, -5.], Moved)]);
    }

    #[test]
    fn focus_reset_and_device_switch_do_not_carry_old_motion() {
        let mut s = NativeScroll::default();
        s.source(true);
        s.pixels(Vertical, 2.);
        take(&mut s, false);
        s.detents(Vertical, 1.);
        s.pixels(Vertical, 8.);
        assert_eq!(
            take(&mut s, false),
            [Pixels([0., 0.], Ended), Lines([0., -3.])]
        );
        s.source(true);
        s.pixels(Vertical, 1.);
        s.reset();
        assert!(take(&mut s, false).is_empty());
        s.source(true);
        s.pixels(Vertical, -1.);
        s.stop(Vertical);
        assert_eq!(
            take(&mut s, false),
            [Pixels([0., 1.], Started), Pixels([0., 0.], Ended)]
        );
    }
}
