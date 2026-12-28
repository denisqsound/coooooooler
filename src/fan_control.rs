use crate::smc_controller::AppleSmc;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

/// How long the helper keeps manual fan speeds without hearing from the app.
///
/// It has to outlast the slowest refresh interval (5s) plus a slow unlock of
/// manual control, and still be short enough that a crash never leaves the
/// fans pinned for long.
pub const CONTROL_LEASE: Duration = Duration::from_secs(20);

const RESTORE_RETRY_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanControlPlan {
    pub actions: Vec<FanControlAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FanControlAction {
    Auto { fan_index: usize },
    SetTargetRpm { fan_index: usize, rpm: u32 },
}

impl FanControlPlan {
    pub fn new(actions: Vec<FanControlAction>) -> Self {
        Self { actions }
    }

    /// A plan that hands every listed fan back to macOS.
    pub fn release(fan_indices: impl IntoIterator<Item = usize>) -> Self {
        Self::new(
            fan_indices
                .into_iter()
                .map(|fan_index| FanControlAction::Auto { fan_index })
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// Whether the plan only hands fans back to macOS.
    pub fn is_release(&self) -> bool {
        self.actions
            .iter()
            .all(|action| matches!(action, FanControlAction::Auto { .. }))
    }

    pub fn normalized_actions(&self) -> Vec<FanControlAction> {
        let mut by_fan = BTreeMap::new();
        for action in &self.actions {
            by_fan.insert(action.fan_index(), action.clone());
        }
        by_fan.into_values().collect()
    }
}

impl FanControlAction {
    pub fn fan_index(&self) -> usize {
        match *self {
            Self::Auto { fan_index } | Self::SetTargetRpm { fan_index, .. } => fan_index,
        }
    }
}

pub fn apply_plan_direct(smc: &AppleSmc, plan: &FanControlPlan) -> Result<()> {
    let actions = plan.normalized_actions();
    if actions.is_empty() {
        return Ok(());
    }

    let manual_indices: Vec<usize> = actions
        .iter()
        .filter_map(|action| match action {
            FanControlAction::SetTargetRpm { fan_index, .. } => Some(*fan_index),
            FanControlAction::Auto { .. } => None,
        })
        .collect();

    if manual_indices.is_empty() {
        return release_fans(smc, actions.iter().map(FanControlAction::fan_index));
    }

    smc.ensure_manual_control_for_fans(&manual_indices)?;
    for action in &actions {
        match *action {
            FanControlAction::Auto { fan_index } => {
                smc.set_auto_mode_without_releasing_test_mode(fan_index)?;
            }
            FanControlAction::SetTargetRpm { fan_index, rpm } => {
                smc.set_target_rpm(fan_index, rpm)?;
            }
        }
    }

    Ok(())
}

/// Returns fans to macOS. Every step runs even if an earlier one fails, because
/// a half-finished release would leave the remaining fans pinned.
pub fn release_fans(smc: &AppleSmc, fan_indices: impl IntoIterator<Item = usize>) -> Result<()> {
    let mut errors = Vec::new();
    for fan_index in fan_indices {
        if let Err(err) = smc.set_auto_mode_without_releasing_test_mode(fan_index) {
            errors.push(err.to_string());
        }
    }
    if let Err(err) = smc.release_test_mode() {
        errors.push(err.to_string());
    }

    if errors.is_empty() {
        Ok(())
    } else {
        bail!("failed to return fans to macOS: {}", errors.join("; "))
    }
}

/// Remembers which fans are under manual control and until when.
///
/// SMC keeps the last manual speed forever, even after the process that set it
/// is gone. The helper uses this to notice that nobody is steering any more.
#[derive(Debug, Default)]
pub struct ControlLease {
    manual_fans: BTreeSet<usize>,
    deadline: Option<Instant>,
}

impl ControlLease {
    /// Records a plan before it is applied. Without a `lease` manual speeds stay
    /// until they are changed, which is what one-shot CLI commands expect.
    pub fn record(&mut self, plan: &FanControlPlan, lease: Option<Duration>, now: Instant) {
        for action in plan.normalized_actions() {
            match action {
                FanControlAction::Auto { fan_index } => self.manual_fans.remove(&fan_index),
                FanControlAction::SetTargetRpm { fan_index, .. } => {
                    self.manual_fans.insert(fan_index)
                }
            };
        }
        self.deadline = match (self.manual_fans.is_empty(), lease) {
            (false, Some(lease)) => Some(now + lease),
            _ => None,
        };
    }

    /// Time until the lease runs out, or `None` when nothing is pending.
    pub fn time_left(&self, now: Instant) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// Fans that have to go back to macOS because the lease ran out.
    pub fn take_expired(&mut self, now: Instant) -> Option<Vec<usize>> {
        if self.deadline.is_some_and(|deadline| deadline <= now) {
            Some(self.take_all())
        } else {
            None
        }
    }

    pub fn take_all(&mut self) -> Vec<usize> {
        self.deadline = None;
        std::mem::take(&mut self.manual_fans).into_iter().collect()
    }

    /// Puts fans back after a failed release so that it is attempted again.
    pub fn retry(&mut self, fan_indices: Vec<usize>, now: Instant) {
        self.manual_fans.extend(fan_indices);
        self.deadline = Some(now + RESTORE_RETRY_DELAY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEASE: Option<Duration> = Some(Duration::from_secs(20));

    fn manual(fan_index: usize) -> FanControlAction {
        FanControlAction::SetTargetRpm {
            fan_index,
            rpm: 3000,
        }
    }

    #[test]
    fn silent_app_loses_control_after_the_lease() {
        let start = Instant::now();
        let mut lease = ControlLease::default();
        lease.record(
            &FanControlPlan::new(vec![manual(0), manual(1)]),
            LEASE,
            start,
        );

        assert_eq!(lease.take_expired(start + Duration::from_secs(19)), None);
        assert_eq!(
            lease.take_expired(start + Duration::from_secs(20)),
            Some(vec![0, 1])
        );
        assert_eq!(lease.time_left(start), None);
    }

    #[test]
    fn every_plan_renews_the_lease() {
        let start = Instant::now();
        let plan = FanControlPlan::new(vec![manual(0)]);
        let mut lease = ControlLease::default();
        lease.record(&plan, LEASE, start);
        lease.record(&plan, LEASE, start + Duration::from_secs(15));

        assert_eq!(lease.take_expired(start + Duration::from_secs(30)), None);
        assert!(
            lease
                .take_expired(start + Duration::from_secs(35))
                .is_some()
        );
    }

    #[test]
    fn releasing_all_fans_ends_the_lease() {
        let start = Instant::now();
        let mut lease = ControlLease::default();
        lease.record(
            &FanControlPlan::new(vec![manual(0), manual(1)]),
            LEASE,
            start,
        );
        lease.record(&FanControlPlan::release([0, 1]), LEASE, start);

        assert_eq!(lease.time_left(start), None);
        assert!(lease.take_all().is_empty());
    }

    #[test]
    fn releasing_one_fan_keeps_watching_the_other() {
        let start = Instant::now();
        let mut lease = ControlLease::default();
        lease.record(
            &FanControlPlan::new(vec![manual(0), manual(1)]),
            LEASE,
            start,
        );
        lease.record(&FanControlPlan::release([0]), LEASE, start);

        assert_eq!(
            lease.take_expired(start + Duration::from_secs(20)),
            Some(vec![1])
        );
    }

    #[test]
    fn plans_without_a_lease_stay_until_shutdown() {
        let start = Instant::now();
        let mut lease = ControlLease::default();
        lease.record(&FanControlPlan::new(vec![manual(1)]), None, start);

        assert_eq!(lease.take_expired(start + Duration::from_secs(3600)), None);
        assert_eq!(lease.take_all(), vec![1]);
    }

    #[test]
    fn failed_release_is_retried() {
        let start = Instant::now();
        let mut lease = ControlLease::default();
        lease.retry(vec![0], start);

        assert_eq!(lease.take_expired(start), None);
        assert_eq!(
            lease.take_expired(start + RESTORE_RETRY_DELAY),
            Some(vec![0])
        );
    }
}
