//! Landmark registration for native and resized minimaps.
//! Coordinates are relative to the annotated reference frame, never screen positions.
use super::{
    plan::{Rope, Shelf, Terrain},
    vision::{Point, Rect},
};
use image::RgbaImage;

mod compact;

impl Terrain {
    // This layout has green-tinted ledges and a full-width floor. Require
    // both the portal pattern and independent ledge evidence before using it.
    pub(super) fn forest(
        im: &RgbaImage,
        [ox, oy, w, h]: Rect,
        markers: [Option<Point>; 2],
    ) -> Option<Self> {
        let sx = w as f32 / 170.;
        let sy = h as f32 / 110.;
        if !(155..=510).contains(&w) || (sx - sy).abs() > 0.045 {
            return None;
        }
        let x = |u: i32| (u as f32 * sx).round() as i32;
        let y = |v: i32| (v as f32 * sy).round() as i32;
        let pixel = |u, v| im[(ox + x(u) as u32, oy + y(v) as u32)].0;
        let mut portals = 0;
        for cx in [6, 164] {
            let count = (cx - 5..=cx + 5)
                .flat_map(|u| (85..=96).map(move |v| (u, v)))
                .filter(|&(u, v)| {
                    let [r, g, b, _] = pixel(u, v);
                    g > 105 && g.saturating_sub(r) > 20 && g.saturating_sub(b) > 45
                })
                .count();
            if (18..=105).contains(&count) {
                portals += 1;
            } else if !markers
                .iter()
                .flatten()
                .any(|&(px, py)| (px - x(cx)).abs() <= x(9) && (py - y(91)).abs() <= y(9))
            {
                return None;
            }
        }
        if portals == 0 {
            return None;
        }
        let mut shelves = Vec::new();
        for (left, right, base) in [
            (19, 38, 60),
            (44, 78, 58),
            (85, 114, 55),
            (119, 147, 55),
            (30, 72, 70),
            (77, 111, 68),
            (117, 159, 66),
            (11, 38, 84),
            (41, 99, 82),
            (100, 120, 77),
            (120, 160, 84),
        ] {
            let hits = (left..=right)
                .filter(|&u| {
                    (-1..=1).any(|d| {
                        let [r, g, b, _] = pixel(u, base + d);
                        g > 58 && g.saturating_sub(r) > 14 && g.saturating_add(6) > b
                    })
                })
                .count();
            if hits * 2 >= (right - left + 1) as usize {
                shelves.push(Shelf {
                    l: x(left),
                    r: x(right),
                    y: y(base - 6),
                });
            }
        }
        if shelves.len() < 8 {
            return None;
        }
        shelves.push(Shelf {
            l: x(4),
            r: x(166),
            y: y(91),
        });
        Some(Self {
            shelves,
            ropes: Vec::new(),
            dark: false,
            anchored: true,
            marker_overlap: 0,
        })
    }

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
            marker_overlap: 0,
        })
    }
}

impl Terrain {
    // Two green portals and violet ledges in the ruins. All coordinates
    // are relative to the detected border, including after ROI cropping.
    pub(super) fn ruins(
        im: &RgbaImage,
        [ox, oy, w, h]: Rect,
        markers: [Option<Point>; 2],
    ) -> Option<Self> {
        if !(165..=660).contains(&w) || !(60..=260).contains(&h) {
            return None;
        }
        let sx = w as f32 / 418.;
        let sy = h as f32 / 158.;
        if (sx - sy).abs() > 0.035 {
            return None;
        }
        let x = |u: i32| (u as f32 * sx).round() as i32;
        let y = |v: i32| (v as f32 * sy).round() as i32;
        let pixel = |u, v| im[(ox + x(u) as u32, oy + y(v) as u32)].0;
        let mut portals = 0;
        for u in [24, 394] {
            let hits = (u - 12..=u + 12)
                .flat_map(|a| (106..=130).map(move |b| (a, b)))
                .filter(|&(a, b)| {
                    let [r, g, b, _] = pixel(a, b);
                    g > 105 && g.saturating_sub(r) > 20 && g.saturating_sub(b) > 45
                })
                .count();
            if (95..=510).contains(&hits) {
                portals += 1
            } else if !markers
                .iter()
                .flatten()
                .any(|&(a, b)| (a - x(u)).abs() <= x(22) && (b - y(118)).abs() <= y(22))
            {
                return None;
            }
        }
        if portals == 0 {
            return None;
        }
        let mut shelves = Vec::new();
        let mut weak = 0;
        for (l, r, base) in [
            (60, 162, 59),
            (178, 237, 64),
            (265, 346, 70),
            (65, 168, 84),
            (185, 244, 86),
            (265, 342, 95),
            (42, 166, 109),
            (180, 261, 109),
            (282, 386, 113),
            (7, 410, 135),
        ] {
            let hits = (l..r)
                .filter(|&u| {
                    (-3..=3).any(|d| {
                        let [a, b, c, _] = pixel(u, base + d);
                        c >= 80 && b >= 41 && a >= 47 && c.saturating_sub(a) > 6
                    })
                })
                .count();
            let minimum = match base {
                59 => 14,
                113 => 28,
                _ => 48,
            };
            if hits * 100 < (r - l) as usize * minimum {
                weak += 1;
                if weak > 1 || hits * 100 < (r - l) as usize * 8 {
                    return None;
                }
            }
            shelves.push(Shelf {
                l: x(l),
                r: x(r),
                y: y(base - 14),
            });
        }
        let mut ropes = Vec::new();
        for (u, upper, lower, start, end) in [
            (76, 0, 3, 62, 80),
            (153, 3, 6, 88, 105),
            (190, 4, 7, 89, 106),
            (247, 7, 9, 112, 132),
            (72, 6, 9, 112, 132),
            (232, 1, 4, 66, 82),
            (330, 2, 5, 73, 91),
            (274, 5, 9, 98, 123),
        ] {
            // Thin blue strands can be darker than the moving background.
            // Compare the green/red difference against both adjacent columns.
            let votes = (u - 2..=u + 2)
                .map(|col| {
                    (start..=end)
                        .filter(|&v| {
                            let chroma = |a| {
                                let [r, g, _, _] = pixel(a, v);
                                g as i32 - r as i32
                            };
                            let signal = 2 * chroma(col) - chroma(col - 4) - chroma(col + 4);
                            signal >= 7
                                || pixel(col, v)[1]
                                    .saturating_sub(pixel(col - 5, v)[1].max(pixel(col + 5, v)[1]))
                                    > 6
                        })
                        .count()
                })
                .max()
                .unwrap_or(0);
            let confidence = votes * 100 / (end - start + 1) as usize;
            if confidence >= 34 || (u == 190 && confidence >= 16) {
                ropes.push(Rope {
                    x: x(u),
                    upper,
                    lower,
                    score: (40 + confidence / 2) as u8,
                });
            }
        }
        Some(Self {
            shelves,
            ropes,
            dark: true,
            anchored: true,
            marker_overlap: 0,
        })
    }
}
