use serde::{Deserialize, Serialize};
#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub available_kib: u64,
    pub cpu: f64,
    pub memory: f64,
    pub io: f64,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Level {
    #[default]
    Normal,
    Busy,
    Hold,
}
impl Level {
    pub fn slots(self, configured: usize) -> usize {
        match self {
            Self::Hold => 0,
            Self::Busy => 1,
            Self::Normal => configured,
        }
    }
}
pub fn decide(x: Sample, previous: Level) -> Level {
    let gib = x.available_kib as f64 / (1024. * 1024.);
    if gib < 1.5 && x.memory >= 1. {
        return Level::Hold;
    }
    if previous == Level::Hold {
        return if gib >= 3. && x.memory < 0.1 {
            Level::Busy
        } else {
            Level::Hold
        };
    }
    if gib < 4. || x.cpu >= 30. || x.io >= 10. || x.memory >= 0.25 {
        return Level::Busy;
    }
    if previous == Level::Busy && !(gib >= 5. && x.cpu < 15. && x.io < 5. && x.memory < 0.1) {
        return Level::Busy;
    }
    Level::Normal
}
#[derive(Serialize, Deserialize)]
pub struct State {
    pub mode: String,
    pub at: u64,
    pub boot: String,
    pub sample: Option<Sample>,
    pub level: Level,
}
impl State {
    pub fn previous(&self, t: u64, boot: &str) -> Level {
        if self.boot == boot && t.checked_sub(self.at).is_some_and(|d| d <= 30000) {
            self.level
        } else {
            Level::Normal
        }
    }
}

#[cfg(test)]
mod tests;
