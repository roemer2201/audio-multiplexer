//! User run intent survives a temporary absence of the source or the targets.
//! Only the user ends it; failed devices are retried (see recovery.rs).

#[derive(Default)]
pub struct RunIntent {
    requested: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeviceChange {
    Wait,
    Start,
    Restart,
    ReconcileTargets,
}

/// A target-set change must never remove an unchanged healthy output.
pub struct TargetChanges {
    pub remove: Vec<String>,
    pub add: Vec<String>,
}

impl TargetChanges {
    pub fn between(active: &[String], desired: &[String]) -> Self {
        Self {
            remove: active
                .iter()
                .filter(|id| !desired.contains(id))
                .cloned()
                .collect(),
            add: desired
                .iter()
                .filter(|id| !active.contains(id))
                .cloned()
                .collect(),
        }
    }
}

impl RunIntent {
    pub fn start(&mut self) {
        self.requested = true;
    }

    pub fn stop(&mut self) {
        self.requested = false;
    }

    pub fn requested(&self) -> bool {
        self.requested
    }

    pub fn should_resume(&self, source_available: bool, connected_targets: usize) -> bool {
        self.requested && source_available && connected_targets > 0
    }

    /// Re-evaluate the source before applying a target list derived from it.
    /// Otherwise a former default can become a target of its own capture.
    pub fn device_change(
        &self,
        capturing: Option<&str>,
        selected: Option<&str>,
        connected_targets: usize,
    ) -> DeviceChange {
        if !self.requested {
            return DeviceChange::Wait;
        }
        match capturing {
            Some(id) if Some(id) != selected => DeviceChange::Restart,
            Some(_) => DeviceChange::ReconcileTargets,
            None if self.should_resume(selected.is_some(), connected_targets) => {
                DeviceChange::Start
            }
            None => DeviceChange::Wait,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshing_the_default_replaces_the_source_before_adding_targets() {
        let mut intent = RunIntent::default();
        let a = Some("old default");
        let b = Some("new default");
        assert_eq!(intent.device_change(None, b, 1), DeviceChange::Wait);
        intent.start();
        assert_eq!(intent.device_change(a, b, 1), DeviceChange::Restart);
        assert_eq!(intent.device_change(a, None, 0), DeviceChange::Restart);
        assert_eq!(
            intent.device_change(b, b, 0),
            DeviceChange::ReconcileTargets
        );
        assert_eq!(intent.device_change(None, b, 1), DeviceChange::Start);
    }

    #[test]
    fn removing_and_rejoining_b_leaves_a_untouched() {
        let a = "a".to_string();
        let b = "b".to_string();
        let removal = TargetChanges::between(&[a.clone(), b.clone()], std::slice::from_ref(&a));
        assert_eq!(removal.remove, vec![b.clone()]);
        assert!(removal.add.is_empty());
        let rejoin = TargetChanges::between(std::slice::from_ref(&a), &[a.clone(), b.clone()]);
        assert_eq!(rejoin.add, vec![b]);
        assert!(rejoin.remove.is_empty());
        let reordered = TargetChanges::between(&[a.clone(), "b".into()], &["b".into(), a]);
        assert!(reordered.add.is_empty());
        assert!(reordered.remove.is_empty());
    }

    #[test]
    fn last_target_removal_keeps_intent_until_replug() {
        let mut intent = RunIntent::default();
        intent.start();
        assert!(intent.should_resume(true, 1));
        assert!(!intent.should_resume(true, 0));
        assert!(intent.requested());
        assert!(intent.should_resume(true, 1));
    }

    #[test]
    fn explicit_stop_while_waiting_prevents_later_replug_start() {
        let mut intent = RunIntent::default();
        intent.start();
        assert!(!intent.should_resume(true, 0));
        intent.stop();
        assert!(!intent.should_resume(true, 1));
    }

    #[test]
    fn missing_source_waits_until_it_returns_or_the_user_stops() {
        let mut intent = RunIntent::default();
        intent.start();
        assert!(!intent.should_resume(false, 2));
        assert!(intent.should_resume(true, 2));
        intent.stop();
        assert!(!intent.should_resume(true, 2));
    }
}
