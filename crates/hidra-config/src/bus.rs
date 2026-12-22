//! What `hidrad` is called on the session bus, and how its clients retry a failed read.

use std::time::Duration;

pub const BUS_NAME: &str = "io.github.giorgiomedico.Hidra.Daemon";
pub const OBJECT_PATH: &str = "/io/github/giorgiomedico/Hidra";
pub const INTERFACE: &str = "io.github.giorgiomedico.Hidra1";
/// Signal of the app, not of `hidrad`: the saved language changed. It carries nothing; who
/// hears it reads the file.
pub const LANGUAGE_CHANGED: &str = "LanguageChanged";

/// `ListProblems` codes: no permission on the receiver's node.
pub const PROBLEM_RECEIVER: &str = "receiver-no-access";
/// No virtual input device, so no action can be carried out.
pub const PROBLEM_INPUT: &str = "input-no-access";
/// The config file could not be read and was moved aside: the settings start from new ones.
pub const PROBLEM_CONFIG: &str = "config-set-aside";
/// Another program drives the same mouse; followed by its process name.
pub const PROBLEM_CONFLICT: &str = "conflict:";

const FIRST_RETRY: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(60);

/// Delay before retry number `failures` (1 for the first): 2 s, 4 s, 8 s ... capped at 60 s.
pub fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    (FIRST_RETRY * 2u32.pow(doublings)).min(MAX_RETRY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_double_up_to_a_minute() {
        let got: Vec<u64> = (1..=8).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(got, [2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(retry_delay(0).as_secs(), 2);
        assert_eq!(retry_delay(u32::MAX).as_secs(), 60);
    }
}
