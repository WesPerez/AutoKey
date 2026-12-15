//! Optional landmark registration for the native and resized views of the workshop.
//! Coordinates are relative to the annotated reference frame, never screen positions.
use super::{
    plan::{Rope, Shelf, Terrain},
    vision::{Point, Rect},
};
use image::RgbaImage;
impl Terrain {
    pub(super) fn registered(
        im: &RgbaImage,
        [ox, oy, w, h]: Rect,
        markers: [Option<Point>; 2],
    ) -> Option<Self> {
        if !(245..=660).contains(&w) || !(103..=280).contains(&h) {
            return None;
        }
        let sx = w as f32 / 414.;
        let sy = h as f32 / 175.;
        if (sx - sy).abs() > 0.08 {
            return None;
        }
        let pixel = |x: i32, y: i32| im[(ox + x as u32, oy + y as u32)].0;
        let mut dx = 0.;
        let mut dy = 0.;
        let mut count = 0;
        for (u, v) in [(20, 139), (180, 38), (392, 139)] {
            let (cx, cy) = (u as f32 * sx, v as f32 * sy);
            // A marker passing directly over a portal obscures its green pixels.
            // Only skip that particular landmark, never an unexplained absence.
            if markers.iter().flatten().any(|&(x, y)| {
                ((x as f32 - cx) / sx).powi(2) + ((y as f32 - cy) / sy).powi(2) <= 22. * 22.
            }) {
                continue;
            }
            let radius = (14. * sx).round() as i32;
            let mut n = 0;
            let mut xs = 0;
            let mut ys = 0;
            for i in cx as i32 - radius..=cx as i32 + radius {
                for j in cy as i32 - radius..=cy as i32 + radius {
                    let [r, g, b, _] = pixel(i, j);
                    if g > 110 && g.saturating_sub(r) > 20 && g.saturating_sub(b) > 45 {
                        xs += i;
                        ys += j;
                        n += 1
                    }
                }
            }
            if !(130.0..=490.0).contains(&(n as f32 / (sx * sy))) {
                return None;
            }
            let (a, b) = (xs as f32 / n as f32 - cx, ys as f32 / n as f32 - cy);
            if a.abs() > (4.0 * sx).max(2.) || b.abs() > (4.0 * sy).max(2.) {
                return None;
            }
            dx += a;
            dy += b;
            count += 1;
        }
        if count < 2 {
            return None;
        }
        dx /= count as f32;
        dy /= count as f32;
        let x = |u: i32| (u as f32 * sx + dx).round() as i32;
        let y = |v: i32| (v as f32 * sy + dy).round() as i32;
        let mut shelves = Vec::new();
        let mut verified = 0;
        for (l, r, base) in [
            (157, 201, 56),
            (77, 148, 71),
            (218, 258, 76),
            (54, 143, 96),
            (185, 258, 100),
            (275, 371, 95),
            (54, 142, 124),
            (158, 275, 127),
            (300, 369, 126),
            (6, 405, 157),
        ] {
            let hits = (l..r)
                .filter(|&u| {
                    (-4..=4).any(|delta| {
                        let [a, b, c, _] = pixel(x(u), y(base + delta));
                        a > 27
                            && a.saturating_sub(c) > 6
                            && b.saturating_sub(c) > 4
                            && a >= b.saturating_sub(25)
                            && b < 165
                            && a < 180
                    })
                })
                .count();
            if hits * 100 >= (r - l) as usize * 68 {
                verified += 1;
            }
            shelves.push(Shelf {
                l: x(l),
                r: x(r),
                y: y(base - 15),
            });
        }
        if verified < 9 {
            return None;
        }
        let sum = |u, v| {
            let [r, g, b, _] = pixel(x(u), y(v));
            r as i32 + g as i32 + b as i32
        };
        let mut ropes = Vec::new();
        // Hanging strands ending well above the next platform are excluded.
        for (u, a, b, base, end) in [
            (91, 1, 3, 71, 95),
            (124, 3, 6, 96, 124),
            (78, 6, 9, 124, 157),
            (185, 7, 9, 127, 157),
            (248, 4, 7, 100, 127),
            (287, 5, 9, 95, 157),
            (341, 8, 9, 126, 157),
        ] {
            let votes = (u - 2..=u + 2)
                .map(|col| {
                    (base + 5..end - 8)
                        .filter(|&row| sum(col - 4, row).min(sum(col + 4, row)) - sum(col, row) > 5)
                        .count()
                })
                .max()
                .unwrap_or(0);
            let score = 42 + (votes * 54 / (end - base - 13) as usize) as u8;
            ropes.push(Rope {
                x: x(u),
                upper: a,
                lower: b,
                score,
            });
        }
        Some(Self {
            shelves,
            ropes,
            dark: true,
            anchored: true,
        })
    }
}
