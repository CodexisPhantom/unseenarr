//! Seeding obligations of grabbed torrents (issue #738,
//! docs/06-state-machines.md).
//!
//! An obligation stores the minimum ratio and seed time a tracker requires.
//! The indexer's own seed rules override the values the indexer reported for
//! the release or definition. Time only counts while the client reports the
//! torrent complete and seeding or stopped after seeding.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::qbittorrent::Torrent;

/// Parses a minimum ratio from feed or definition text. Non-finite and
/// negative values are rejected.
#[must_use]
pub fn parse_minimum_ratio(text: &str) -> Option<f64> {
    let ratio = text.trim().parse::<f64>().ok()?;
    (ratio.is_finite() && ratio >= 0.0).then_some(ratio)
}

/// Parses a minimum seed time in seconds from feed or definition text.
/// Fractional seconds round up so the minimum is never shortened, and values
/// beyond `i64::MAX` are rejected.
#[must_use]
pub fn parse_seed_time_seconds(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Ok(seconds) = text.parse::<i64>() {
        return (seconds >= 0).then_some(seconds);
    }
    let seconds = text.parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let rounded = seconds.ceil();
    // `i64::MAX as f64` rounds up to 2^63, so compare against that limit.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    (rounded < LIMIT).then_some(rounded as i64)
}

/// How a ratio and a seed time minimum combine when both are present.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeedRule {
    /// Meeting the ratio or the seed time is enough.
    Either,
    /// Both the ratio and the seed time are required.
    #[default]
    Both,
}

impl SeedRule {
    /// The stored name of the rule.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Either => "either",
            Self::Both => "both",
        }
    }

    /// Parses the stored name of the rule.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "either" => Some(Self::Either),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

impl fmt::Display for SeedRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The seeding obligation stored with a torrent download.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedObligation {
    /// Minimum upload ratio, when one applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_ratio: Option<f64>,
    /// Minimum seeding time in seconds, when one applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_seed_time_seconds: Option<i64>,
    /// Whether meeting either minimum or both minimums satisfies the rule.
    #[serde(default)]
    pub rule: SeedRule,
}

impl SeedObligation {
    /// Builds an obligation from its minimums. Negative or non-finite
    /// minimums are ignored, and an obligation without either minimum is
    /// `None`.
    #[must_use]
    pub fn new(
        minimum_ratio: Option<f64>,
        minimum_seed_time_seconds: Option<i64>,
        rule: SeedRule,
    ) -> Option<Self> {
        let minimum_ratio = minimum_ratio.filter(|ratio| ratio.is_finite() && *ratio >= 0.0);
        let minimum_seed_time_seconds = minimum_seed_time_seconds.filter(|seconds| *seconds >= 0);
        if minimum_ratio.is_none() && minimum_seed_time_seconds.is_none() {
            return None;
        }
        Some(Self {
            minimum_ratio,
            minimum_seed_time_seconds,
            rule,
        })
    }

    /// Combines the minimums reported by the feed or definition with the
    /// indexer's override rules. A set indexer goal replaces the reported
    /// minimum.
    #[must_use]
    pub fn resolve(
        reported_ratio: Option<f64>,
        reported_seed_time_seconds: Option<i64>,
        override_ratio: Option<f64>,
        override_seed_time_minutes: Option<i32>,
        rule: SeedRule,
    ) -> Option<Self> {
        let ratio = override_ratio.or(reported_ratio);
        let time = override_seed_time_minutes
            .map(|minutes| i64::from(minutes).saturating_mul(60))
            .or(reported_seed_time_seconds);
        Self::new(ratio, time, rule)
    }

    /// Whether `torrent` meets the obligation. An incomplete torrent never
    /// meets it. The seed time is the client-reported seeding time and counts
    /// only while the client reports the torrent complete in a seeding or
    /// completed state.
    #[must_use]
    pub fn is_met_by(&self, torrent: &Torrent) -> bool {
        if !torrent.progress.is_finite() || torrent.progress < 1.0 {
            return false;
        }
        let ratio_met = self
            .minimum_ratio
            .is_none_or(|minimum| torrent.ratio.is_finite() && torrent.ratio >= minimum);
        let time_met = self.minimum_seed_time_seconds.is_none_or(|minimum| {
            torrent.is_complete_for_seeding() && torrent.seeding_time >= minimum
        });
        if self.minimum_ratio.is_some() && self.minimum_seed_time_seconds.is_some() {
            match self.rule {
                SeedRule::Either => ratio_met || time_met,
                SeedRule::Both => ratio_met && time_met,
            }
        } else {
            ratio_met && time_met
        }
    }
}

impl fmt::Display for SeedObligation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.minimum_ratio, self.minimum_seed_time_seconds) {
            (Some(ratio), Some(seconds)) if self.rule == SeedRule::Either => {
                write!(
                    f,
                    "minimum ratio {ratio} or minimum seed time {seconds} seconds"
                )
            }
            (Some(ratio), Some(seconds)) => {
                write!(
                    f,
                    "minimum ratio {ratio} and minimum seed time {seconds} seconds"
                )
            }
            (Some(ratio), None) => write!(f, "minimum ratio {ratio}"),
            (None, Some(seconds)) => write!(f, "minimum seed time {seconds} seconds"),
            (None, None) => f.write_str("no seeding requirement"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn torrent(state: &str, progress: f64, ratio: f64, seeding_time: i64) -> Torrent {
        Torrent {
            state: state.to_owned(),
            progress,
            ratio,
            seeding_time,
            ..Torrent::default()
        }
    }

    #[test]
    fn both_needs_ratio_and_time() {
        let obligation = SeedObligation::new(Some(1.5), Some(72 * 3600), SeedRule::Both).unwrap();
        assert!(!obligation.is_met_by(&torrent("uploading", 1.0, 1.5, 10)));
        assert!(!obligation.is_met_by(&torrent("uploading", 1.0, 1.0, 72 * 3600)));
        assert!(obligation.is_met_by(&torrent("pausedUP", 1.0, 1.5, 72 * 3600)));
    }

    #[test]
    fn either_is_met_by_ratio_or_time_alone() {
        let obligation = SeedObligation::new(Some(1.5), Some(72 * 3600), SeedRule::Either).unwrap();
        assert!(obligation.is_met_by(&torrent("uploading", 1.0, 1.5, 0)));
        assert!(obligation.is_met_by(&torrent("uploading", 1.0, 0.0, 72 * 3600)));
        assert!(!obligation.is_met_by(&torrent("uploading", 1.0, 1.4, 72 * 3600 - 1)));
        assert!(
            !obligation.is_met_by(&torrent("downloading", 0.5, 1.5, 72 * 3600)),
            "an incomplete torrent does not meet the obligation"
        );
    }

    #[test]
    fn parsing_minimums_ignores_bad_values_and_rounds_time_up() {
        assert_eq!(parse_minimum_ratio(" 1.5 "), Some(1.5));
        assert_eq!(parse_minimum_ratio("-1"), None);
        assert_eq!(parse_minimum_ratio("NaN"), None);
        assert_eq!(parse_minimum_ratio("soon"), None);
        assert_eq!(parse_seed_time_seconds("172800"), Some(172_800));
        assert_eq!(parse_seed_time_seconds("3600.9"), Some(3_601));
        assert_eq!(parse_seed_time_seconds("0"), Some(0));
        assert_eq!(parse_seed_time_seconds("-5"), None);
        assert_eq!(parse_seed_time_seconds("1e20"), None);
        assert_eq!(parse_seed_time_seconds("inf"), None);
    }

    #[test]
    fn display_names_the_requirement() {
        let both = SeedObligation::new(Some(1.5), Some(3600), SeedRule::Both).unwrap();
        assert_eq!(
            both.to_string(),
            "minimum ratio 1.5 and minimum seed time 3600 seconds"
        );
        let either = SeedObligation::new(Some(1.5), Some(3600), SeedRule::Either).unwrap();
        assert_eq!(
            either.to_string(),
            "minimum ratio 1.5 or minimum seed time 3600 seconds"
        );
        assert_eq!(
            SeedObligation::new(Some(1.0), None, SeedRule::Both)
                .unwrap()
                .to_string(),
            "minimum ratio 1"
        );
        assert_eq!(
            SeedObligation::new(None, Some(60), SeedRule::Both)
                .unwrap()
                .to_string(),
            "minimum seed time 60 seconds"
        );
    }

    #[test]
    fn a_single_minimum_is_required_whatever_the_rule() {
        let ratio_only = SeedObligation::new(Some(1.5), None, SeedRule::Either).unwrap();
        assert!(ratio_only.is_met_by(&torrent("uploading", 1.0, 1.5, 0)));
        assert!(!ratio_only.is_met_by(&torrent("uploading", 1.0, 1.4, 1_000_000)));
        let time_only = SeedObligation::new(None, Some(3600), SeedRule::Both).unwrap();
        assert!(time_only.is_met_by(&torrent("uploading", 1.0, 0.0, 3600)));
        assert!(!time_only.is_met_by(&torrent("uploading", 1.0, 10.0, 3599)));
    }

    #[test]
    fn time_counts_only_while_the_client_reports_seeding() {
        let obligation = SeedObligation::new(None, Some(3600), SeedRule::Both).unwrap();
        for state in ["downloading", "pausedDL", "checkingUP", "moving", "error"] {
            assert!(
                !obligation.is_met_by(&torrent(state, 1.0, 0.0, 10_000)),
                "{state}"
            );
        }
        for state in [
            "uploading",
            "stalledUP",
            "forcedUP",
            "queuedUP",
            "pausedUP",
            "stoppedUP",
        ] {
            assert!(
                obligation.is_met_by(&torrent(state, 1.0, 0.0, 3600)),
                "{state}"
            );
        }
        assert!(!obligation.is_met_by(&torrent("uploading", 0.5, 0.0, 3600)));
    }

    #[test]
    fn resolving_prefers_the_indexer_override_and_ignores_empty_values() {
        let resolved = SeedObligation::resolve(
            Some(1.0),
            Some(172_800),
            Some(2.0),
            Some(90),
            SeedRule::Either,
        )
        .unwrap();
        assert_eq!(resolved.minimum_ratio, Some(2.0));
        assert_eq!(resolved.minimum_seed_time_seconds, Some(90 * 60));
        assert_eq!(resolved.rule, SeedRule::Either);
        let inherited =
            SeedObligation::resolve(Some(1.0), Some(172_800), None, None, SeedRule::Both).unwrap();
        assert_eq!(inherited.minimum_ratio, Some(1.0));
        assert_eq!(inherited.minimum_seed_time_seconds, Some(172_800));
        assert_eq!(
            SeedObligation::resolve(None, None, None, None, SeedRule::Both),
            None
        );
        assert_eq!(
            SeedObligation::resolve(Some(-1.0), None, Some(f64::NAN), None, SeedRule::Both),
            None
        );
    }

    #[test]
    fn stored_json_round_trips() {
        let obligation = SeedObligation::new(Some(1.5), Some(3600), SeedRule::Either).unwrap();
        let json = serde_json::to_value(obligation).unwrap();
        assert_eq!(json["rule"], "either");
        assert_eq!(json["minimumRatio"], 1.5);
        assert_eq!(json["minimumSeedTimeSeconds"], 3600);
        assert_eq!(
            serde_json::from_value::<SeedObligation>(json).unwrap(),
            obligation
        );
    }
}
