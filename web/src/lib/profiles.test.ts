import { describe, expect, it } from 'vite-plus/test';
import type { CustomFormat } from './custom-formats.js';
import {
	allowedSummary,
	cutoffName,
	defaultItems,
	defaultTvItems,
	draftOf,
	draftProblem,
	dropIndex,
	formatScorePayload,
	formatScoreSummary,
	formatScoresForKind,
	groupQualities,
	itemDetail,
	itemId,
	itemName,
	languageLabel,
	moveItem,
	nextGroupId,
	qualityName,
	qualitySizePayload,
	qualitySizeRows,
	qualitySizesProblem,
	renameGroup,
	resolveCutoff,
	setAllowed,
	setFormatScore,
	ungroupItem,
	type ProfileFormatScore,
	type ProfileItem,
	type QualityProfile
} from './profiles.js';

const quality = (qualityId: number, allowed: boolean): ProfileItem => ({
	type: 'quality',
	qualityId,
	allowed
});
const group: ProfileItem = {
	type: 'group',
	id: 1002,
	name: 'WEB 1080p',
	qualityIds: [3, 15],
	allowed: true
};

describe('names', () => {
	it('names qualities, groups and unknown ids', () => {
		expect(qualityName(7)).toBe('Bluray-1080p');
		expect(qualityName(999)).toBe('Quality 999');
		expect(itemName(group)).toBe('WEB 1080p');
		expect(itemId(group)).toBe(1002);
		expect(itemId(quality(7, true))).toBe(7);
		expect(itemDetail(group)).toBe('WEBDL-1080p, WEBRip-1080p');
		expect(itemDetail(quality(7, true))).toBe('');
	});
});

describe('defaultItems', () => {
	const items = defaultItems();

	it('lists every quality once, with the four web pairs as groups', () => {
		const ids = items.flatMap((item) =>
			item.type === 'quality' ? [item.qualityId] : item.qualityIds
		);
		expect(new Set(ids).size).toBe(30);
		expect(ids).toHaveLength(30);
		expect(items.filter((item) => item.type === 'group').map(itemId)).toEqual([
			1000, 1001, 1002, 1003
		]);
	});

	it('allows Bluray-1080p only', () => {
		expect(items.filter((item) => item.allowed).map(itemId)).toEqual([7]);
	});
});

describe('moveItem', () => {
	it('moves down and up', () => {
		expect(moveItem(['a', 'b', 'c'], 0, 2)).toEqual(['b', 'c', 'a']);
		expect(moveItem(['a', 'b', 'c'], 2, 0)).toEqual(['c', 'a', 'b']);
	});

	it('clamps the target and ignores a bad source', () => {
		expect(moveItem(['a', 'b', 'c'], 0, 9)).toEqual(['b', 'c', 'a']);
		expect(moveItem(['a', 'b', 'c'], 1, -4)).toEqual(['b', 'a', 'c']);
		expect(moveItem(['a', 'b'], 5, 0)).toEqual(['a', 'b']);
	});

	it('does not change the input', () => {
		const input = ['a', 'b'];
		moveItem(input, 0, 1);
		expect(input).toEqual(['a', 'b']);
	});
});

describe('dropIndex', () => {
	// Centres of the three rows that are not dragged.
	const centres = [10, 30, 50];

	it('counts the other rows above the pointer', () => {
		expect(dropIndex(centres, 0)).toBe(0);
		expect(dropIndex(centres, 20)).toBe(1);
		expect(dropIndex(centres, 500)).toBe(3);
		expect(dropIndex([], 5)).toBe(0);
	});
});

describe('cutoff', () => {
	const items = [quality(4, true), quality(5, false), quality(7, true)];

	it('keeps an allowed cutoff', () => {
		expect(resolveCutoff(items, 4)).toBe(4);
	});

	it('falls back to the highest allowed item', () => {
		expect(resolveCutoff(items, 5)).toBe(7);
		expect(resolveCutoff(items, null)).toBe(7);
		expect(resolveCutoff(setAllowed(items, 2, false), 7)).toBe(4);
	});

	it('is null when nothing is allowed', () => {
		expect(resolveCutoff([quality(4, false)], 4)).toBeNull();
	});
});

describe('setAllowed', () => {
	it('changes one entry and leaves the rest', () => {
		const items = [quality(4, false), quality(5, false)];
		expect(setAllowed(items, 1, true).map((item) => item.allowed)).toEqual([false, true]);
		expect(items[1].allowed).toBe(false);
	});
});

describe('draftProblem', () => {
	const ok = {
		name: 'HD',
		mediaKind: 'movie',
		upgradeAllowed: true,
		cutoff: 7,
		items: [quality(7, true)],
		minFormatScore: 0,
		cutoffFormatScore: 0,
		minUpgradeFormatScore: 1,
		language: 'any',
		protocolPreference: null,
		formatScores: [] as ProfileFormatScore[],
		qualitySizes: []
	};

	it('accepts a complete draft', () => {
		expect(draftProblem(ok)).toBe('');
	});

	it('names the first broken rule', () => {
		expect(draftProblem({ ...ok, name: '  ' })).toMatch(/name/);
		expect(draftProblem({ ...ok, items: [quality(7, false)] })).toMatch(/at least one/);
		expect(draftProblem({ ...ok, cutoff: null })).toMatch(/cutoff/);
		for (const language of ['', 'English', 'EN', 'e', 'eng1'])
			expect(draftProblem({ ...ok, language }), language).toMatch(/Language/);
		for (const language of ['any', 'original', 'en', 'fra'])
			expect(draftProblem({ ...ok, language }), language).toBe('');
		expect(draftProblem({ ...ok, minFormatScore: 1.5 })).toMatch(/whole number/);
		expect(draftProblem({ ...ok, cutoffFormatScore: Number.NaN })).toMatch(/whole number/);
		expect(draftProblem({ ...ok, minUpgradeFormatScore: 0 })).toMatch(/at least 1/);
		expect(
			draftProblem({
				...ok,
				formatScores: [{ customFormatId: 1, name: 'HDR', score: 1.5 }]
			})
		).toMatch(/whole numbers/);
	});
});

describe('draftOf', () => {
	const formats = [
		{ id: 2, name: 'HDR', mediaKind: 'movie' },
		{ id: 3, name: 'x265', mediaKind: 'show' }
	] as CustomFormat[];

	it('starts a new profile with a valid draft and score rows only for movies', () => {
		const draft = draftOf(null, formats);
		expect(draft.name).toBe('');
		expect(draft.mediaKind).toBe('movie');
		expect(draft.cutoff).toBe(7);
		expect(draft.minFormatScore).toBe(0);
		expect(draft.cutoffFormatScore).toBe(0);
		expect(draft.minUpgradeFormatScore).toBe(1);
		expect(draft.language).toBe('any');
		// A new profile inherits the global protocol preference.
		expect(draft.protocolPreference).toBeNull();
		expect(draft.formatScores).toEqual([{ customFormatId: 2, name: 'HDR', score: 0 }]);
		expect(draftProblem({ ...draft, name: 'x' })).toBe('');
	});

	it('builds format score rows by kind with score zero', () => {
		expect(formatScoresForKind(formats, 'movie')).toEqual([
			{ customFormatId: 2, name: 'HDR', score: 0 }
		]);
		expect(formatScoresForKind(formats, 'show')).toEqual([
			{ customFormatId: 3, name: 'x265', score: 0 }
		]);
	});

	it('copies an existing profile including format scores', () => {
		const profile = {
			name: 'HD',
			upgradeAllowed: false,
			cutoff: 1002,
			items: [quality(7, true), group],
			minFormatScore: 50,
			cutoffFormatScore: 500,
			minUpgradeFormatScore: 25,
			language: 'fr',
			protocolPreference: 'only_torrent',
			formatScores: [{ customFormatId: 1, name: 'HDR', score: 300 }],
			qualitySizes: [
				{
					qualityId: 7,
					minSize: 5,
					preferredSize: 95,
					maxSize: 100
				}
			]
		} as QualityProfile;
		const draft = draftOf(profile, formats);
		expect(draft).toMatchObject({
			name: 'HD',
			upgradeAllowed: false,
			cutoff: 1002,
			minFormatScore: 50,
			cutoffFormatScore: 500,
			minUpgradeFormatScore: 25,
			language: 'fr',
			protocolPreference: 'only_torrent',
			formatScores: [{ customFormatId: 1, name: 'HDR', score: 300 }],
			qualitySizes: [
				{
					qualityId: 7,
					minSize: 5,
					preferredSize: 95,
					maxSize: 100
				}
			]
		});
		draft.items[0].allowed = false;
		draft.formatScores[0].score = 0;
		expect(profile.items[0].allowed).toBe(true);
		expect(profile.formatScores[0].score).toBe(300);
	});
});

describe('format scores helpers', () => {
	const scores: ProfileFormatScore[] = [
		{ customFormatId: 1, name: 'HDR', score: 500 },
		{ customFormatId: 2, name: 'x265', score: 0 }
	];

	it('updates a single format score without mutating input', () => {
		const next = setFormatScore(scores, 2, -100);
		expect(next).toEqual([
			{ customFormatId: 1, name: 'HDR', score: 500 },
			{ customFormatId: 2, name: 'x265', score: -100 }
		]);
		expect(scores[1].score).toBe(0);
	});

	it('filters zero scores from the request payload', () => {
		expect(formatScorePayload(scores)).toEqual([{ customFormatId: 1, score: 500 }]);
	});

	it('summarises format scores for the table', () => {
		expect(
			formatScoreSummary({
				minFormatScore: 0,
				cutoffFormatScore: 0,
				formatScores: [{ customFormatId: 1, name: 'HDR', score: 0 }]
			})
		).toBe('—');
		expect(
			formatScoreSummary({
				minFormatScore: 100,
				cutoffFormatScore: 500,
				formatScores: scores
			})
		).toBe('1 scored · min 100 · cutoff 500');
	});
});

describe('groups', () => {
	const items: ProfileItem[] = [quality(4, true), quality(3, true), quality(15, true), quality(7, false)];

	it('names a profile language for a table cell', () => {
		expect(languageLabel('any')).toBe('Any language');
		expect(languageLabel('original')).toBe('Original language');
		expect(languageLabel('fr')).toBe('fr');
	});

	it('picks the first free group id from 1000', () => {
		expect(nextGroupId(items)).toBe(1000);
		expect(nextGroupId([group, ...items])).toBe(1000);
		expect(
			nextGroupId([
				{ ...group, id: 1000 },
				{ ...group, id: 1001 }
			])
		).toBe(1002);
	});

	it('groups standalone qualities at the first of them, in list order', () => {
		const grouped = groupQualities(items, [15, 3], 'WEB 1080p');
		expect(grouped).toEqual([
			quality(4, true),
			{ type: 'group', id: 1000, name: 'WEB 1080p', qualityIds: [3, 15], allowed: true },
			quality(7, false)
		]);
		expect(items).toHaveLength(4);
	});

	it('refuses a group it cannot form', () => {
		expect(groupQualities(items, [3], 'WEB')).toBeNull();
		expect(groupQualities(items, [3, 999], 'WEB')).toBeNull();
		// Allowed and not allowed qualities disagree.
		expect(groupQualities(items, [3, 7], 'WEB')).toBeNull();
		expect(groupQualities(items, [3, 15], '  ')).toBeNull();
		expect(groupQualities([group, ...items], [3, 15], 'web 1080P')).toBeNull();
		// A quality already in a group is not a standalone item.
		expect(groupQualities([group, quality(7, true)], [3, 7], 'WEB')).toBeNull();
	});

	it('splits a group back into its qualities with the group allowed flag', () => {
		expect(ungroupItem([quality(4, true), group], 1)).toEqual([
			quality(4, true),
			quality(3, true),
			quality(15, true)
		]);
		expect(ungroupItem(items, 0)).toEqual(items);
		expect(ungroupItem(items, 9)).toEqual(items);
	});

	it('renames a group and leaves qualities alone', () => {
		expect(renameGroup([group, quality(7, true)], 0, 'WEB').map(itemName)).toEqual([
			'WEB',
			'Bluray-1080p'
		]);
		expect(renameGroup(items, 0, 'WEB')).toEqual(items);
	});

	it('names the first broken group rule', () => {
		const draft = { ...draftOf(null), name: 'HD' };
		const withGroup = (bad: ProfileItem): string =>
			draftProblem({ ...draft, items: [quality(7, true), bad] });
		expect(withGroup({ ...group, id: 999 })).toMatch(/Group ids/);
		expect(withGroup({ ...group, name: '  ' })).toMatch(/Group names/);
		expect(withGroup({ ...group, qualityIds: [3] })).toMatch(/at least two/);
		expect(
			withGroup({ ...group, name: 'Other', qualityIds: [3, 3] })
		).toMatch(/appears twice/);
		expect(withGroup({ ...group, qualityIds: [3, 9999] })).toMatch(/Unknown quality/);
		expect(
			draftProblem({
				...draft,
				items: [quality(7, true), group, { ...group, id: 1003, name: 'web 1080p' }]
			})
		).toMatch(/Group names/);
	});
});

describe('profile quality sizes', () => {
	const shared = [
		{
			qualityId: 7,
			name: 'Bluray-1080p',
			minSize: 0,
			preferredSize: 95,
			maxSize: 130
		},
		{
			qualityId: 3,
			name: 'WEBDL-1080p',
			minSize: 2,
			preferredSize: 95,
			maxSize: 100
		}
	];

	it('validates limits and TV-only qualities', () => {
		expect(qualitySizesProblem('movie', [])).toBe('');
		expect(
			qualitySizesProblem('movie', [
				{ qualityId: 7, minSize: 5, preferredSize: 10, maxSize: 20 }
			])
		).toBe('');
		expect(
			qualitySizesProblem('movie', [
				{ qualityId: 7, minSize: null, preferredSize: null, maxSize: null }
			])
		).toMatch(/minimum/);
		expect(
			qualitySizesProblem('movie', [
				{ qualityId: 7, minSize: 10, preferredSize: 5, maxSize: null }
			])
		).toMatch(/preferred/);
		expect(
			qualitySizesProblem('show', [
				{ qualityId: 25, minSize: 1, preferredSize: null, maxSize: null }
			])
		).toMatch(/TV qualities/);
		expect(
			qualitySizesProblem('movie', [
				{ qualityId: 7, minSize: 1, preferredSize: null, maxSize: null },
				{ qualityId: 7, minSize: 2, preferredSize: null, maxSize: null }
			])
		).toMatch(/appears twice/);
	});

	it('builds rows for allowed qualities and lists where each size comes from', () => {
		const rows = qualitySizeRows(
			[quality(7, true), quality(3, false)],
			[
				{
					qualityId: 3,
					minSize: 5,
					preferredSize: null,
					maxSize: 10
				}
			],
			shared
		);
		expect(rows).toEqual([
			{
				qualityId: 7,
				name: 'Bluray-1080p',
				minSize: 0,
				preferredSize: 95,
				maxSize: 130,
				source: 'shared'
			},
			{
				qualityId: 3,
				name: 'WEBDL-1080p',
				minSize: 5,
				preferredSize: null,
				maxSize: 10,
				source: 'profile'
			}
		]);
	});

	it('sends the profile sizes in the request shape', () => {
		expect(
			qualitySizePayload([
				{ qualityId: 7, minSize: 5, preferredSize: null, maxSize: 20 }
			])
		).toEqual([{ qualityId: 7, minSize: 5, preferredSize: null, maxSize: 20 }]);
		expect(() =>
			qualitySizePayload([
				{ qualityId: 7, minSize: null, preferredSize: null, maxSize: null }
			])
		).toThrow();
	});
});

describe('table text', () => {
	const profile = { cutoff: 1002, items: [quality(4, false), quality(7, true), group] };

	it('summarises allowed items and the cutoff', () => {
		expect(allowedSummary(profile.items)).toBe('Bluray-1080p, WEB 1080p');
		expect(cutoffName(profile)).toBe('WEB 1080p');
		expect(cutoffName({ ...profile, cutoff: 7 })).toBe('Bluray-1080p');
		expect(cutoffName({ ...profile, cutoff: 31 })).toBe('Remux-2160p');
	});
});

describe('show profile drafts', () => {
	it('starts from every TV quality allowed, in TV order', () => {
		const items = defaultTvItems();
		expect(items.map(itemId)).toEqual([
			0, 1, 12, 8, 2, 20, 21, 4, 9, 10, 14, 5, 6, 15, 3, 7, 30, 16, 17, 18, 19, 31
		]);
		expect(items.every((item) => item.type === 'quality' && item.allowed)).toBe(true);
	});

	it('refuses movie-only qualities and unknown kinds', () => {
		const draft = draftOf(null);
		const show = {
			...draft,
			mediaKind: 'show',
			name: 'TV',
			items: defaultTvItems(),
			cutoff: 7
		};
		expect(draftProblem(show)).toBe('');
		expect(
			draftProblem({
				...show,
				items: [{ type: 'quality', qualityId: 25, allowed: true }],
				cutoff: 25
			})
		).toBe('A show profile may allow only TV qualities.');
		expect(draftProblem({ ...show, mediaKind: 'book' })).toBe(
			'Choose whether this profile is for movies or TV shows.'
		);
	});
});
