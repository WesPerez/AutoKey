use super::{Point, Rect, RgbaImage, Shelf, Terrain};

// All dimensions are in reference minimap pixels. The rendered floor is
// six pixels below the marker centre. Two levels may differ by just one
// pixel in height, so preserve their separate ends and the space between.
struct CompactMap {
    width: i32,
    height: i32,
    floor: i32,
    portals: &'static [Point],
    ledges: &'static [(i32, i32, i32)],
    style: Style,
}
enum Style {
    BlueFloor,
    BrownFloor,
    VioletEnds,
}
const COMPACT_MAPS: [CompactMap; 3] = [
    CompactMap {
        width: 189,
        height: 77,
        floor: 69,
        portals: &[(7, 62), (183, 62)],
        ledges: &[
            (53, 68, 33),
            (97, 129, 33),
            (18, 45, 39),
            (80, 142, 43),
            (153, 179, 44),
            (52, 68, 45),
            (26, 61, 56),
            (71, 133, 56),
            (144, 172, 56),
        ],
        style: Style::BrownFloor,
    },
    CompactMap {
        width: 189,
        height: 95,
        floor: 87,
        portals: &[(6, 81), (181, 81), (173, 33)],
        ledges: &[
            (165, 181, 39),
            (88, 125, 51),
            (137, 161, 52),
            (51, 74, 53),
            (17, 44, 58),
            (76, 97, 63),
            (110, 156, 63),
            (158, 174, 69),
            (89, 150, 74),
            (20, 82, 75),
        ],
        style: Style::BlueFloor,
    },
    CompactMap {
        width: 192,
        height: 95,
        floor: 86,
        portals: &[(6, 79), (184, 59), (110, 37)],
        ledges: &[
            (101, 121, 43),
            (41, 68, 56),
            (82, 110, 58),
            (120, 163, 61),
            (33, 68, 66),
            (170, 187, 66),
            (92, 112, 68),
            (20, 63, 76),
            (120, 163, 76),
            (68, 96, 77),
        ],
        style: Style::VioletEnds,
    },
];

impl CompactMap {
    fn detect(
        &self,
        im: &RgbaImage,
        [ox, oy, w, h]: Rect,
        markers: [Option<Point>; 2],
    ) -> Option<Terrain> {
        let sx = w as f32 / self.width as f32;
        let sy = h as f32 / self.height as f32;
        if !(160..=660).contains(&w) || (sx - sy).abs() > 0.045 {
            return None;
        }
        let x = |u: i32| (u as f32 * sx).round() as i32;
        let y = |v: i32| (v as f32 * sy).round() as i32;
        let pixel = |u: i32, v: i32| im[(ox + u as u32, oy + v as u32)].0;
        // Allow one obscured portal only when the actual marker covers it.
        let covered = |u, v, r| {
            markers
                .iter()
                .flatten()
                .any(|&(a, b)| a.abs_diff(x(u)) <= x(r) as u32 && b.abs_diff(y(v)) <= y(r) as u32)
        };
        let mut portals = 0;
        for &(u, v) in self.portals {
            let hits = (u - 5..=u + 5)
                .flat_map(|a| (v - 5..=v + 5).map(move |b| (a, b)))
                .filter(|&(a, b)| {
                    let [r, g, b, _] = pixel(x(a), y(b));
                    g > 102 && g.saturating_sub(r) > 20 && g.saturating_sub(b) > 45
                })
                .count();
            if (12..=95).contains(&hits) {
                portals += 1;
            } else if !covered(u, v, 10) {
                return None;
            }
        }
        if portals + 1 < self.portals.len() {
            return None;
        }
        // Independent of the portals, require a long line with a dark
        // lower edge, not a single coloured pixel near the bottom border.
        let baseline = (y(self.floor - 1)..=y(self.floor + 1)).find(|&v| {
            (4..self.width - 4)
                .filter(|&u| {
                    let [r, g, b, _] = pixel(x(u), v);
                    let line = match self.style {
                        Style::BlueFloor => {
                            g >= 65 && g.saturating_sub(r) >= 14 && b.saturating_add(12) >= g
                        }
                        Style::BrownFloor => {
                            (32..=88).contains(&g)
                                && r.saturating_sub(g) >= 8
                                && g.saturating_add(6) >= b
                        }
                        Style::VioletEnds => {
                            (45..=125).contains(&g) && r.abs_diff(g) < 14 && b.abs_diff(g) < 28
                        }
                    };
                    line && pixel(x(u), v + 1)[1].saturating_add(12) < g
                })
                .count()
                >= 125
        })?;
        let offset = baseline - y(self.floor);
        let mut shelves = Vec::with_capacity(self.ledges.len() + 1);
        for &(l, r, base) in self.ledges {
            let band = y(base - 1) + offset..=y(base + 2) + offset;
            let verified = match self.style {
                Style::BlueFloor | Style::BrownFloor => {
                    let hits = (l..=r)
                        .filter(|&u| {
                            band.clone().any(|v| {
                                let [r, g, b, _] = pixel(x(u), v);
                                r >= 48
                                    && g >= 38
                                    && r.saturating_sub(b) >= 10
                                    && g.saturating_add(4) >= b
                                    && r.saturating_add(6) >= g
                            })
                        })
                        .count();
                    hits * 100 >= (r - l + 1) as usize * 35
                }
                Style::VioletEnds => {
                    // The rightmost short ledge ends below a portal at
                    // the border. Its inner tip and portal are both visible.
                    [l, r].into_iter().all(|u| {
                        u == self.width - 5
                            || covered(u, base, 5)
                            || (x(u - 2)..=x(u + 2)).any(|a| {
                                band.clone().any(|v| {
                                    let [r, g, b, _] = pixel(a, v);
                                    (45..=155).contains(&r)
                                        && r.saturating_sub(g) >= 4
                                        && b.saturating_sub(r) >= 14
                                })
                            })
                    })
                }
            };
            if !verified {
                return None;
            }
            shelves.push(Shelf {
                l: x(l),
                r: x(r),
                y: y(base - 6) + offset,
            });
        }
        shelves.push(Shelf {
            l: x(3),
            r: x(self.width - 4),
            y: baseline - y(6),
        });
        // Background lines between platforms do not prove a climbable rope.
        Some(Terrain {
            shelves,
            ropes: Vec::new(),
            dark: true,
            anchored: true,
            // Yellow rim and diamond overlap at up to eight native pixels.
            marker_overlap: x(8),
        })
    }
}

impl Terrain {
    pub(in crate::navigation) fn compact(
        im: &RgbaImage,
        frame: Rect,
        markers: [Option<Point>; 2],
    ) -> Option<Self> {
        COMPACT_MAPS
            .iter()
            .find_map(|map| map.detect(im, frame, markers))
    }
}
