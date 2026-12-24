//! A snapshot must be taken under the same lock that publishes a new job.
use super::pressure::Level;

pub const MAX_WAITING: usize = 32;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Wait,
    Reject,
}

#[derive(Clone, Copy, Default)]
pub struct Demand {
    pub batch: bool,
    pub ahead: usize,
    pub running: usize,
    pub preparing: usize,
    pub other: usize,
}

impl Demand {
    pub fn action(self, level: Level, slots: usize) -> Action {
        let capacity = if level == Level::Normal { 4 } else { 1 };
        let ready = level != Level::Hold && self.preparing < capacity;
        if self.batch {
            if ready && self.ahead == 0 && self.running < level.slots(slots) {
                Action::Start
            } else {
                Action::Wait
            }
        } else if ready && self.other < 16 {
            Action::Start
        } else {
            Action::Reject
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{Action::*, Demand, Level::*};
    #[test]
    fn fifo_and_pressure() {
        let head = Demand {
            batch: true,
            running: 1,
            ..Default::default()
        };
        assert_eq!(head.action(Normal, 2), Start);
        assert_eq!(head.action(Busy, 2), Wait);
        assert_eq!(Demand { ahead: 1, ..head }.action(Normal, 2), Wait);
        assert_eq!(Demand { running: 0, ..head }.action(Hold, 2), Wait);
        assert_eq!(
            Demand {
                preparing: 4,
                ..head
            }
            .action(Normal, 2),
            Wait
        );
    }
    #[test]
    fn watch_never_queues() {
        let watch = Demand {
            running: 2,
            ahead: 3,
            ..Default::default()
        };
        assert_eq!(watch.action(Normal, 2), Start);
        assert_eq!(watch.action(Hold, 2), Reject);
        assert_eq!(Demand { other: 16, ..watch }.action(Normal, 2), Reject);
        assert_eq!(
            Demand {
                preparing: 1,
                ..watch
            }
            .action(Busy, 2),
            Reject
        );
    }
}
