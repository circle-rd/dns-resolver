use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::types::Fqdn;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum EndpointState {
    Pending,
    Healthy {
        hosts: BTreeSet<Fqdn>,
    },
    Degraded {
        hosts: BTreeSet<Fqdn>,
        failures: u32,
    },
    Removed {
        failures: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    Reported(BTreeSet<Fqdn>),
    Failed(String),
}

impl EndpointState {
    /// Consecutive failures below `max_failures` keep the hosts (Degraded).
    /// Reaching `max_failures` removes them (Removed). A successful poll always restores Healthy.
    pub fn apply(self, outcome: PollOutcome, max_failures: u32) -> Self {
        match outcome {
            PollOutcome::Reported(hosts) => Self::Healthy { hosts },
            PollOutcome::Failed(_) => {
                let (hosts, failures) = match self {
                    Self::Pending => (BTreeSet::new(), 0),
                    Self::Healthy { hosts } => (hosts, 0),
                    Self::Degraded { hosts, failures } => (hosts, failures),
                    Self::Removed { failures } => {
                        return Self::Removed {
                            failures: failures.min(max_failures),
                        };
                    }
                };
                let failures = failures.saturating_add(1);
                if failures >= max_failures {
                    Self::Removed { failures }
                } else {
                    Self::Degraded { hosts, failures }
                }
            }
        }
    }

    /// Hosts this endpoint currently publishes. Pending and Removed publish nothing.
    pub fn published(&self) -> Option<&BTreeSet<Fqdn>> {
        match self {
            Self::Healthy { hosts } | Self::Degraded { hosts, .. } => Some(hosts),
            Self::Pending | Self::Removed { .. } => None,
        }
    }

    pub fn failures(&self) -> u32 {
        match self {
            Self::Pending | Self::Healthy { .. } => 0,
            Self::Degraded { failures, .. } | Self::Removed { failures } => *failures,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Healthy { .. } => "healthy",
            Self::Degraded { .. } => "degraded",
            Self::Removed { .. } => "removed",
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::{EndpointState, PollOutcome};
    use crate::types::Fqdn;
    use std::collections::BTreeSet;

    fn hosts() -> BTreeSet<Fqdn> {
        [Fqdn::parse("svc.a.com").expect("fqdn")]
            .into_iter()
            .collect()
    }

    fn fail() -> PollOutcome {
        PollOutcome::Failed("timeout".to_owned())
    }

    #[test]
    fn failures_keep_hosts_until_max() {
        let state = EndpointState::Healthy { hosts: hosts() };
        let state = state.apply(fail(), 3);
        assert_eq!(state.label(), "degraded");
        assert!(state.published().is_some_and(|h| !h.is_empty()));
        let state = state.apply(fail(), 3);
        assert_eq!(state.failures(), 2);
        let state = state.apply(fail(), 3);
        assert_eq!(state.label(), "removed");
        assert!(state.published().is_none());
    }

    #[test]
    fn success_restores_healthy_and_resets_counter() {
        let state = EndpointState::Removed { failures: 7 }.apply(PollOutcome::Reported(hosts()), 3);
        assert_eq!(state, EndpointState::Healthy { hosts: hosts() });
        assert_eq!(state.failures(), 0);
    }

    #[test]
    fn pending_failure_counts_from_one() {
        let state = EndpointState::Pending.apply(fail(), 1);
        assert_eq!(state.label(), "removed");
        assert_eq!(state.failures(), 1);
    }

    #[test]
    fn removed_failure_count_is_capped_so_state_is_stable() {
        let removed = EndpointState::Removed { failures: 3 };
        let next = removed.clone().apply(fail(), 3);
        assert_eq!(next, removed);
    }
}
