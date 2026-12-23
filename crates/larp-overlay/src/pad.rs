//! A controller's buttons as small pictures, the way a PlayStation or an Xbox
//! pad prints them: what a remapped action is on.
//!
//! Buttons are numbered as remapping counts them: Cross / A, Circle / B,
//! Square / X, Triangle / Y, L1, R1, L2, R2, L3, R3, the D-pad's up, down, left
//! and right, Options / Menu and the touchpad click / View.

use crate::text::{baseline, measure, Face, TextStyle};
use crate::{Canvas, Point, Rect, Rgb};

/// How many buttons there are to draw.
pub const BUTTONS: u8 = 16;

/// Which controller's pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadLook {
    PlayStation,
    Xbox,
}

const DARK: Rgb = Rgb([0x1B, 0x1B, 0x21]);
const RIM: Rgb = Rgb([0x5A, 0x5A, 0x66]);
const LIGHT: Rgb = Rgb([0xF2, 0xF2, 0xF5]);
const FAINT: Rgb = Rgb([0x6A, 0x6A, 0x76]);
/// The D-pad's arms not pressed.
const DIM: Rgb = Rgb([0x3E, 0x3E, 0x48]);

/// The D-pad arm of `button` (10 to 13: up, down, left, right) as an arrow
/// from the middle out, for a pad `r` across each way: corners around the
/// middle.
pub fn arrow(button: u8, r: f32) -> [[f32; 2]; 7] {
    // Along it, and across it.
    let (along, across) = match button {
        10 => ([0.0, -1.0], [1.0, 0.0]),
        11 => ([0.0, 1.0], [-1.0, 0.0]),
        12 => ([-1.0, 0.0], [0.0, -1.0]),
        _ => ([1.0, 0.0], [0.0, 1.0]),
    };
    let (shaft, head, base, tip) = (r * 0.2, r * 0.42, r * 0.3, r * 0.8);
    [[-r * 0.14, -shaft], [base, -shaft], [base, -head], [tip, 0.0], [base, head], [base, shaft], [-r * 0.14, shaft]]
        .map(|[t, s]| [along[0] * t + across[0] * s, along[1] * t + across[1] * s])
}

/// The four face buttons' own colours.
fn face_colour(button: u8, look: PadLook) -> Rgb {
    match (look, button) {
        (PadLook::PlayStation, 0) => Rgb([0x7C, 0xB2, 0xF0]),
        (PadLook::PlayStation, 1) => Rgb([0xF0, 0x6A, 0x78]),
        (PadLook::PlayStation, 2) => Rgb([0xE0, 0x96, 0xD8]),
        (PadLook::PlayStation, _) => Rgb([0x52, 0xD1, 0xA8]),
        (PadLook::Xbox, 0) => Rgb([0x6C, 0xC2, 0x4A]),
        (PadLook::Xbox, 1) => Rgb([0xF0, 0x55, 0x4A]),
        (PadLook::Xbox, 2) => Rgb([0x4A, 0x96, 0xF0]),
        (PadLook::Xbox, _) => Rgb([0xF2, 0xC2, 0x3A]),
    }
}

/// What is written on a button that has a name, not a symbol.
pub fn word(button: u8, look: PadLook) -> &'static str {
    let ps = look == PadLook::PlayStation;
    match button {
        0 => if ps { "Cross" } else { "A" },
        1 => if ps { "Circle" } else { "B" },
        2 => if ps { "Square" } else { "X" },
        3 => if ps { "Triangle" } else { "Y" },
        4 => if ps { "L1" } else { "LB" },
        5 => if ps { "R1" } else { "RB" },
        6 => if ps { "L2" } else { "LT" },
        7 => if ps { "R2" } else { "RT" },
        8 => if ps { "L3" } else { "LS" },
        9 => if ps { "R3" } else { "RS" },
        10 => "D-pad up",
        11 => "D-pad down",
        12 => "D-pad left",
        13 => "D-pad right",
        14 => if ps { "Options" } else { "Menu" },
        _ => if ps { "Touchpad" } else { "View" },
    }
}

/// How wide a button's picture `size` high is.
pub fn width(button: u8, look: PadLook, size: f32) -> f32 {
    match (button, look) {
        (4..=7, _) => size * 1.45,
        (15, PadLook::PlayStation) => size * 1.6,
        (14, PadLook::PlayStation) => size * 1.2,
        _ => size,
    }
}

/// How wide `buttons` are side by side, `gap` apart.
pub fn row_width(buttons: &[u8], look: PadLook, size: f32, gap: f32) -> f32 {
    let all: f32 = buttons.iter().map(|&b| width(b, look, size)).sum();
    all + gap * buttons.len().saturating_sub(1) as f32
}

/// Draws `button` `size` high with its left end at `x`, its middle at `mid`;
/// returns its width.
pub fn draw(c: &mut Canvas, x: f32, mid: f32, size: f32, button: u8, look: PadLook) -> f32 {
    let w = width(button, look, size);
    let centre = Point::new(x + w / 2.0, mid);
    let r = size / 2.0;
    let stroke = (size * 0.11).max(1.2);
    let badge = |c: &mut Canvas, rect: Rect, radius: f32| {
        c.rounded(rect, radius, RIM);
        let inset = (size * 0.06).max(1.0);
        let inner = Rect::new(rect.x + inset, rect.y + inset, rect.width - inset * 2.0, rect.height - inset * 2.0);
        c.rounded(inner, (radius - inset).max(0.0), DARK);
    };
    let round = Rect::new(centre.x - r, mid - r, size, size);
    let label = |c: &mut Canvas, text: &str, height: f32, colour: Rgb| {
        let style = TextStyle::new(Face::Bold, height);
        let left = centre.x - measure(text, style) / 2.0;
        c.text(Point::new(left, baseline(mid, style)), text, style, colour);
    };
    match button {
        0..=3 => {
            badge(c, round, r);
            let ink = face_colour(button, look);
            if look == PadLook::Xbox {
                label(c, word(button, look), size * 0.62, ink);
                return w;
            }
            let o = r * 0.47;
            match button {
                0 => {
                    c.line(&[Point::new(centre.x - o, mid - o), Point::new(centre.x + o, mid + o)], stroke, ink);
                    c.line(&[Point::new(centre.x - o, mid + o), Point::new(centre.x + o, mid - o)], stroke, ink);
                }
                1 => {
                    let ring = Rect::new(centre.x - o * 1.1, mid - o * 1.1, o * 2.2, o * 2.2);
                    c.outline(ring, o * 1.1, stroke, ink);
                }
                2 => {
                    let square = Rect::new(centre.x - o, mid - o, o * 2.0, o * 2.0);
                    c.outline(square, size * 0.04, stroke, ink);
                }
                _ => {
                    let (top, low, half) = (mid - o * 1.15, mid + o * 0.8, o * 1.15);
                    let corners = [
                        Point::new(centre.x, top),
                        Point::new(centre.x + half, low),
                        Point::new(centre.x - half, low),
                        Point::new(centre.x, top),
                    ];
                    c.line(&corners, stroke, ink);
                }
            }
        }
        4..=7 => {
            // Bumpers flat, triggers with a rounder top.
            let rect = Rect::new(x, mid - r * 0.8, w, r * 1.6);
            badge(c, rect, if button >= 6 { r * 0.75 } else { r * 0.4 });
            label(c, word(button, look), size * 0.44, LIGHT);
        }
        8 | 9 => {
            badge(c, round, r);
            let ring = Rect::new(centre.x - r * 0.72, mid - r * 0.72, r * 1.44, r * 1.44);
            c.outline(ring, r * 0.72, (size * 0.05).max(1.0), FAINT);
            label(c, word(button, look), size * 0.4, LIGHT);
        }
        10..=13 => {
            badge(c, round, r);
            // The other arms small and dim, the one pressed a bright arrow
            // out to the rim: up, down, left and right tell apart at a glance.
            let (arm, long) = (r * 0.28, r * 0.6);
            for (which, rect) in [
                (10, Rect::new(centre.x - arm / 2.0, mid - long, arm, long)),
                (11, Rect::new(centre.x - arm / 2.0, mid, arm, long)),
                (12, Rect::new(centre.x - long, mid - arm / 2.0, long, arm)),
                (13, Rect::new(centre.x, mid - arm / 2.0, long, arm)),
            ] {
                if which != button {
                    c.rounded(rect, arm * 0.3, DIM);
                }
            }
            let arrow: Vec<Point> = arrow(button, r).iter().map(|&[x, y]| Point::new(centre.x + x, mid + y)).collect();
            c.polygon(&arrow, LIGHT);
        }
        14 => {
            let rect = if look == PadLook::PlayStation { Rect::new(x, mid - r * 0.72, w, r * 1.44) } else { round };
            badge(c, rect, if look == PadLook::PlayStation { r * 0.72 } else { r });
            let (half, gap) = (r * 0.42, r * 0.26);
            for n in [-1.0, 0.0, 1.0] {
                let y = mid + n * gap;
                c.line(&[Point::new(centre.x - half, y), Point::new(centre.x + half, y)], (size * 0.08).max(1.0), LIGHT);
            }
        }
        _ => {
            if look == PadLook::PlayStation {
                // The touchpad, wide and flat.
                let rect = Rect::new(x, mid - r * 0.78, w, r * 1.56);
                badge(c, rect, r * 0.3);
                let pad = Rect::new(x + w * 0.18, mid - r * 0.42, w * 0.64, r * 0.84);
                c.outline(pad, r * 0.16, (size * 0.07).max(1.0), LIGHT);
            } else {
                // View: two windows, one over the other.
                badge(c, round, r);
                let s = r * 0.62;
                let back = Rect::new(centre.x - s * 0.8, mid - s * 0.8, s * 1.1, s * 1.1);
                let front = Rect::new(centre.x - s * 0.3, mid - s * 0.3, s * 1.1, s * 1.1);
                let line = (size * 0.07).max(1.0);
                c.outline(back, s * 0.15, line, LIGHT);
                c.rounded(front, s * 0.15, DARK);
                c.outline(front, s * 0.15, line, LIGHT);
            }
        }
    }
    w
}

/// Draws `buttons` side by side, `gap` apart, from `x`; their whole width.
pub fn draw_row(c: &mut Canvas, x: f32, mid: f32, size: f32, gap: f32, buttons: &[u8], look: PadLook) -> f32 {
    let mut at = x;
    for (n, &button) in buttons.iter().enumerate() {
        if n > 0 {
            at += gap;
        }
        at += draw(c, at, mid, size, button.min(BUTTONS - 1), look);
    }
    at - x
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    #[test]
    fn every_button_draws_inside_its_width_on_both_pads() {
        for look in [PadLook::PlayStation, PadLook::Xbox] {
            for button in 0..BUTTONS {
                let size = 22.0;
                let w = width(button, look, size);
                let mut c = Canvas::new(Size::new(w + 20.0, size + 20.0), 1.0, Rgb([0, 0, 0]));
                assert_eq!(draw(&mut c, 10.0, 10.0 + size / 2.0, size, button, look), w);
                let picture = c.finish(0.0);
                let lit = |x: u32, y: u32| picture.pixels[(y * picture.width + x) as usize] != [0, 0, 0];
                assert!((0..picture.height).any(|y| (0..picture.width).any(|x| lit(x, y))), "{look:?} {button}");
                for y in 0..picture.height {
                    for x in (0..8).chain(picture.width - 8..picture.width) {
                        assert!(!lit(x, y), "{look:?} {button} drew outside at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_row_is_its_buttons_and_the_gaps_between() {
        let row = [0, 4, 15];
        let gap = 4.0;
        let expected = width(0, PadLook::PlayStation, 20.0) + width(4, PadLook::PlayStation, 20.0)
            + width(15, PadLook::PlayStation, 20.0) + gap * 2.0;
        assert_eq!(row_width(&row, PadLook::PlayStation, 20.0, gap), expected);
        assert_eq!(row_width(&[], PadLook::Xbox, 20.0, gap), 0.0);
        assert_eq!(word(0, PadLook::Xbox), "A");
        assert_eq!(word(15, PadLook::PlayStation), "Touchpad");
    }
}
