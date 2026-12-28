import type { components } from './api/schema.js';
import type { MonitoredFilter, SortDirection, SortKey } from './library.js';

export type Show = components['schemas']['Show'];
export type Season = components['schemas']['Season'];
export type Episode = components['schemas']['Episode'];
export type EpisodeFile = components['schemas']['EpisodeFile'];
export type ShowLookup = components['schemas']['ShowLookup'];
export type ShowProfile = components['schemas']['ShowProfile'];

/** One release search target on the show page. */
export type TvSearchTarget =
	| { kind: 'episode'; episodeId: number; label: string }
	| { kind: 'season'; seasonNumber: number; label: string };

/** The files that cover an episode. A multi-episode file appears for each. */
export function filesForEpisode<T extends Pick<EpisodeFile, 'episodeIds'>>(
	files: readonly T[],
	episodeId: number
): T[] {
	return files.filter((file) => file.episodeIds.includes(episodeId));
}

/** The show-kind profiles in `profiles` that the show does not have yet. */
export function unattachedShowProfiles<T extends { id: number; mediaKind?: string }>(
	profiles: readonly T[],
	show: Pick<Show, 'profiles'>
): T[] {
	const attached = new Set(show.profiles.map((link) => link.qualityProfileId));
	return profiles.filter(
		(profile) => profile.mediaKind === 'show' && !attached.has(profile.id)
	);
}

export interface ShowFilters {
	text: string;
	monitored: MonitoredFilter;
}

export const noShowFilters: ShowFilters = {
	text: '',
	monitored: 'all'
};

/** Whether `id` can identify a show in the library. */
export function isValidShowId(id: number): boolean {
	return Number.isInteger(id) && id > 0;
}

/** The episode choices on add (`monitorOption` in the API). */
export const monitorOptionNames: Record<string, string> = {
	all: 'All episodes',
	future: 'Future episodes only',
	missing: 'Missing episodes only',
	none: 'No episodes'
};

/** The choices for episodes of seasons that air later (`monitorNewItems`). */
export const monitorNewItemsNames: Record<string, string> = {
	all: 'Monitor new items',
	none: 'Do not monitor new items'
};

/** How a show's series type is named in the UI. */
export const seriesTypeNames: Record<string, string> = {
	standard: 'Standard',
	daily: 'Daily',
	anime: 'Anime'
};

export function matchesShow(show: Show, filters: ShowFilters): boolean {
	const text = filters.text.trim().toLowerCase();
	if (
		text &&
		!`${show.title} ${show.originalTitle ?? ''} ${show.year}`.toLowerCase().includes(text)
	) {
		return false;
	}
	if (filters.monitored === 'monitored' && !show.monitored) return false;
	if (filters.monitored === 'unmonitored' && show.monitored) return false;
	return true;
}

const compare: Record<SortKey, (a: Show, b: Show) => number> = {
	title: (a, b) => a.sortTitle.localeCompare(b.sortTitle),
	year: (a, b) => a.year - b.year,
	added: (a, b) => a.addedAt.localeCompare(b.addedAt)
};

/** The shows that pass `filters`, in order. Never changes `shows`. */
export function visibleShows(
	shows: readonly Show[],
	filters: ShowFilters,
	sort: SortKey,
	direction: SortDirection
): Show[] {
	const sign = direction === 'asc' ? 1 : -1;
	return shows
		.filter((show) => matchesShow(show, filters))
		.sort((a, b) => sign * compare[sort](a, b) || a.sortTitle.localeCompare(b.sortTitle));
}

/** Season 0 holds specials; every other season is numbered. */
export function seasonLabel(seasonNumber: number): string {
	return seasonNumber === 0 ? 'Specials' : `Season ${seasonNumber}`;
}

/** `S01E02` for an episode row. */
export function episodeCode(episode: Pick<Episode, 'seasonNumber' | 'episodeNumber'>): string {
	const pad = (value: number) => String(value).padStart(2, '0');
	return `S${pad(episode.seasonNumber)}E${pad(episode.episodeNumber)}`;
}

/** How many episodes of a season are monitored. */
export function monitoredEpisodes(season: Season): number {
	return season.episodes.filter((episode) => episode.monitored).length;
}

/**
 * The season to open first: the newest numbered season, else the first
 * season, else null when the show has none.
 */
export function defaultOpenSeason(show: Pick<Show, 'seasons'>): number | null {
	const numbered = show.seasons.map((season) => season.seasonNumber).filter((n) => n > 0);
	if (numbered.length > 0) return Math.max(...numbered);
	return show.seasons[0]?.seasonNumber ?? null;
}

/** The library show a lookup result already is, by TMDB id, else by TVDB id. */
export function existingShow(shows: readonly Show[], lookup: ShowLookup): Show | undefined {
	return (
		shows.find((show) => show.tmdbId != null && show.tmdbId === lookup.tmdbId) ??
		(lookup.tvdbId != null
			? shows.find((show) => show.tvdbId === lookup.tvdbId)
			: undefined)
	);
}

/** A lookup result's year, from the first air date when `year` is missing. */
export function showLookupYear(result: ShowLookup): number | null {
	if (result.year != null) return result.year;
	const year = Number(result.firstAirDate?.slice(0, 4));
	return Number.isInteger(year) && year > 0 ? year : null;
}

/** The status line after an automatic search of a show. */
export function searchSummaryText(summary: { searched: number; grabbed: number }): string {
	const episodes = summary.searched === 1 ? '1 episode' : `${summary.searched} episodes`;
	const releases = summary.grabbed === 1 ? '1 release' : `${summary.grabbed} releases`;
	return `Searched ${episodes} and grabbed ${releases}.`;
}

/** A copy of the show with a new monitored state. Never changes `show`. */
export function withShowMonitored(show: Show, monitored: boolean): Show {
	return { ...show, monitored };
}

/** A copy with one season and all its episodes set to `monitored`. */
export function withSeasonMonitored(show: Show, seasonNumber: number, monitored: boolean): Show {
	return {
		...show,
		seasons: show.seasons.map((season) =>
			season.seasonNumber === seasonNumber
				? {
						...season,
						monitored,
						episodes: season.episodes.map((episode) => ({ ...episode, monitored }))
					}
				: season
		)
	};
}

/** A copy with one episode set to `monitored`. */
export function withEpisodeMonitored(show: Show, episodeId: number, monitored: boolean): Show {
	return {
		...show,
		seasons: show.seasons.map((season) => ({
			...season,
			episodes: season.episodes.map((episode) =>
				episode.id === episodeId ? { ...episode, monitored } : episode
			)
		}))
	};
}
