//! Grouping the same release returned by several indexers.
//! The rules live in docs/07-release-scoring.md, "Grouping sources".

use std::cmp::Ordering;

use crate::indexer::INDEXER_FLAG_FREELEECH;
use crate::scoring::{Protocol, normalize_release_title};

/// Two sizes within this percentage of the larger size count as the same
/// release.
const SIZE_MARGIN_PERCENT: u128 = 5;

/// The facts of one scored source used to group and order the sources of a
/// release.
#[derive(Debug, Clone, Copy)]
pub struct SourceFacts<'a> {
    /// Whether scoring accepted the source.
    pub accepted: bool,
    /// Position of the quality in the profile, higher is better.
    pub quality_rank: Option<usize>,
    /// Total custom format score for the profile.
    pub custom_format_score: i32,
    /// Higher wins: covered episode count for a season search, negated
    /// covered count for an episode search, and `0` for a movie.
    pub coverage: i64,
    /// Id of the indexer that returned the source.
    pub indexer_id: i32,
    /// Indexer priority; a lower number ranks first.
    pub indexer_priority: i32,
    pub protocol: Protocol,
    /// Raw release title.
    pub title: &'a str,
    /// Size in bytes, when the indexer reported one.
    pub size: Option<u64>,
    /// Lowercase torrent info hash, when the indexer reported one.
    pub info_hash: Option<&'a str>,
    /// Revision of the release: 1 for the original, 2 for PROPER or REPACK.
    pub version: u8,
    /// Reported seeders of a torrent.
    pub seeders: Option<u32>,
    /// Radarr indexer flags from the feed.
    pub indexer_flags: &'a [i32],
}

impl SourceFacts<'_> {
    fn is_freeleech(self) -> bool {
        self.indexer_flags.contains(&INDEXER_FLAG_FREELEECH)
    }
}

/// Groups sources of the same release and orders each group with the best
/// source first. Groups are ordered by the position of their best source in
/// `sources`. The returned indices point into `sources`.
#[must_use]
pub fn group_sources(sources: &[SourceFacts<'_>]) -> Vec<Vec<usize>> {
    let titles: Vec<Option<String>> = sources
        .iter()
        .map(|source| {
            let normalized = normalize_release_title(source.title);
            (!normalized.is_empty()).then_some(normalized)
        })
        .collect();
    let hashes: Vec<Option<&str>> = sources
        .iter()
        .map(|source| {
            source
                .info_hash
                .map(str::trim)
                .filter(|hash| !hash.is_empty())
        })
        .collect();

    let mut groups: Vec<Vec<usize>> = Vec::new();
    for index in 0..sources.len() {
        let mut placed = false;
        for group in &mut groups {
            if can_join_group(group, index, sources, &titles, &hashes) {
                group.push(index);
                placed = true;
                break;
            }
        }
        if !placed {
            groups.push(vec![index]);
        }
    }
    for group in &mut groups {
        group.sort_by(|left, right| compare_sources(sources[*left], sources[*right]));
    }
    groups.sort_by_key(|group| group[0]);
    groups
}

/// Whether `index` matches every member of `group`, comes from an indexer the
/// group does not hold yet and adds no second info hash.
fn can_join_group(
    group: &[usize],
    index: usize,
    sources: &[SourceFacts<'_>],
    titles: &[Option<String>],
    hashes: &[Option<&str>],
) -> bool {
    let source = &sources[index];
    if group
        .iter()
        .any(|&member| sources[member].indexer_id == source.indexer_id)
    {
        return false;
    }
    if let Some(hash) = hashes[index]
        && group
            .iter()
            .filter_map(|&member| hashes[member])
            .any(|existing| !existing.eq_ignore_ascii_case(hash))
    {
        return false;
    }
    group.iter().all(|&member| {
        same_release(
            &sources[member],
            source,
            titles[member].as_deref(),
            titles[index].as_deref(),
            hashes[member],
            hashes[index],
        )
    })
}

fn same_release(
    left: &SourceFacts<'_>,
    right: &SourceFacts<'_>,
    left_title: Option<&str>,
    right_title: Option<&str>,
    left_hash: Option<&str>,
    right_hash: Option<&str>,
) -> bool {
    if left.indexer_id == right.indexer_id
        || left.protocol != right.protocol
        || left.version != right.version
    {
        return false;
    }
    match (left_hash, right_hash) {
        (Some(left_hash), Some(right_hash)) => left_hash.eq_ignore_ascii_case(right_hash),
        _ => {
            left_title.is_some()
                && left_title == right_title
                && sizes_within_margin(left.size, right.size)
        }
    }
}

fn sizes_within_margin(left: Option<u64>, right: Option<u64>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    let larger = left.max(right);
    if larger == 0 {
        return false;
    }
    let difference = larger - left.min(right);
    u128::from(difference) * 100 <= u128::from(larger) * SIZE_MARGIN_PERCENT
}

fn compare_sources(left: SourceFacts<'_>, right: SourceFacts<'_>) -> Ordering {
    right
        .accepted
        .cmp(&left.accepted)
        .then_with(|| right.quality_rank.cmp(&left.quality_rank))
        .then_with(|| right.custom_format_score.cmp(&left.custom_format_score))
        .then_with(|| right.coverage.cmp(&left.coverage))
        .then_with(|| left.indexer_priority.cmp(&right.indexer_priority))
        .then_with(|| right.seeders.unwrap_or(0).cmp(&left.seeders.unwrap_or(0)))
        .then_with(|| right.is_freeleech().cmp(&left.is_freeleech()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREELEECH: [i32; 1] = [INDEXER_FLAG_FREELEECH];

    fn source<'a>(
        indexer_id: i32,
        title: &'a str,
        size: Option<u64>,
        hash: Option<&'a str>,
    ) -> SourceFacts<'a> {
        SourceFacts {
            accepted: true,
            quality_rank: Some(1),
            custom_format_score: 0,
            coverage: 0,
            indexer_id,
            indexer_priority: 25,
            protocol: Protocol::Torrent,
            title,
            size,
            info_hash: hash,
            version: 1,
            seeders: Some(10),
            indexer_flags: &[],
        }
    }

    #[test]
    fn same_info_hash_groups_sources_with_different_titles_and_sizes() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
                Some(8_000),
                Some("aabbccdd"),
            ),
            source(
                2,
                "The Matrix 1999 1080p BluRay x264 BETA",
                Some(20_000),
                Some("AABBCCDD"),
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0, 1]]);
    }

    #[test]
    fn normalized_title_and_close_size_group_sources_without_a_hash() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                None,
            ),
            source(
                2,
                "the matrix 1999 1080p bluray x264 group",
                Some(10_400),
                None,
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0, 1]]);
    }

    #[test]
    fn sizes_beyond_the_margin_stay_separate() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                None,
            ),
            source(
                2,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_600),
                None,
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0], vec![1]]);
    }

    #[test]
    fn size_chains_do_not_group_the_ends() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(1_000),
                None,
            ),
            source(
                2,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(1_050),
                None,
            ),
            source(
                3,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(1_100),
                None,
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0, 1], vec![2]]);
    }

    #[test]
    fn a_missing_hash_does_not_bridge_two_different_hashes() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                None,
            ),
            source(
                2,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("aaaaaaaa"),
            ),
            source(
                3,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("bbbbbbbb"),
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0, 1], vec![2]]);
    }

    #[test]
    fn zero_sizes_do_not_group_without_a_hash() {
        let sources = [
            source(1, "The.Matrix.1999.1080p.BluRay.x264-GROUP", Some(0), None),
            source(2, "The.Matrix.1999.1080p.BluRay.x264-GROUP", Some(0), None),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0], vec![1]]);
    }

    #[test]
    fn proper_and_repack_do_not_group_with_the_original() {
        let original = source(
            1,
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            Some(10_000),
            Some("aaaaaaaa"),
        );
        let proper = SourceFacts {
            version: 2,
            ..source(
                2,
                "The.Matrix.1999.PROPER.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("aaaaaaaa"),
            )
        };
        let repack = SourceFacts {
            version: 2,
            ..source(
                3,
                "The.Matrix.1999.REPACK.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("cccccccc"),
            )
        };
        assert_eq!(
            group_sources(&[original, proper, repack]),
            vec![vec![0], vec![1], vec![2]]
        );
    }

    #[test]
    fn torrent_and_usenet_sources_stay_separate() {
        let torrent = source(
            1,
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            Some(10_000),
            None,
        );
        let usenet = SourceFacts {
            indexer_id: 2,
            protocol: Protocol::Usenet,
            ..torrent
        };
        assert_eq!(group_sources(&[torrent, usenet]), vec![vec![0], vec![1]]);
    }

    #[test]
    fn different_info_hashes_stay_separate() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("aaaaaaaa"),
            ),
            source(
                2,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("bbbbbbbb"),
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0], vec![1]]);
    }

    #[test]
    fn missing_size_does_not_group_sources_without_a_hash() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                None,
            ),
            source(2, "The.Matrix.1999.1080p.BluRay.x264-GROUP", None, None),
            source(3, "The.Matrix.1999.1080p.BluRay.x264-GROUP", None, None),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0], vec![1], vec![2]]);
    }

    #[test]
    fn same_indexer_sources_stay_separate() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                None,
            ),
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                None,
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0], vec![1]]);
    }

    #[test]
    fn a_matching_source_from_an_indexers_own_group_stays_apart() {
        let sources = [
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("aaaaaaaa"),
            ),
            source(
                2,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("aaaaaaaa"),
            ),
            source(
                1,
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                Some(10_000),
                Some("aaaaaaaa"),
            ),
        ];
        assert_eq!(group_sources(&sources), vec![vec![0, 1], vec![2]]);
    }

    #[test]
    fn accepted_source_never_loses_to_a_rejected_source() {
        let accepted = source(
            1,
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            Some(10_000),
            Some("aaaaaaaa"),
        );
        let rejected = SourceFacts {
            accepted: false,
            indexer_id: 2,
            indexer_priority: 1,
            seeders: Some(500),
            indexer_flags: &FREELEECH,
            ..accepted
        };
        assert_eq!(group_sources(&[rejected, accepted]), vec![vec![1, 0]]);
    }

    #[test]
    fn source_order_uses_priority_seeders_and_freeleech() {
        let base = source(
            1,
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            Some(10_000),
            Some("aaaaaaaa"),
        );
        let low_priority_lose = SourceFacts {
            indexer_id: 2,
            indexer_priority: 25,
            seeders: Some(500),
            indexer_flags: &FREELEECH,
            ..base
        };
        let fewer_seeders = SourceFacts {
            indexer_id: 3,
            indexer_priority: 10,
            seeders: Some(20),
            ..base
        };
        let more_seeders = SourceFacts {
            indexer_id: 4,
            indexer_priority: 10,
            seeders: Some(80),
            ..base
        };
        let freeleech = SourceFacts {
            indexer_id: 5,
            indexer_priority: 10,
            seeders: Some(80),
            indexer_flags: &FREELEECH,
            ..base
        };
        assert_eq!(
            group_sources(&[low_priority_lose, fewer_seeders, more_seeders, freeleech]),
            vec![vec![3, 2, 1, 0]]
        );
    }

    #[test]
    fn source_order_prefers_quality_format_score_and_coverage_before_priority() {
        let base = source(
            1,
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            Some(10_000),
            Some("aaaaaaaa"),
        );
        let high_quality = SourceFacts {
            indexer_id: 2,
            indexer_priority: 50,
            quality_rank: Some(3),
            ..base
        };
        let high_score = SourceFacts {
            indexer_id: 3,
            indexer_priority: 50,
            custom_format_score: 500,
            ..base
        };
        let low_quality = SourceFacts {
            indexer_id: 4,
            indexer_priority: 1,
            quality_rank: Some(1),
            ..base
        };
        let high = SourceFacts {
            indexer_id: 5,
            indexer_priority: 50,
            quality_rank: Some(3),
            custom_format_score: 500,
            coverage: 7,
            ..base
        };
        assert_eq!(
            group_sources(&[low_quality, high_quality, high_score, high, base]),
            vec![vec![3, 1, 2, 0, 4]]
        );
    }
}
