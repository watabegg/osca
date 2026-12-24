use serde::{Deserialize, Serialize};
use std::path::PathBuf;
fn one() -> usize {
    1
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub relative: PathBuf,
    pub family: String,
    pub kind: String,
    #[serde(default)]
    pub stop_sccache: bool,
    #[serde(default = "one")]
    pub depth: usize,
}
/// Select expired entries before reclaiming extra space. The backend must
/// independently verify ownership, locks and file identity before removing data.
pub struct Retention {
    pub min_age_hours: f64,
    pub retention_days: f64,
    pub max_bytes: u64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    Expired,
    OverBudget,
}
impl Retention {
    pub fn reason(
        &self,
        pass: Pass,
        age_secs: f64,
        remaining: u64,
        low_space_go: bool,
    ) -> Option<&'static str> {
        let min = self.min_age_hours.max(24.) * 3600.;
        let expired = age_secs > min && age_secs > self.retention_days * 86400.;
        match pass {
            Pass::Expired if expired => Some("expired"),
            Pass::OverBudget if !expired && remaining > self.max_bytes => {
                if age_secs > min {
                    Some("cap")
                } else if low_space_go && age_secs > 21600. {
                    Some("pressure")
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}
#[test]
fn minimum_age_and_passes() {
    let policy = Retention {
        min_age_hours: 0.,
        retention_days: 7.,
        max_bytes: 100,
    };
    use Pass::*;
    assert_eq!(policy.reason(OverBudget, 21600., 101, true), None);
    assert_eq!(
        policy.reason(OverBudget, 21601., 101, true),
        Some("pressure")
    );
    assert_eq!(policy.reason(OverBudget, 21601., 101, false), None);
    assert_eq!(policy.reason(OverBudget, 86401., 100, true), None);
    assert_eq!(policy.reason(OverBudget, 86401., 101, false), Some("cap"));
    assert_eq!(policy.reason(OverBudget, 691200., 101, false), None);
    assert_eq!(policy.reason(Expired, 691200., 99, false), Some("expired"));
}
