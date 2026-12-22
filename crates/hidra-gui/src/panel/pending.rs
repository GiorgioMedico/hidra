//! What a sub-page may send when one of its widgets changed. Pure, so the rule is tested
//! without a window.

use hidra_config::Action;

/// What to do with the page's value after a change.
#[derive(Debug, PartialEq)]
pub enum Due {
    /// Nothing is owed: the value is incomplete or already what the daemon has. A job that
    /// is still waiting from an earlier change must be dropped.
    Nothing,
    /// Send it now.
    Now(Action),
    /// Send it after the user stopped changing it.
    Later(Action),
}

/// `value` is what the page describes (`None`: incomplete), `current` what the daemon has.
/// `None` for `current`: edits are on their way, so what the page knows of the daemon may be
/// out of date. The value is queued anyway; its turn drops it if it changes nothing.
pub fn due(value: Option<Action>, current: Option<&Action>, debounced: bool) -> Due {
    match value {
        Some(v) if current == Some(&v) => Due::Nothing,
        Some(v) if debounced => Due::Later(v),
        Some(v) => Due::Now(v),
        None => Due::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dpi(n: u16) -> Action {
        Action::Dpi { dpi: n }
    }

    #[test]
    fn a_new_complete_value_is_due() {
        assert_eq!(
            due(Some(dpi(850)), Some(&dpi(800)), false),
            Due::Now(dpi(850))
        );
        assert_eq!(
            due(Some(dpi(850)), Some(&dpi(800)), true),
            Due::Later(dpi(850))
        );
    }

    #[test]
    fn going_back_to_the_current_value_owes_nothing() {
        // 800 -> 850 -> 800 within the wait: the 850 that waits must be dropped.
        assert_eq!(due(Some(dpi(800)), Some(&dpi(800)), true), Due::Nothing);
    }

    #[test]
    fn an_incomplete_value_owes_nothing() {
        assert_eq!(due(None, Some(&dpi(800)), true), Due::Nothing);
        assert_eq!(due(None, Some(&Action::Default), false), Due::Nothing);
    }

    #[test]
    fn what_is_current_is_asked_every_time() {
        // After a rejection the daemon still has 800: the same 850 is due again.
        assert_eq!(
            due(Some(dpi(850)), Some(&dpi(800)), false),
            Due::Now(dpi(850))
        );
        assert_eq!(
            due(Some(dpi(850)), Some(&dpi(800)), false),
            Due::Now(dpi(850))
        );
        // And once it took it, it is not.
        assert_eq!(due(Some(dpi(850)), Some(&dpi(850)), false), Due::Nothing);
    }

    #[test]
    fn while_edits_are_on_their_way_the_value_is_queued_even_if_it_looks_current() {
        // Channel 1 -> 2 -> 1: the view still says 1 when the last tap comes. It must be
        // queued behind the 2, or the daemon ends on 2.
        assert_eq!(due(Some(dpi(800)), None, false), Due::Now(dpi(800)));
        assert_eq!(due(Some(dpi(800)), None, true), Due::Later(dpi(800)));
        assert_eq!(due(None, None, false), Due::Nothing);
    }
}
