//! What the Pointer page shows for settings the daemon does not manage: the descriptor's
//! factory values (`[defaults]`), flagged as such. None of this is ever sent unless the
//! user touches the control, and then only what the daemon requires sent together.

use hidra_config::lang::{tr, trf};
use hidra_config::{Defaults, SmartShiftCfg, ThumbWheelCfg, WheelCfg};

/// Used for a field the descriptor gives no default for (or when there is no descriptor).
const WHEEL_HIRES: bool = true;
const SMARTSHIFT_ENABLED: bool = true;
const SMARTSHIFT_THRESHOLD: u8 = 10;
/// Thumb wheel clicks per action; the descriptor has no default for it.
const INTERVAL_DEFAULT: u16 = 2;

pub fn wheel(saved: Option<&WheelCfg>, d: &Defaults) -> WheelCfg {
    saved.cloned().unwrap_or(WheelCfg {
        high_res: d.wheel_hires.unwrap_or(WHEEL_HIRES),
        inverted: d.wheel_invert.unwrap_or(false),
    })
}

pub fn smartshift(saved: Option<&SmartShiftCfg>, d: &Defaults) -> SmartShiftCfg {
    saved.cloned().unwrap_or(SmartShiftCfg {
        enabled: d.smartshift.unwrap_or(SMARTSHIFT_ENABLED),
        threshold: d.smartshift_threshold.unwrap_or(SMARTSHIFT_THRESHOLD),
    })
}

pub fn thumbwheel(saved: Option<&ThumbWheelCfg>, d: &Defaults) -> ThumbWheelCfg {
    saved.cloned().unwrap_or(ThumbWheelCfg {
        inverted: d.thumbwheel_invert.unwrap_or(false),
        interval: INTERVAL_DEFAULT,
        left: None,
        right: None,
    })
}

/// `text` with a "default" flag while the value is the factory one, not a saved one.
pub fn mark_default(text: &str, unmanaged: bool) -> String {
    match (unmanaged, text.is_empty()) {
        (false, _) => text.into(),
        (true, true) => tr("Default").into(),
        (true, false) => trf("{text} · default", &[("text", &text)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn factory() -> Defaults {
        Defaults {
            wheel_invert: Some(true),
            wheel_hires: Some(false),
            smartshift: Some(false),
            smartshift_threshold: Some(30),
            thumbwheel_invert: Some(true),
            ..Defaults::default()
        }
    }

    #[test]
    fn unmanaged_values_come_from_the_descriptor() {
        let w = wheel(None, &factory());
        assert_eq!((w.inverted, w.high_res), (true, false));
        let s = smartshift(None, &factory());
        assert_eq!((s.enabled, s.threshold), (false, 30));
        assert!(thumbwheel(None, &factory()).inverted);
    }

    #[test]
    fn without_a_descriptor_the_fallbacks_apply() {
        let none = Defaults::default();
        assert_eq!(wheel(None, &none).high_res, WHEEL_HIRES);
        assert_eq!(smartshift(None, &none).threshold, SMARTSHIFT_THRESHOLD);
        assert_eq!(thumbwheel(None, &none).interval, INTERVAL_DEFAULT);
    }

    #[test]
    fn saved_values_win_untouched() {
        let saved = SmartShiftCfg {
            enabled: true,
            threshold: 200,
        };
        assert_eq!(smartshift(Some(&saved), &factory()), saved);
        let thumb = ThumbWheelCfg {
            inverted: false,
            interval: 25,
            left: None,
            right: None,
        };
        assert_eq!(thumbwheel(Some(&thumb), &factory()), thumb);
    }

    #[test]
    fn default_flag() {
        assert_eq!(mark_default("Scrolling", false), "Scrolling");
        assert_eq!(mark_default("Scrolling", true), "Scrolling · default");
        assert_eq!(mark_default("", true), "Default");
        assert_eq!(mark_default("", false), "");
    }
}
