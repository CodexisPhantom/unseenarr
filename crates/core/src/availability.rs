//! Whether a movie has reached its minimum availability
//! (docs/03-domain-model.md, docs/06-state-machines.md).
//!
//! The dates are TMDB's, stored as ISO 8601 text on the movie. Only the date
//! part matters: a movie is available from the start of its release day.

/// Whether `minimum_availability` is reached on `today` (`YYYY-MM-DD`).
///
/// `announced` is always reached. `inCinemas` needs the cinema date.
/// `released` needs the digital or the physical release date; either one is
/// enough. A missing date is not reached.
#[must_use]
pub fn is_available(
    minimum_availability: &str,
    in_cinemas: Option<&str>,
    digital_release: Option<&str>,
    physical_release: Option<&str>,
    today: &str,
) -> bool {
    let reached = |date: Option<&str>| date.is_some_and(|date| day(date) <= today);
    match minimum_availability {
        "announced" => true,
        "inCinemas" => reached(in_cinemas),
        _ => reached(digital_release) || reached(physical_release),
    }
}

/// The `YYYY-MM-DD` part of a stored date.
fn day(date: &str) -> &str {
    date.get(..10).unwrap_or(date)
}

#[cfg(test)]
mod tests {
    use super::is_available;

    const TODAY: &str = "2026-11-30";

    #[test]
    fn announced_is_always_available() {
        assert!(is_available("announced", None, None, None, TODAY));
    }

    #[test]
    fn in_cinemas_needs_the_cinema_date() {
        assert!(!is_available("inCinemas", None, None, None, TODAY));
        assert!(is_available(
            "inCinemas",
            Some("2026-11-01"),
            None,
            None,
            TODAY
        ));
        assert!(!is_available(
            "inCinemas",
            Some("2026-12-01"),
            None,
            None,
            TODAY
        ));
    }

    #[test]
    fn released_needs_a_digital_or_physical_date() {
        assert!(!is_available(
            "released",
            Some("2026-11-01"),
            None,
            None,
            TODAY
        ));
        assert!(is_available(
            "released",
            None,
            Some("2026-11-30T00:00:00.000Z"),
            None,
            TODAY
        ));
        assert!(is_available(
            "released",
            None,
            None,
            Some("2026-11-01"),
            TODAY
        ));
        assert!(!is_available(
            "released",
            None,
            Some("2026-12-01"),
            None,
            TODAY
        ));
    }

    #[test]
    fn the_day_itself_counts() {
        assert!(is_available("released", None, Some(TODAY), None, TODAY));
    }

    #[test]
    fn an_unknown_availability_follows_released() {
        assert!(!is_available("whenever", None, None, None, TODAY));
        assert!(is_available(
            "whenever",
            None,
            Some("2026-01-01"),
            None,
            TODAY
        ));
    }
}
