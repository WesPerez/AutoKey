//! Evidence and limits for recovery when no floor supports the marker.
//! A possible contact is never a standing position or an arrival.
use super::*;
use plan::{Rope, Shelf};

const CONTACT_SETTLE: Duration = Duration::from_millis(550);
pub(super) const LANDING_SETTLE: Duration = Duration::from_millis(160);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Contact {
    Rope(Rope),
    Ledge { shelf: Shelf, key: u16 },
}
impl Contact {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Rope(_) => "hanging_rope",
            Self::Ledge { .. } => "ledge_inward",
        }
    }

    pub(super) fn detect(scene: &Scene, p: Point, q: Point) -> Option<Self> {
        let t = &scene.terrain;
        if scene.tracked || !t.anchored || !t.dark || t.on(q).is_none() || t.footing(p).is_some() {
            return None;
        }
        let radius = scene.clearance();
        let mut edges = t
            .shelves
            .iter()
            .filter(|s| s.y.abs_diff(p.1) <= 2 && s.margin(p.0) >= -radius);
        let Some(&shelf) = edges.next() else {
            return t.hanging_rope(p).map(Self::Rope);
        };
        // A short inward tap is justified only for a single, wide ledge.
        // Do not guess between two ledges, a strand and a ledge, or a
        // visible destination and a marker about to obscure it.
        if edges.next().is_some()
            || shelf.r - shelf.l < 3 * radius
            || (p.0.abs_diff(q.0) <= 2 * radius as u32 && p.1.abs_diff(q.1) <= 4)
            || t.ropes.iter().any(|r| {
                r.x.abs_diff(p.0) <= 4 && t.shelves[r.upper].y <= p.1 && p.1 <= t.shelves[r.lower].y
            })
        {
            return None;
        }
        let key = if p.0 < shelf.l {
            keys::RIGHT
        } else {
            keys::LEFT
        };
        Some(Self::Ledge { shelf, key })
    }

    pub(super) fn rope(self) -> Option<Rope> {
        match self {
            Self::Rope(r) => Some(r),
            Self::Ledge { .. } => None,
        }
    }
    fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Rope(a), Self::Rope(b)) => {
                a.upper == b.upper && a.lower == b.lower && a.x.abs_diff(b.x) <= 1
            }
            _ => self == other,
        }
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    rope_exits: Vec<Move>,
    ledge: bool,
}
impl Recovery {
    pub(super) fn take(
        &mut self,
        contact: Contact,
        scene: &Scene,
        options: Options,
        failures: &[Move],
    ) -> Result<Move> {
        match contact {
            Contact::Rope(r) => {
                let step = scene
                    .rope_exit(
                        r,
                        failures,
                        options.jump.is_some(),
                        options.rope,
                        &self.rope_exits,
                    )
                    .context(RouteExhausted("挂绳后没有可用的脱困方向，已松键"))?;
                self.rope_exits.push(step);
                Ok(step)
            }
            Contact::Ledge { shelf, key } => {
                ensure!(
                    !self.ledge,
                    RouteExhausted("向平台内侧短移后仍未确认落点，已松键")
                );
                self.ledge = true;
                let x = if key == keys::RIGHT {
                    shelf.l + 3
                } else {
                    shelf.r - 3
                };
                Ok(Move {
                    action: Action::Walk(key),
                    to: (x, shelf.y),
                })
            }
        }
    }
}

// A moving dot may cross the same column as a rope. Require a sustained
// stop in multiple fresh, unambiguous frames before allowing any recovery.
pub(super) struct Rest {
    first: Scene,
    contact: Contact,
    since: Instant,
    last: Instant,
    samples: u32,
}
impl Rest {
    pub(super) fn observe(rest: &mut Option<Self>, scene: &Scene, now: Instant) -> Option<Contact> {
        let prev = rest.take();
        let (p, q) = scene.pair()?;
        let contact = Contact::detect(scene, p, q)?;
        let mut sample = prev
            .filter(|old| {
                now.duration_since(old.last) < Duration::from_millis(500)
                    && old.first.frame == scene.frame
                    && old.contact.same(contact)
                    && old.first.pair().is_some_and(|(at, goal)| {
                        at.0.abs_diff(p.0) <= 1 && at.1.abs_diff(p.1) <= 1 && near(q, goal)
                    })
                    && scene.terrain.consistent_with(&old.first.terrain)
            })
            .unwrap_or_else(|| Self {
                first: scene.clone(),
                contact,
                since: now,
                last: now,
                samples: 0,
            });
        sample.last = now;
        sample.samples += 1;
        let ready = sample.samples >= 3 && now.duration_since(sample.since) >= CONTACT_SETTLE;
        *rest = Some(sample);
        ready.then_some(contact)
    }
}

// No output in this state machine. Classify each new observation before
// deciding whether the normal route planner may use the current position.
#[derive(Debug, PartialEq)]
pub(super) enum Footing {
    Grounded,
    Waiting { first: bool, sampling: bool },
    Contact(Contact),
}

#[derive(Default)]
pub(super) struct Observation {
    since: Option<Instant>,
    handoff: Option<(Instant, Point)>,
    rest: Option<Rest>,
    landing: Option<(usize, i32, Landing)>,
}
impl Observation {
    pub(super) fn released(now: Instant) -> Self {
        Self {
            since: Some(now),
            ..Default::default()
        }
    }

    // Waiting for another task to release the output gate consumes no
    // observation time. A gap in fresh frames still resets Rest's samples.
    pub(super) fn acquired(&mut self, now: Instant) {
        self.since = Some(now);
        self.landing = None;
    }

    // Before the first pulse the previous action can still carry the
    // player across several floors. Keep the normal no-progress timeout
    // and an independent hard limit even if the player never stops.
    pub(super) fn handoff(now: Instant, p: Point) -> Self {
        Self {
            handoff: Some((now, p)),
            ..Self::released(now)
        }
    }

    pub(super) fn observe(
        &mut self,
        scene: &Scene,
        p: Point,
        active: bool,
        now: Instant,
    ) -> Result<Footing> {
        let timed_out = self
            .since
            .is_some_and(|start| now.duration_since(start) >= Duration::from_millis(1500));
        if let Some((start, last)) = &mut self.handoff {
            if timed_out || now.duration_since(*start) >= Duration::from_secs(4) {
                return Err(HandoffTimeout.into());
            }
            if p.0.abs_diff(last.0) >= 3 || p.1.abs_diff(last.1) >= 3 {
                self.since = Some(now);
                *last = p;
            }
            if [keys::LEFT, keys::RIGHT, keys::UP, keys::DOWN]
                .into_iter()
                .any(crate::release_recovery::passed_input_is_held)
            {
                self.landing = None;
                self.rest = None;
                return Ok(Footing::Waiting {
                    first: false,
                    sampling: true,
                });
            }
        } else if active && timed_out {
            return Err(RouteExhausted("未确认落脚点，已松键").into());
        }
        let Some(row) = scene.terrain.footing(p) else {
            self.landing = None;
            let first = self.since.is_none();
            self.since.get_or_insert(now);
            if let Some(contact) = Rest::observe(&mut self.rest, scene, now) {
                return Ok(Footing::Contact(contact));
            }
            return Ok(Footing::Waiting {
                first,
                sampling: self.rest.is_some(),
            });
        };
        self.rest = None;
        if self.since.is_some() {
            // One frame touching a floor, or sliding past it, is not a landing.
            let check = self
                .landing
                .take()
                .filter(|(prior, x, _)| *prior == row && x.abs_diff(p.0) <= 1);
            let mut landing = check.unwrap_or_else(|| (row, p.0, Landing::at(p.1, now)));
            landing.2.observe(p.1, false, now);
            if !landing.2.ready(now) {
                self.landing = Some(landing);
                return Ok(Footing::Waiting {
                    first: false,
                    sampling: true,
                });
            }
        }
        *self = Self::default();
        Ok(Footing::Grounded)
    }
}

// Do not count a sequence of small advances as being at rest. The most
// advanced height is allowed to jitter back by one pixel, but any further
// progress restarts the full observation interval.
pub(super) struct Landing {
    height: i32,
    since: Instant,
    confirmations: u32,
}
impl Landing {
    pub(super) fn at(height: i32, since: Instant) -> Self {
        Self {
            height,
            since,
            confirmations: 0,
        }
    }
    pub(super) fn observe(&mut self, y: i32, rising: bool, now: Instant) {
        let advancing = if rising {
            y < self.height
        } else {
            y > self.height
        };
        if advancing || self.height.abs_diff(y) > 1 {
            *self = Self::at(y, now);
        } else {
            self.confirmations += 1;
        }
    }
    pub(super) fn ready(&self, now: Instant) -> bool {
        self.confirmations >= 2 && now.duration_since(self.since) >= LANDING_SETTLE
    }

    // A short pause on the approach side of a rope endpoint is weaker
    // evidence than reaching its height. Keep holding the existing key,
    // without extending the action deadline or issuing a second jump.
    pub(super) fn reached(&self, step: Move, now: Instant) -> bool {
        let short = match step.action {
            Action::Climb | Action::Ascend => self.height - step.to.1,
            Action::Descend => step.to.1 - self.height,
            _ => 0,
        };
        self.ready(now)
            && (!(2..=3).contains(&short) || now.duration_since(self.since) >= CONTACT_SETTLE)
    }
}
