//! One listener owns the encounter. A movement retry gets a new plan, never
//! a fresh allowance for an already issued collection or follow-up.
use super::*;

#[derive(Default)]
pub(super) struct Progress(Option<(Point, Instant)>);
impl Progress {
    pub(super) fn observe(&mut self, p: Point, now: Instant) {
        if self
            .0
            .is_none_or(|(at, _)| at.0.abs_diff(p.0) >= 3 || at.1.abs_diff(p.1) >= 3)
        {
            self.0 = Some((p, now));
        }
    }

    pub(super) fn stalled(&mut self, p: Point, now: Instant, action_ms: u64) -> bool {
        self.observe(p, now);
        // Allow a long configured climb to finish and release its key first.
        let limit = Duration::from_millis(6000.max(action_ms + 1500));
        self.0
            .is_some_and(|(_, start)| now.duration_since(start) >= limit)
    }
}

#[derive(Clone)]
pub(super) struct Attempt {
    pub(super) goal: Point,
    pub(super) input: ManualInput,
    resumed: Option<u64>,
    failures: u8,
    returned_after_collect: bool,
    pub(super) blocked_drop: Option<support::BlockedDrop>,
    pub(super) failed_lift: Option<support::FailedLift>,
    pub(super) recovery: support::Recovery,
}
impl Attempt {
    pub(super) fn current(&mut self, options: Options) -> bool {
        let current = ManualInput::read(options);
        if current.automatic != self.input.automatic
            && self
                .resumed
                .is_some_and(|run| crate::control_keys::resumed_by(self.input.automatic, run))
        {
            self.input.automatic = self.input.automatic.wrapping_add(1);
            self.resumed = None;
        }
        self.input == current && current.collect.is_none_or(|stamp| stamp & 1 == 0)
    }
    fn delay(&self) -> Duration {
        Duration::from_secs(match self.failures {
            0 | 1 => 1,
            2 => 2,
            3 => 4,
            4 => 8,
            _ => 20,
        })
    }
    pub(super) fn can_resume_automatic(&self, contact: Option<Contact>, grounded: bool) -> bool {
        self.failed_lift.is_none() && contact.is_none() && grounded
    }
}

struct RetryPlan {
    action: RecoveryAction,
    attempt: Attempt,
}
enum RecoveryAction {
    Movement,
    Return(Box<Scene>),
    ResumeOnly,
}
impl RecoveryAction {
    fn retry(&self) -> Option<Retry> {
        match self {
            Self::Movement => Some(Retry::Movement),
            Self::Return(_) => Some(Retry::Collection),
            Self::ResumeOnly => None,
        }
    }
}
impl RoundInput {
    fn retry_plan(&self, arrival: Option<Box<Scene>>) -> Option<RetryPlan> {
        let (input, _) = self.automatic.as_ref()?;
        let goal = self.goal?;
        let previous = self.retry.as_ref().filter(|a| near(a.goal, goal));
        let failed_lift = self.failed_lift;
        // The round is seeded from the previous attempt before navigating.
        // Read the live recovery ledger here so exits actually sent during
        // that round stay spent when another interruption occurs, while
        // allowing a fresh inward ledge tap after the backoff window.
        let recovery = self.recovery.for_retry();
        let returned = previous.is_some_and(|a| a.returned_after_collect);
        let collection = arrival.is_some();
        let action = match arrival {
            None => RecoveryAction::Movement,
            Some(_) if returned => RecoveryAction::ResumeOnly,
            Some(scene) => RecoveryAction::Return(scene),
        };
        Some(RetryPlan {
            action,
            attempt: Attempt {
                goal,
                input: *input,
                resumed: None,
                failures: previous.map_or(1, |a| a.failures.saturating_add(1)),
                returned_after_collect: returned || collection,
                blocked_drop: self.blocked_drop,
                failed_lift,
                recovery,
            },
        })
    }
}

impl Worker {
    pub(super) fn monitor(&mut self) -> Result<String> {
        let mut round = RoundInput::default();
        loop {
            let result = self.navigate(false, &mut round);
            self.check(false)?;
            let mut retry = None;
            let message = match result {
                Ok(message) => message,
                Err(error)
                    if error.is::<SceneLost>()
                        || error.is::<FocusLost>()
                        || error.is::<keys::InputBusy>()
                        || error.is::<RouteExhausted>()
                        || error.is::<HandoffTimeout>()
                        || error.is::<NoDisplacement>() =>
                {
                    // A short interruption need not end the attempt. Keep its
                    // manual input snapshot, progress clock and overall deadline.
                    if let Some(busy) = error.downcast_ref::<keys::InputBusy>() {
                        self.status("等待松开按键及修饰键，随后重新识图");
                        let start = Instant::now();
                        while keys::input_busy(busy.0) {
                            self.wait(40, false)?;
                        }
                        self.wait(100, false)?;
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=input_busy vk={} waited_ms={}",
                                busy.0,
                                start.elapsed().as_millis()
                            ),
                        );
                    } else if error.is::<SceneLost>() || error.is::<FocusLost>() {
                        self.status(format!("{error}，等待前台并重新识别"));
                        self.wait(750, false)?;
                    }
                    while !keys::focused(self.snap.target()) {
                        self.wait(self.options.idle, false)?;
                    }
                    if round.stage == Stage::Moving {
                        if error.is::<SceneLost>()
                            || error.is::<FocusLost>()
                            || error.is::<keys::InputBusy>()
                        {
                            self.target = None;
                            self.roi = None;
                            if self.read(MapRead::Search)?.and_then(|s| s.pair()).is_some()
                                || round.automatic.is_none()
                            {
                                self.reset_round();
                                continue;
                            }
                        }
                        let player = self.state.lock().scene.as_ref().and_then(|s| s.player);
                        self.event(
                            "nav_stall",
                            format!("reason={error} player={player:?} goal={:?}", round.goal),
                        );
                        retry = round.retry_plan(None);
                        error.to_string()
                    } else {
                        format!("{error}，本轮采集不重复执行")
                    }
                }
                Err(error) if error.is::<collection::CollectionStopped>() => {
                    let message = error.to_string();
                    if let Ok(collection::CollectionStopped::Exhausted(_, arrival)) =
                        error.downcast::<collection::CollectionStopped>()
                    {
                        retry = round.retry_plan(Some(arrival));
                    }
                    message
                }
                Err(error) => return Err(error),
            };
            self.escape = None;
            self.target = None;
            self.event("nav_round", &message);
            let last = round.goal.context("本轮目标位置丢失")?;
            // Held keys, the workflow lease and the navigation pause must
            // all be gone before waiting for independent movement.
            if round.automatic.take().is_some() && retry.is_none() {
                self.event("nav_automatic", "requested_start=false reason=incomplete");
            }
            let next = self.wait_after_round(last, &message, retry)?;
            let has_next = next.is_some();
            round = RoundInput {
                retry: next,
                ..Default::default()
            };
            if has_next {
                // wait_after_round retained only a covered contact, if any.
                self.reset_progress();
            } else {
                self.reset_round();
            }
        }
    }

    fn wait_after_round(
        &mut self,
        last: Point,
        message: &str,
        mut retry: Option<RetryPlan>,
    ) -> Result<Option<Attempt>> {
        let mut pending = retry.is_some();
        let mut absent = 0;
        let mut quiet = tracking::QuietPosition::default();
        let mut ground = tracking::Ground::default();
        let mut ready_at = Instant::now();
        if let Some((plan, reason)) = retry.as_ref().and_then(|p| Some((p, p.action.retry()?))) {
            ready_at += plan.attempt.delay();
            self.event(
                "nav_recover",
                format!(
                    "reason=backoff retry={:?} failures={} delay_ms={}",
                    reason,
                    plan.attempt.failures,
                    plan.attempt.delay().as_millis()
                ),
            );
            self.status(format!(
                "{message} · 第 {} 次，至少 {} 秒后重试",
                plan.attempt.failures,
                plan.attempt.delay().as_secs()
            ));
        } else if pending {
            if retry
                .as_ref()
                .is_some_and(|plan| plan.attempt.failed_lift.is_some())
            {
                self.status(format!(
                    "{message} · 绳索动作失败，保持按键关闭，等待上下脱困"
                ));
            } else {
                self.status(format!("{message} · 复核落点，等待恢复按键"));
            }
        } else {
            self.status(format!("{message} · 等待下一个紫点"));
        }
        loop {
            self.wait(self.options.idle, false)?;
            let foreground = keys::focused(self.snap.target());
            let frame = if foreground {
                self.read(MapRead::Search)?
            } else {
                None
            };
            self.check(false)?;
            if retry
                .as_mut()
                .is_some_and(|p| !p.attempt.current(self.options))
            {
                self.event("nav_recover", "reason=manual_override revisit=false");
                self.status(format!("{message} · 已取消原目标重试 · 等待下一个紫点"));
                retry = None;
                pending = false;
            }
            let foreground = foreground && (retry.is_none() || keys::focused(self.snap.target()));
            let frame = frame.filter(|_| foreground);
            let next = tracking::next_target(last, frame.as_ref(), &mut absent);
            let Some(plan) = &mut retry else {
                if next {
                    return Ok(None);
                }
                continue;
            };
            let Some(scene) = frame.as_ref().filter(|s| !s.ambiguous && !s.tracked) else {
                ground = Default::default();
                quiet = Default::default();
                self.status(if foreground {
                    "恢复中 · 等待小地图和清晰标记"
                } else {
                    "恢复中 · 等待绑定窗口回到前台"
                });
                continue;
            };
            let now = Instant::now();
            // Review a failed drop before considering ordinary platform
            // support. A one-pixel drift can otherwise look grounded and
            // re-enable the independent key loop while the player is stuck.
            let blocked_contact = if plan.attempt.blocked_drop.is_some() {
                match support::BlockedDrop::contact(&mut plan.attempt.blocked_drop, scene) {
                    Ok(contact) => contact,
                    Err(_) => {
                        // A missing marker cannot prove that the strand cleared.
                        if next && scene.goal.is_some() {
                            return Ok(None);
                        }
                        ground = Default::default();
                        quiet = Default::default();
                        continue;
                    }
                }
            } else {
                None
            };
            let pair = scene.pair().filter(|(_, q)| near(*q, last));
            let lift_contact =
                plan.attempt.failed_lift.as_ref().and_then(|_| {
                    pair.and_then(|(p, q)| Contact::detect_with_edge(scene, p, q, 1))
                });
            let contact = blocked_contact
                .or(lift_contact)
                .or_else(|| pair.and_then(|(p, q)| Contact::detect(scene, p, q)));
            let grounded = ground.ready(scene, now);
            // A confirmed landing is enough to safely hand normal input back,
            // even when the goal is temporarily hidden by the player marker.
            if grounded && contact.is_none() {
                plan.attempt.failed_lift = None;
            }
            // The diamond may be completely hidden. Only the player and a
            // supported, stable landing are needed to give automatic keys back.
            if pending
                && plan.attempt.can_resume_automatic(contact, grounded)
                && !self.gate.automatic_stopping()
            {
                // A focus change during this frame invalidates the landing.
                // Never wait here and then resume from a stale observation.
                if let Err(error) = self.request_automatic(plan.attempt.input, "recovery") {
                    if error.is::<FocusLost>() {
                        ground = Default::default();
                        quiet = Default::default();
                        continue;
                    }
                    return Err(error);
                }
                pending = false;
                plan.attempt.resumed = Some(self.run_id);
            }
            if next && (scene.goal.is_some() || !pending) {
                return Ok(None);
            }
            // A supported retry can be planned even if the original terrain
            // was incomplete. A hanging player goes straight to contact review,
            // with the automatic output still stopped.
            let reason = match &plan.action {
                RecoveryAction::Movement
                    if pair.is_some()
                        && (!pending
                            || contact.is_some()
                            || plan.attempt.failed_lift.is_some()) =>
                {
                    Some(Retry::Movement)
                }
                RecoveryAction::Return(old)
                    if !pending && tracking::collection_return(old, scene) =>
                {
                    Some(Retry::Collection)
                }
                _ => None,
            };
            let Some(reason) = reason else {
                quiet = Default::default();
                let condition = if pending {
                    if plan.attempt.failed_lift.is_some() {
                        "绳索动作失败，保持按键关闭，等待上下脱困"
                    } else {
                        "复核黄点落稳，等待恢复按键"
                    }
                } else {
                    match plan.action {
                        RecoveryAction::Movement => "等待黄点和紫点同时可见",
                        RecoveryAction::Return(_) => "等待移开后复核原紫点",
                        RecoveryAction::ResumeOnly => "等待下一个紫点",
                    }
                };
                self.status(format!("{message} · {condition}"));
                continue;
            };
            if quiet.ready(scene, now, reason) && now >= ready_at {
                // A short strand may be entirely behind the marker. The next
                // frame still has to confirm its ledges and the occlusion.
                self.vision.retain_strand(contact.and_then(Contact::rope));
                self.event(
                    "nav_recover",
                    format!(
                        "reason=retry_ready retry={:?} contact={contact:?} player={:?} goal={last:?}",
                        reason, scene.player
                    ),
                );
                return Ok(Some(plan.attempt.clone()));
            }
            let remaining = ready_at
                .saturating_duration_since(now)
                .as_millis()
                .div_ceil(1000);
            let condition = if remaining > 0 {
                format!("还需至少 {remaining} 秒")
            } else {
                "等待方向键松开和标记稳定".into()
            };
            self.status(format!(
                "{message} · 第 {} 次，{condition} · 等待重试",
                plan.attempt.failures
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_filters_jitter_and_allows_long_actions() {
        let start = Instant::now();
        let mut progress = Progress::default();
        let mut stalled =
            |p, ms, timeout| progress.stalled(p, start + Duration::from_millis(ms), timeout);
        assert!(!stalled((90, 50), 0, 4000));
        assert!(!stalled((92, 52), 5999, 4000));
        assert!(stalled((89, 49), 6000, 4000));
        assert!(!stalled((93, 50), 6100, 4000));
        assert!(!stalled((94, 51), 12000, 4000));
        assert!(!stalled((93, 52), 18000, 12000));
        assert!(stalled((93, 52), 19600, 12000));
    }

    #[test]
    fn repeated_movement_never_refreshes_a_spent_collection_return() {
        let gate = Arc::new(OutputGate::default());
        let mut round = RoundInput {
            goal: Some((10, 20)),
            automatic: Some((
                ManualInput::read(Options::default()),
                gate.stop_for_navigation(),
            )),
            ..Default::default()
        };
        for i in 0..512 {
            let plan = round.retry_plan(None).unwrap();
            assert_eq!(plan.action.retry(), Some(Retry::Movement));
            assert_eq!(plan.attempt.delay().as_secs(), [1, 2, 4, 8, 20][i.min(4)]);
            round.retry = Some(plan.attempt);
        }
        let first = round.retry_plan(Some(Box::default())).unwrap();
        assert_eq!(first.action.retry(), Some(Retry::Collection));
        round.retry = Some(first.attempt);
        round.retry = Some(round.retry_plan(None).unwrap().attempt);
        let exhausted = round.retry_plan(Some(Box::default())).unwrap();
        assert_eq!(exhausted.action.retry(), None);
        round.goal = Some((40, 55));
        let fresh = round.retry_plan(None).unwrap();
        assert_eq!(fresh.attempt.delay().as_secs(), 1);
        assert!(!fresh.attempt.returned_after_collect);
    }

    #[test]
    fn failed_lift_blocks_automatic_resume_until_cleared() {
        let base = Attempt {
            goal: (91, 67),
            input: ManualInput::read(Options::default()),
            resumed: None,
            failures: 1,
            returned_after_collect: false,
            blocked_drop: None,
            failed_lift: None,
            recovery: support::Recovery::default(),
        };
        assert!(base.can_resume_automatic(None, true));

        let failed = Attempt {
            failed_lift: Some(support::FailedLift {
                lift: Move {
                    action: Action::Lift(97),
                    to: (79, 57),
                },
                upper: None,
                lower: None,
                phase: support::FailedLiftPhase::Descend,
            }),
            ..base.clone()
        };
        assert!(!failed.can_resume_automatic(None, true));
        assert!(!base.can_resume_automatic(
            Some(Contact::Suspended {
                upper: plan::Shelf {
                    l: 20,
                    r: 82,
                    y: 69
                },
                lower: plan::Shelf {
                    l: 3,
                    r: 185,
                    y: 81
                },
                split: false,
            }),
            true
        ));
    }

    #[test]
    fn interrupted_escape_retries_after_sent_vertical_attempts() {
        let upper = plan::Shelf {
            l: 51,
            r: 74,
            y: 47,
        };
        let lower = plan::Shelf {
            l: 20,
            r: 82,
            y: 69,
        };
        let scene = Scene {
            player: Some((55, 59)),
            goal: Some((91, 67)),
            terrain: plan::Terrain {
                shelves: vec![upper, lower],
                dark: true,
                anchored: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let contact = Contact::Suspended {
            upper,
            lower,
            split: false,
        };
        let gate = Arc::new(OutputGate::default());
        let mut round = RoundInput {
            goal: Some((91, 67)),
            automatic: Some((
                ManualInput::read(Options::default()),
                gate.stop_for_navigation(),
            )),
            ..Default::default()
        };
        let down = round
            .recovery
            .take(contact, &scene, Options::default(), &[])
            .unwrap();
        assert_eq!(down.action, Action::Descend);
        round.recovery.sent(contact, down);
        let up = round
            .recovery
            .take(contact, &scene, Options::default(), &[])
            .unwrap();
        assert_eq!(up.action, Action::Ascend);
        round.recovery.sent(contact, up);

        let retry = round.retry_plan(None).unwrap().attempt;
        let mut resumed = RoundInput {
            retry: Some(retry),
            ..Default::default()
        };
        resumed
            .recovery
            .clone_from(&resumed.retry.as_ref().unwrap().recovery);
        let fallback = resumed
            .recovery
            .take(contact, &scene, Options::default(), &[])
            .unwrap();
        assert_eq!(fallback.action, Action::JumpDown);
    }

    #[test]
    fn retry_plan_resets_ledge_recovery_while_preserving_vertical_exits() {
        let shelf = plan::Shelf {
            l: 106,
            r: 184,
            y: 74,
        };
        let lower = plan::Shelf {
            l: 4,
            r: 271,
            y: 95,
        };
        let scene = Scene {
            player: Some((103, 75)),
            goal: Some((57, 93)),
            terrain: plan::Terrain {
                shelves: vec![shelf, lower],
                dark: true,
                anchored: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let contact = Contact::Ledge {
            shelf,
            key: keys::RIGHT,
        };
        let gate = Arc::new(OutputGate::default());
        let mut round = RoundInput {
            goal: Some((57, 93)),
            automatic: Some((
                ManualInput::read(Options::default()),
                gate.stop_for_navigation(),
            )),
            ..Default::default()
        };
        let first = round
            .recovery
            .take(contact, &scene, Options::default(), &[])
            .unwrap();
        assert_eq!(first.action, Action::Walk(keys::RIGHT));
        round.recovery.sent(contact, first);
        assert!(round
            .recovery
            .take(contact, &scene, Options::default(), &[])
            .is_err());

        let retry = round.retry_plan(None).unwrap().attempt;
        let mut resumed = RoundInput {
            retry: Some(retry),
            ..Default::default()
        };
        resumed
            .recovery
            .clone_from(&resumed.retry.as_ref().unwrap().recovery);
        let second = resumed
            .recovery
            .take(contact, &scene, Options::default(), &[])
            .unwrap();
        assert_eq!(second, first);
    }
}
