//! Evidence and limits for recovery when support is absent or disputed.
//! A possible contact is never a standing position or an arrival.
use super::*;
use plan::{Rope, Shelf};

const CONTACT_SETTLE: Duration = Duration::from_millis(550);
pub(super) const LANDING_SETTLE: Duration = Duration::from_millis(160);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Contact {
    Rope(Rope),
    Suspended {
        upper: Shelf,
        lower: Shelf,
        split: bool,
    },
    Ledge {
        shelf: Shelf,
        key: u16,
    },
}
impl Contact {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Rope(_) => "hanging_rope",
            Self::Suspended { split: true, .. } => "split_floor",
            Self::Suspended { .. } => "suspended_column",
            Self::Ledge { .. } => "ledge_inward",
        }
    }

    pub(super) fn detect(scene: &Scene, p: Point, q: Point) -> Option<Self> {
        Self::detect_with_edge(scene, p, q, 0)
    }

    // A failed lift can leave the marker one pixel beyond a visible lip. This
    // extra band is enabled only while that specific lift is being reviewed.
    pub(super) fn detect_with_edge(
        scene: &Scene,
        p: Point,
        q: Point,
        edge_extra: i32,
    ) -> Option<Self> {
        let t = &scene.terrain;
        if scene.tracked || !t.anchored || !t.dark || t.on(q).is_none() || t.footing(p).is_some() {
            return None;
        }
        let radius = scene.clearance();
        let mut edges = t
            .shelves
            .iter()
            .filter(|s| s.y.abs_diff(p.1) <= 2 && s.margin(p.0) >= -radius - edge_extra);
        let Some(&shelf) = edges.next() else {
            if let Some(r) = t.hanging_rope(p) {
                return Some(Self::Rope(r));
            }
            // A covered strand cannot be added to the route graph. Only
            // consider vertical holds between two clear, adjacent floors,
            // never in a disputed rope column or near a ledge.
            if t.ropes.iter().any(|r| r.x.abs_diff(p.0) <= 4) {
                return None;
            }
            // A split under the marker is a possible intermediate stop,
            // never a confirmed platform. Verify both neighbouring floors
            // using the same obstruction policy as the planner.
            let split = scene.split_floor(p);
            let column = t
                .shelves
                .iter()
                .copied()
                .filter(|s| s.y.abs_diff(p.1) > 2 && scene.blocks_column(*s, p.0));
            let upper = column.clone().filter(|s| s.y < p.1).max_by_key(|s| s.y)?;
            let lower = column.filter(|s| s.y > p.1).min_by_key(|s| s.y)?;
            // A real rope can sit two pixels inside one shelf lip while the
            // opposite shelf is well inside its interior. Keep rejecting 1 px
            // edge noise so suspended recovery never fires beside a drop lip.
            let clear_column = upper.margin(p.0) >= 2
                && lower.margin(p.0) >= 2
                && (upper.safe(p.0) || lower.safe(p.0));
            return (clear_column && lower.y - upper.y > 9).then_some(Self::Suspended {
                upper,
                lower,
                split,
            });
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
            Self::Ledge { .. } | Self::Suspended { .. } => None,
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

// A rope action that stopped without confirming its destination needs a
// vertical escape before ordinary navigation or independent keys can resume.
// Keep the shelves from the failed frame because the marker can cover the
// rope on the following retry frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FailedLiftPhase {
    Descend,
    Ascend,
    Exhausted,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FailedLift {
    pub(super) lift: Move,
    pub(super) upper: Option<Shelf>,
    pub(super) lower: Option<Shelf>,
    pub(super) phase: FailedLiftPhase,
}
impl FailedLift {
    pub(super) fn from_scene(scene: &Scene, from: Point, lift: Move) -> Self {
        let current = scene
            .terrain
            .footing(from)
            .or_else(|| scene.terrain.on(from))
            .map(|row| scene.terrain.shelves[row]);
        let target = scene
            .terrain
            .on(lift.to)
            .map(|row| scene.terrain.shelves[row]);
        let rope = scene.terrain.hanging_rope(from);
        let rope_upper = rope.map(|r| scene.terrain.shelves[r.upper]);
        let rope_lower = rope.map(|r| scene.terrain.shelves[r.lower]);
        let descending = lift.action == Action::Descend;
        Self {
            lift,
            upper: if descending {
                current.or(rope_upper)
            } else {
                target.or(rope_upper)
            },
            lower: if descending {
                target.or(rope_lower)
            } else {
                current.or(rope_lower)
            },
            phase: if descending {
                FailedLiftPhase::Ascend
            } else {
                FailedLiftPhase::Descend
            },
        }
    }

    pub(super) fn from_contact(scene: &Scene, from: Point, lift: Move, contact: Contact) -> Self {
        let mut failed = Self::from_scene(scene, from, lift);
        match contact {
            Contact::Suspended { upper, lower, .. } => {
                failed.upper = Some(upper);
                failed.lower = Some(lower);
            }
            Contact::Rope(rope) => {
                failed.upper = Some(scene.terrain.shelves[rope.upper]);
                failed.lower = Some(scene.terrain.shelves[rope.lower]);
            }
            Contact::Ledge { .. } => {}
        }
        failed
    }
}

// A drop followed by three stationary horizontal pulses contradicts the
// apparent support. Probe only the two ends of that verified column. Never
// register an inferred rope as an edge for normal route planning.
#[derive(Clone, Copy)]
pub(super) struct BlockedDrop {
    at: Point,
    // Keep the planned drop column. The observed marker can drift by one
    // pixel while the failed transition is being reviewed.
    column: i32,
    upper: Shelf,
    lower: Shelf,
}
impl BlockedDrop {
    pub(super) fn after_block(scene: &Scene, failures: &[Move]) -> Option<Self> {
        // Failed attempts to walk off a lip can intervene before the
        // horizontal controller reports no displacement. A different
        // vertical transition invalidates the original drop evidence.
        let failed = failures.iter().rev().find(|m| {
            matches!(
                m.action,
                Action::Climb
                    | Action::Ascend
                    | Action::Descend
                    | Action::JumpDown
                    | Action::Lift(_)
            )
        })?;
        if failed.action != Action::JumpDown {
            return None;
        }
        Self::detect(scene, *failed)
    }
    fn detect(scene: &Scene, failed: Move) -> Option<Self> {
        let (at, goal) = scene.pair()?;
        let t = &scene.terrain;
        if failed.action != Action::JumpDown
            || scene.tracked
            || !t.dark
            || !t.anchored
            || t.on(goal).is_none()
            || failed.to.0.abs_diff(at.0) > 2
        {
            return None;
        }
        let row = t.footing(at)?;
        let upper = t.shelves[row];
        let (below, lower) = t.below(row, at.0)?;
        (upper.safe(failed.to.0)
            && lower.safe(failed.to.0)
            && t.on(failed.to) == Some(below)
            && t.descent(at, failed.to).is_none())
        .then_some(Self {
            at,
            column: failed.to.0,
            upper,
            lower,
        })
    }

    pub(super) fn contact(pending: &mut Option<Self>, scene: &Scene) -> Result<Option<Contact>> {
        let Some(review) = *pending else {
            return Ok(None);
        };
        let (at, _) = scene.pair().context(SceneLost("脱困前标记丢失"))?;
        if at.0.abs_diff(review.at.0) > 1 || at.1.abs_diff(review.at.1) > 1 {
            *pending = None;
            return Ok(None);
        }
        let target = (review.column, review.lower.y);
        let fresh = Self::detect(
            scene,
            Move {
                action: Action::JumpDown,
                to: target,
            },
        );
        ensure!(
            fresh.is_some_and(|v| v.upper == review.upper && v.lower == review.lower),
            SceneLost("脱困前未能复核上下平台")
        );
        Ok(Some(Contact::Suspended {
            upper: review.upper,
            lower: review.lower,
            split: false,
        }))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Recovery {
    exits: Vec<Move>,
    ledge: bool,
}
impl Recovery {
    pub(super) fn failed_lift(
        &mut self,
        failed: &FailedLift,
        contact: Contact,
        scene: &Scene,
        options: Options,
        failures: &[Move],
    ) -> Result<Move> {
        let Some(upper) = failed.upper else {
            return Err(RouteExhausted("绳索上方平台无法确认，已松键").into());
        };
        let Some(lower) = failed.lower else {
            return Err(RouteExhausted("绳索下方平台无法确认，已松键").into());
        };
        let x = failed.lift.to.0;
        let step = match failed.phase {
            FailedLiftPhase::Descend => Move {
                action: Action::Descend,
                to: (x, lower.y),
            },
            FailedLiftPhase::Ascend => Move {
                action: Action::Ascend,
                to: (x, upper.y),
            },
            FailedLiftPhase::Exhausted => {
                return self.take(contact, scene, options, failures);
            }
        };
        if !(step.attempts(failures) < Move::ROPE_LIMIT
            && scene.terrain.on(step.to).is_some()
            && !self.exits.iter().any(|old| old.same_passage(step)))
        {
            return self.take(contact, scene, options, failures);
        }
        Ok(step)
    }

    // Recovery proposes an exit before execution. Spend it only once its key
    // is actually sent so focus/input errors cannot silently skip a direction.
    pub(super) fn failed_lift_sent(&mut self, failed: &mut FailedLift, step: Move) {
        let next = match (failed.phase, step.action) {
            (FailedLiftPhase::Descend, Action::Descend) => Some(FailedLiftPhase::Ascend),
            (FailedLiftPhase::Ascend, Action::Ascend) => Some(FailedLiftPhase::Exhausted),
            _ => None,
        };
        if let Some(next) = next {
            failed.phase = next;
            self.exits.push(step);
        }
    }

    pub(super) fn sent(&mut self, contact: Contact, step: Move) {
        match contact {
            Contact::Ledge { .. } => self.ledge = true,
            Contact::Rope(_) | Contact::Suspended { .. } => self.exits.push(step),
        }
    }

    pub(super) fn for_retry(&self) -> Self {
        Self {
            exits: self.exits.clone(),
            ledge: false,
        }
    }

    pub(super) fn take(
        &mut self,
        contact: Contact,
        scene: &Scene,
        options: Options,
        failures: &[Move],
    ) -> Result<Move> {
        match contact {
            Contact::Suspended {
                upper,
                lower,
                split,
            } => {
                let (at, goal) = scene.pair().context(SceneLost("脱困前标记丢失"))?;
                let unsupported = scene.terrain.footing(at).is_none();
                // Only after both jump-free holds fail at a stable unsupported
                // stop. A previous drop from the upper row may have landed on
                // an unmodeled intermediate ledge or a split floor.
                let drop =
                    (unsupported && options.jump.is_some() && lower.y - at.1 > 9).then_some(Move {
                        action: Action::JumpDown,
                        to: (at.0, lower.y),
                    });
                let lift = (unsupported && !split)
                    .then_some(options.rope)
                    .flatten()
                    .and_then(|key| {
                        let high = scene
                            .terrain
                            .shelves
                            .iter()
                            .copied()
                            .filter(|s| scene.blocks_column(*s, at.0))
                            .min_by_key(|s| s.y)?;
                        (high.safe(at.0) && at.1 - high.y > 9).then_some(Move {
                            action: Action::Lift(key),
                            to: (at.0, high.y),
                        })
                    });
                let goal_above = scene
                    .terrain
                    .on(goal)
                    .is_some_and(|i| scene.terrain.shelves[i].y <= upper.y);
                let fallbacks = if goal_above {
                    [lift, drop]
                } else {
                    [drop, lift]
                };
                let step = [
                    Move {
                        action: Action::Descend,
                        to: (at.0, lower.y),
                    },
                    Move {
                        action: Action::Ascend,
                        to: (at.0, upper.y),
                    },
                ]
                .into_iter()
                .chain(fallbacks.into_iter().flatten())
                .find(|m| m.attempts(&self.exits) == 0 && m.attempts(failures) < Move::ROPE_LIMIT)
                .context(RouteExhausted("上下脱困均无位移，已松键"))?;
                Ok(step)
            }
            Contact::Rope(r) => {
                if let Some(step) = scene.rope_exit(
                    r,
                    failures,
                    options.jump.is_some(),
                    options.rope,
                    &self.exits,
                ) {
                    return Ok(step);
                }
                // Both vertical exits may be spent while the player remains
                // beside the upper shelf. If the target is on that same
                // verified shelf, leave the rope with a short horizontal
                // approach. This is deliberately restricted to the target
                // shelf and safe interior so a dead rope still terminates.
                let Some((at, goal)) = scene.pair() else {
                    return Err(RouteExhausted("挂绳后没有可用的脱困方向，已松键").into());
                };
                let upper = scene.terrain.shelves[r.upper];
                if scene.terrain.on(goal) == Some(r.upper)
                    && r.score < 75
                    && upper.safe(goal.0)
                    && at.1.abs_diff(upper.y) <= 7
                    && at.0.abs_diff(goal.0) > 3
                {
                    let key = if at.0 < goal.0 {
                        keys::RIGHT
                    } else {
                        keys::LEFT
                    };
                    let step = Move {
                        action: Action::Walk(key),
                        to: (goal.0, upper.y),
                    };
                    if step.attempts(failures) < Move::ROPE_LIMIT
                        && !self.exits.iter().any(|old| old.same_passage(step))
                    {
                        return Ok(step);
                    }
                }
                Err(RouteExhausted("挂绳后没有可用的脱困方向，已松键").into())
            }
            Contact::Ledge { shelf, key } => {
                let x = if key == keys::RIGHT {
                    shelf.l + 3
                } else {
                    shelf.r - 3
                };
                ensure!(
                    !self.ledge
                        && !self.exits.iter().any(|old| {
                            old.same_passage(Move {
                                action: Action::Walk(key),
                                to: (x, shelf.y),
                            })
                        }),
                    RouteExhausted("向平台内侧短移后仍未确认落点，已松键")
                );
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
        Self::observe_with(rest, scene, now, 0)
    }

    fn observe_with(
        rest: &mut Option<Self>,
        scene: &Scene,
        now: Instant,
        edge_extra: i32,
    ) -> Option<Contact> {
        let prev = rest.take();
        let (p, q) = scene.pair()?;
        let contact = Contact::detect_with_edge(scene, p, q, edge_extra)?;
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
        self.observe_inner(scene, p, active, now, 0)
    }

    // A failed rope transition can leave the marker just beyond the visible
    // platform edge. Keep the same multi-frame contact review while allowing
    // one extra pixel of edge tolerance for that transition only.
    pub(super) fn observe_failed_lift(
        &mut self,
        scene: &Scene,
        p: Point,
        now: Instant,
    ) -> Result<Footing> {
        self.observe_inner(scene, p, false, now, 1)
    }

    fn observe_inner(
        &mut self,
        scene: &Scene,
        p: Point,
        active: bool,
        now: Instant,
        edge_extra: i32,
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
            if let Some(contact) = Rest::observe_with(&mut self.rest, scene, now, edge_extra) {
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
        // A hidden strand has no geometry to narrow footing(). Do not
        // release inside the 4–5px search band short of the actual endpoint.
        self.ready(now)
            && short <= plan::Terrain::LANDING_TOLERANCE as i32
            && (short < 2 || now.duration_since(self.since) >= CONTACT_SETTLE)
    }
}
