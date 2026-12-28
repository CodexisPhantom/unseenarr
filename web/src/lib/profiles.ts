import type { components } from './api/schema.js';
import type { CustomFormat } from './custom-formats.js';

export type ProfileItem = components['schemas']['ProfileItem'];
export type QualityProfile = components['schemas']['QualityProfile'];
export type ProfileFormatScore = components['schemas']['ProfileFormatScore'];
export type FormatScoreInput = components['schemas']['FormatScoreInput'];
export type ProfileQualitySize = components['schemas']['ProfileQualitySize'];

/** Radarr's quality ids and names in the default order, lowest first (crates/core/src/quality.rs). */
const qualities: readonly (readonly [number, string])[] = [
	[0, 'Unknown'],
	[24, 'WORKPRINT'],
	[25, 'CAM'],
	[26, 'TELESYNC'],
	[27, 'TELECINE'],
	[29, 'REGIONAL'],
	[28, 'DVDSCR'],
	[1, 'SDTV'],
	[2, 'DVD'],
	[23, 'DVD-R'],
	[8, 'WEBDL-480p'],
	[12, 'WEBRip-480p'],
	[20, 'Bluray-480p'],
	[21, 'Bluray-576p'],
	[4, 'HDTV-720p'],
	[5, 'WEBDL-720p'],
	[14, 'WEBRip-720p'],
	[6, 'Bluray-720p'],
	[9, 'HDTV-1080p'],
	[3, 'WEBDL-1080p'],
	[15, 'WEBRip-1080p'],
	[7, 'Bluray-1080p'],
	[30, 'Remux-1080p'],
	[16, 'HDTV-2160p'],
	[18, 'WEBDL-2160p'],
	[17, 'WEBRip-2160p'],
	[19, 'Bluray-2160p'],
	[31, 'Remux-2160p'],
	[22, 'BR-DISK'],
	[10, 'Raw-HD']
];

const qualityNames = new Map(qualities);

/** The WEBDL and WEBRip pair of a resolution is one group, as in the seeded profiles. */
const webGroups = [
	{ id: 1000, name: 'WEB 480p', qualityIds: [8, 12] },
	{ id: 1001, name: 'WEB 720p', qualityIds: [5, 14] },
	{ id: 1002, name: 'WEB 1080p', qualityIds: [3, 15] },
	{ id: 1003, name: 'WEB 2160p', qualityIds: [18, 17] }
];

const BLURAY_1080P = 7;

/** Group ids start here, as in Radarr, so a cutoff id names a quality or a group. */
export const GROUP_ID_MIN = 1000;

/** The id a cutoff uses for an item: the quality id or the group id. */
export function itemId(item: ProfileItem): number {
	return item.type === 'quality' ? item.qualityId : item.id;
}

export function qualityName(id: number): string {
	return qualityNames.get(id) ?? `Quality ${id}`;
}

export function itemName(item: ProfileItem): string {
	return item.type === 'quality' ? qualityName(item.qualityId) : item.name;
}

/** The members of a group, for a second line under its name. */
export function itemDetail(item: ProfileItem): string {
	return item.type === 'group' ? item.qualityIds.map(qualityName).join(', ') : '';
}

/** The TV qualities in Sonarr's default order, lowest first (docs/07-release-scoring.md). */
export const tvQualityIds: readonly number[] = [
	0, 1, 12, 8, 2, 20, 21, 4, 9, 10, 14, 5, 6, 15, 3, 7, 30, 16, 17, 18, 19, 31
];

/** Every TV quality allowed. The start of a new show profile. */
export function defaultTvItems(): ProfileItem[] {
	return tvQualityIds.map((qualityId) => ({ type: 'quality', qualityId, allowed: true }));
}

/** Every quality, nothing allowed except Bluray-1080p. The start of a new profile. */
export function defaultItems(): ProfileItem[] {
	const inGroup = new Set(webGroups.flatMap((group) => group.qualityIds));
	const items: ProfileItem[] = [];
	for (const [id] of qualities) {
		const group = webGroups.find((candidate) => candidate.qualityIds[0] === id);
		if (group) items.push({ type: 'group', allowed: false, ...group });
		else if (!inGroup.has(id))
			items.push({ type: 'quality', qualityId: id, allowed: id === BLURAY_1080P });
	}
	return items;
}

/** A copy of `items` with the entry at `from` moved to `to`. Out of range returns a copy. */
export function moveItem<T>(items: readonly T[], from: number, to: number): T[] {
	const copy = [...items];
	if (from < 0 || from >= copy.length) return copy;
	const target = Math.min(Math.max(to, 0), copy.length - 1);
	const [moved] = copy.splice(from, 1);
	copy.splice(target, 0, moved);
	return copy;
}

/**
 * The index a dragged row takes: the number of other rows whose centre is
 * above the pointer. `centres` holds the vertical centre of every row except
 * the dragged one, top to bottom.
 */
export function dropIndex(centres: readonly number[], pointerY: number): number {
	return centres.filter((centre) => pointerY > centre).length;
}

/** The items with the allowed flag of the entry at `index` set. */
export function setAllowed(items: readonly ProfileItem[], index: number, allowed: boolean) {
	return items.map((item, i) => (i === index ? { ...item, allowed } : item));
}

/** Items the cutoff can name: the allowed ones. */
export function cutoffChoices(items: readonly ProfileItem[]): ProfileItem[] {
	return items.filter((item) => item.allowed);
}

/**
 * The cutoff to keep after the items changed: the current one while it is
 * still allowed, otherwise the highest allowed item, or null when none is.
 */
export function resolveCutoff(items: readonly ProfileItem[], cutoff: number | null): number | null {
	const choices = cutoffChoices(items);
	if (cutoff !== null && choices.some((item) => itemId(item) === cutoff)) return cutoff;
	return choices.length ? itemId(choices[choices.length - 1]) : null;
}

/** The first group id from [`GROUP_ID_MIN`] that no item in `items` uses. */
export function nextGroupId(items: readonly ProfileItem[]): number {
	const used = new Set(items.filter((item) => item.type === 'group').map((item) => item.id));
	let id = GROUP_ID_MIN;
	while (used.has(id)) id += 1;
	return id;
}

/**
 * `items` with the standalone qualities in `qualityIds` grouped under `name`,
 * at the place of the first of them. Returns null when the group cannot be
 * formed: fewer than two qualities, a quality that is not a standalone item,
 * qualities that disagree on `allowed`, or a blank or taken group name.
 */
export function groupQualities(
	items: readonly ProfileItem[],
	qualityIds: readonly number[],
	name: string
): ProfileItem[] | null {
	const wanted = new Set(qualityIds);
	if (wanted.size < 2) return null;
	const trimmed = name.trim();
	if (!trimmed) return null;
	if (
		items.some(
			(item) => item.type === 'group' && item.name.trim().toLowerCase() === trimmed.toLowerCase()
		)
	)
		return null;
	const chosen = items.filter(
		(item): item is Extract<ProfileItem, { type: 'quality' }> =>
			item.type === 'quality' && wanted.has(item.qualityId)
	);
	if (chosen.length !== wanted.size) return null;
	const allowed = chosen[0].allowed;
	if (!chosen.every((item) => item.allowed === allowed)) return null;
	const group: ProfileItem = {
		type: 'group',
		id: nextGroupId(items),
		name: trimmed,
		qualityIds: chosen.map((item) => item.qualityId),
		allowed
	};
	let placed = false;
	return items.flatMap((item) => {
		if (item.type === 'quality' && wanted.has(item.qualityId)) {
			if (placed) return [];
			placed = true;
			return [group];
		}
		return [item];
	});
}

/** `items` with the group at `index` split back into its qualities, each keeping the group's `allowed`. */
export function ungroupItem(items: readonly ProfileItem[], index: number): ProfileItem[] {
	const target = items[index];
	if (!target || target.type !== 'group') return [...items];
	return items.flatMap((item, i) =>
		i === index
			? target.qualityIds.map((qualityId): ProfileItem => ({
					type: 'quality',
					qualityId,
					allowed: target.allowed
				}))
			: [item]
	);
}

/** `items` with the name of the group at `index` replaced. A quality item keeps its name. */
export function renameGroup(
	items: readonly ProfileItem[],
	index: number,
	name: string
): ProfileItem[] {
	return items.map((item, i) =>
		i === index && item.type === 'group' ? { ...item, name } : item
	);
}

/** The wording for a profile language in a table cell. */
export function languageLabel(language: string): string {
	if (language === 'any') return 'Any language';
	if (language === 'original') return 'Original language';
	return language;
}

export interface QualitySizeDraft {
	qualityId: number;
	minSize: number | null;
	preferredSize: number | null;
	maxSize: number | null;
}

export interface Draft {
	name: string;
	/** `movie` or `show`. Fixed once the profile exists. */
	mediaKind: string;
	upgradeAllowed: boolean;
	cutoff: number | null;
	items: ProfileItem[];
	minFormatScore: number;
	cutoffFormatScore: number;
	minUpgradeFormatScore: number;
	/** `any`, `original` or one language code such as `en`. */
	language: string;
	/** Protocol preference, or `null` to inherit the global setting. */
	protocolPreference: string | null;
	formatScores: ProfileFormatScore[];
	/** Size limits this profile sets, by quality. Empty uses the shared sizes. */
	qualitySizes: QualitySizeDraft[];
}

/** The protocol preferences a profile or the global setting can take. */
export const protocolPreferences: readonly (readonly [string, string])[] = [
	['none', 'No preference'],
	['prefer_usenet', 'Prefer Usenet'],
	['prefer_torrent', 'Prefer torrents'],
	['only_usenet', 'Usenet only'],
	['only_torrent', 'Torrents only']
];

const tvQualityIdSet = new Set(tvQualityIds);

/**
 * The first structural problem with `items`, as the server words it, or an
 * empty string: every quality once, group ids unique from 1000, group names
 * unique and not blank, and at least two qualities per group.
 */
function itemsProblem(items: readonly ProfileItem[]): string {
	const seenQualities = new Set<number>();
	const seenGroupIds = new Set<number>();
	const seenGroupNames = new Set<string>();
	for (const item of items) {
		const ids = item.type === 'group' ? item.qualityIds : [item.qualityId];
		if (item.type === 'group') {
			if (item.id < GROUP_ID_MIN || seenGroupIds.has(item.id))
				return 'Group ids must be unique and 1000 or more.';
			seenGroupIds.add(item.id);
			const name = item.name.trim().toLowerCase();
			if (!name || seenGroupNames.has(name)) return 'Group names must be unique and not empty.';
			seenGroupNames.add(name);
			if (item.qualityIds.length < 2) return `Group ${item.name.trim()} needs at least two qualities.`;
		}
		for (const id of ids) {
			if (!qualityNames.has(id)) return `Unknown quality ${id}.`;
			if (seenQualities.has(id)) return `Quality ${qualityName(id)} appears twice.`;
			seenQualities.add(id);
		}
	}
	return '';
}

/** The first rule the draft breaks, as the server words it, or an empty string. */
export function draftProblem(draft: Draft): string {
	if (draft.mediaKind !== 'movie' && draft.mediaKind !== 'show')
		return 'Choose whether this profile is for movies or TV shows.';
	if (draft.mediaKind === 'show') {
		const movieOnly = draft.items.some((item) =>
			item.type === 'quality'
				? !tvQualityIdSet.has(item.qualityId)
				: item.qualityIds.some((id) => !tvQualityIdSet.has(id))
		);
		if (movieOnly) return 'A show profile may allow only TV qualities.';
	}
	if (!draft.name.trim()) return 'The name must not be empty.';
	if (
		draft.language !== 'any' &&
		draft.language !== 'original' &&
		!/^[a-z]{2,3}$/.test(draft.language)
	)
		return 'Language must be `any`, `original` or a language code such as `en`.';
	if (!draft.items.some((item) => item.allowed)) return 'Allow at least one quality.';
	const groupProblem = itemsProblem(draft.items);
	if (groupProblem) return groupProblem;
	if (draft.cutoff === null) return 'Choose a cutoff.';
	if (!Number.isInteger(draft.minFormatScore)) return 'Minimum format score must be a whole number.';
	if (!Number.isInteger(draft.cutoffFormatScore))
		return 'Upgrade until score must be a whole number.';
	if (!Number.isInteger(draft.minUpgradeFormatScore) || draft.minUpgradeFormatScore < 1)
		return 'Minimum upgrade gain must be at least 1.';
	if (draft.formatScores.some((entry) => !Number.isInteger(entry.score)))
		return 'Custom format scores must be whole numbers.';
	return qualitySizesProblem(draft.mediaKind, draft.qualitySizes);
}

/** The first size rule the draft breaks, or an empty string. */
export function qualitySizesProblem(
	mediaKind: string,
	sizes: readonly QualitySizeDraft[]
): string {
	const seen = new Set<number>();
	for (const entry of sizes) {
		if (!qualityNames.has(entry.qualityId)) return `Unknown quality ${entry.qualityId}.`;
		if (mediaKind === 'show' && !tvQualityIdSet.has(entry.qualityId))
			return 'A show profile may only set sizes for TV qualities.';
		const name = qualityName(entry.qualityId);
		if (seen.has(entry.qualityId)) return `Quality ${name} appears twice.`;
		seen.add(entry.qualityId);
		const { minSize, preferredSize, maxSize } = entry;
		if (minSize === null || !Number.isFinite(minSize) || minSize < 0)
			return `The minimum size of ${name} must be 0 or more.`;
		if (maxSize !== null && (!Number.isFinite(maxSize) || maxSize <= 0))
			return `The maximum size of ${name} must be more than 0, or empty for no limit.`;
		if (maxSize !== null && maxSize < minSize)
			return `The maximum size of ${name} must not be below the minimum.`;
		if (preferredSize !== null && (!Number.isFinite(preferredSize) || preferredSize < minSize))
			return `The preferred size of ${name} must not be below the minimum.`;
		if (preferredSize !== null && maxSize !== null && preferredSize > maxSize)
			return `The preferred size of ${name} must not be above the maximum.`;
	}
	return '';
}

/** Score rows for the custom formats of `mediaKind`, each starting at 0. */
export function formatScoresForKind(
	formats: readonly CustomFormat[],
	mediaKind: string
): ProfileFormatScore[] {
	return formats
		.filter((format) => format.mediaKind === mediaKind)
		.map((format) => ({ customFormatId: format.id, name: format.name, score: 0 }));
}

export function draftOf(
	profile: QualityProfile | null,
	formats: readonly CustomFormat[] = []
): Draft {
	if (!profile) {
		const items = defaultItems();
		return {
			name: '',
			mediaKind: 'movie',
			upgradeAllowed: true,
			cutoff: resolveCutoff(items, BLURAY_1080P),
			items,
			minFormatScore: 0,
			cutoffFormatScore: 0,
			minUpgradeFormatScore: 1,
			language: 'any',
			protocolPreference: null,
			formatScores: formatScoresForKind(formats, 'movie'),
			qualitySizes: []
		};
	}
	return {
		name: profile.name,
		mediaKind: profile.mediaKind ?? 'movie',
		upgradeAllowed: profile.upgradeAllowed,
		cutoff: resolveCutoff(profile.items, profile.cutoff),
		items: structuredClone(profile.items),
		minFormatScore: profile.minFormatScore ?? 0,
		cutoffFormatScore: profile.cutoffFormatScore ?? 0,
		minUpgradeFormatScore: profile.minUpgradeFormatScore ?? 1,
		language: profile.language ?? 'any',
		protocolPreference: profile.protocolPreference ?? null,
		formatScores: (profile.formatScores ?? []).map((entry) => ({ ...entry })),
		qualitySizes: (profile.qualitySizes ?? []).map((entry) => ({
			qualityId: entry.qualityId,
			minSize: entry.minSize,
			preferredSize: entry.preferredSize ?? null,
			maxSize: entry.maxSize ?? null
		}))
	};
}

/** Returns a copy of `scores` with the score for `customFormatId` updated. */
export function setFormatScore(
	scores: readonly ProfileFormatScore[],
	customFormatId: number,
	score: number
): ProfileFormatScore[] {
	return scores.map((entry) =>
		entry.customFormatId === customFormatId ? { ...entry, score } : entry
	);
}

/** Non-zero score assignments ready for POST/PATCH requests. */
export function formatScorePayload(scores: readonly ProfileFormatScore[]): FormatScoreInput[] {
	return scores
		.filter((entry) => entry.score !== 0)
		.map(({ customFormatId, score }) => ({ customFormatId, score }));
}

/** Profile size overrides ready for POST/PATCH requests. */
export function qualitySizePayload(sizes: readonly QualitySizeDraft[]): ProfileQualitySize[] {
	return sizes.map((entry) => {
		if (entry.minSize === null) throw new Error('Every profile quality size needs a minimum.');
		return {
			qualityId: entry.qualityId,
			minSize: entry.minSize,
			preferredSize: entry.preferredSize,
			maxSize: entry.maxSize
		};
	});
}

/** Replaces the size override for one quality, or adds it. */
export function setProfileQualitySize(
	sizes: readonly QualitySizeDraft[],
	entry: QualitySizeDraft
): QualitySizeDraft[] {
	const found = sizes.some((candidate) => candidate.qualityId === entry.qualityId);
	return found
		? sizes.map((candidate) => (candidate.qualityId === entry.qualityId ? entry : candidate))
		: [...sizes, entry];
}

export interface QualitySizeRow {
	qualityId: number;
	name: string;
	minSize: number | null;
	preferredSize: number | null;
	maxSize: number | null;
	source: 'profile' | 'shared';
}

/** The size rows for the qualities this profile allows, plus any overridden ones. */
export function qualitySizeRows(
	items: readonly ProfileItem[],
	overrides: readonly QualitySizeDraft[],
	shared: readonly { qualityId: number; name: string; minSize: number; preferredSize?: number | null; maxSize?: number | null }[]
): QualitySizeRow[] {
	const allowed: number[] = [];
	for (const item of items) {
		if (!item.allowed) continue;
		if (item.type === 'quality') allowed.push(item.qualityId);
		else allowed.push(...item.qualityIds);
	}
	for (const override of overrides) {
		if (!allowed.includes(override.qualityId)) allowed.push(override.qualityId);
	}
	const sharedById = new Map(shared.map((entry) => [entry.qualityId, entry]));
	const overrideById = new Map(overrides.map((entry) => [entry.qualityId, entry]));
	return allowed.flatMap((qualityId) => {
		const override = overrideById.get(qualityId);
		const base = sharedById.get(qualityId);
		const values = override
			? override
			: base
				? {
						qualityId,
						minSize: base.minSize,
						preferredSize: base.preferredSize ?? null,
						maxSize: base.maxSize ?? null
					}
				: null;
		if (!values) return [];
		return [
			{
				qualityId,
				name: base?.name ?? qualityName(qualityId),
				minSize: values.minSize,
				preferredSize: values.preferredSize,
				maxSize: values.maxSize,
				source: override ? 'profile' : 'shared'
			}
		];
	});
}

/** Allowed names in list order, for a table cell. */
export function allowedSummary(items: readonly ProfileItem[]): string {
	return cutoffChoices(items).map(itemName).join(', ');
}

/** Cutoff name for a table cell. */
export function cutoffName(profile: Pick<QualityProfile, 'items' | 'cutoff'>): string {
	const match = profile.items.find((item) => itemId(item) === profile.cutoff);
	return match ? itemName(match) : qualityName(profile.cutoff);
}

/** Short summary of custom format scoring on a profile, for a table cell. */
export function formatScoreSummary(
	profile: Pick<QualityProfile, 'minFormatScore' | 'cutoffFormatScore' | 'formatScores'>
): string {
	const scored = (profile.formatScores ?? []).filter((entry) => entry.score !== 0).length;
	const parts: string[] = [];
	if (scored > 0) parts.push(`${scored} scored`);
	if (profile.minFormatScore !== 0) parts.push(`min ${profile.minFormatScore}`);
	if (profile.cutoffFormatScore !== 0) parts.push(`cutoff ${profile.cutoffFormatScore}`);
	return parts.length > 0 ? parts.join(' · ') : '—';
}
