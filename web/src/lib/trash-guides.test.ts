import { describe, expect, it } from 'vite-plus/test';
import {
	applyItems,
	effectiveTargetProfileId,
	selectedProfileMediaKinds,
	changeActionLabel,
	changeActionVariant,
	changeReasonLabel,
	changeSummary,
	diffLines,
	effectiveChanges,
	groupGuideItems,
	guideKinds,
	guideKey,
	hasDiff,
	kindLabel,
	lastSyncLabel,
	matchesGuideQuery,
	scoreChangeLabel,
	selectionHasChangedLocally,
	sizeChangeLabel,
	stateBadgeVariant,
	stateLabel,
	syncSummary,
	hiddenSelectionCount,
	toggleSelected,
	updatedLabel,
	type AppliedChange,
	type GuideItem,
	type ScoreChange,
	type SizeChange,
	type SyncResult
} from './trash-guides.js';

const item = (over: Partial<GuideItem> = {}): GuideItem => ({
	id: 1,
	kind: 'quality_profile',
	mediaKind: 'movie',
	trashId: 'radarr-quality-profile-hd-bluray',
	name: 'HD Bluray + WEB',
	description: null,
	trashUrl: null,
	guideData: null,
	appliedLocal: null,
	currentLocal: null,
	state: 'not_applied',
	keepInSync: false,
	guideCommit: 'abc1234',
	updatedAt: '2026-01-02T03:04:05Z',
	...over
});

const change = (over: Partial<AppliedChange> = {}): AppliedChange => ({
	action: 'create',
	kind: 'custom_format',
	mediaKind: 'movie',
	name: 'HDR10',
	reason: null,
	scoreChanges: [],
	sizeChanges: [],
	trashId: 'radarr-custom-format-hdr10',
	...over
});

const sync = (over: Partial<SyncResult> = {}): SyncResult => ({
	added: 0,
	applied: [],
	changed: false,
	commit: 'abc1234',
	removed: 0,
	updated: 0,
	...over
});

describe('guideKey', () => {
	it('keeps kinds apart even with the same trash id', () => {
		expect(guideKey(item({ kind: 'quality_profile', trashId: 'same' }))).not.toBe(
			guideKey(item({ kind: 'custom_format', trashId: 'same' }))
		);
	});

	it('keeps media kinds apart even with the same kind and trash id', () => {
		expect(guideKey(item({ trashId: 'same', mediaKind: 'movie' }))).not.toBe(
			guideKey(item({ trashId: 'same', mediaKind: 'show' }))
		);
	});
});

describe('kindLabel', () => {
	it('names the known kinds', () => {
		expect(kindLabel('quality_profile')).toBe('Quality profiles');
		expect(kindLabel('custom_format')).toBe('Custom formats');
	});

	it('title cases an unknown kind and pluralises it', () => {
		expect(kindLabel('other_kind')).toBe('Other kinds');
		expect(kindLabel('')).toBe('');
	});
});

describe('guideKinds', () => {
	it('lists quality profiles before custom formats', () => {
		const items = [item({ kind: 'custom_format' }), item({ kind: 'quality_profile' })];
		expect(guideKinds(items)).toEqual(['quality_profile', 'custom_format']);
	});

	it('puts unknown kinds after the known ones', () => {
		const items = [item({ kind: 'naming' }), item({ kind: 'custom_format' })];
		expect(guideKinds(items)).toEqual(['custom_format', 'naming']);
	});
});

describe('groupGuideItems', () => {
	it('groups by kind and keeps the input order', () => {
		const first = item({ id: 1, name: 'First' });
		const second = item({ id: 2, name: 'Second' });
		const format = item({ id: 3, kind: 'custom_format', name: 'Format' });

		const groups = groupGuideItems([first, format, second]);

		expect(groups.map((group) => group.kind)).toEqual(['quality_profile', 'custom_format']);
		expect(groups[0].label).toBe('Quality profiles');
		expect(groups[0].items.map((entry) => entry.name)).toEqual(['First', 'Second']);
		expect(groups[1].items.map((entry) => entry.name)).toEqual(['Format']);
	});
});

describe('matchesGuideQuery', () => {
	it('matches the name and the description, ignoring case', () => {
		const entry = item({ name: 'HD Bluray + WEB', description: 'Balanced 1080p' });
		expect(matchesGuideQuery(entry, 'bluray', 'all')).toBe(true);
		expect(matchesGuideQuery(entry, 'BALANCED', 'all')).toBe(true);
		expect(matchesGuideQuery(entry, 'uhd', 'all')).toBe(false);
	});

	it('filters by kind and treats an empty search as every item', () => {
		const format = item({ kind: 'custom_format' });
		expect(matchesGuideQuery(format, '', 'custom_format')).toBe(true);
		expect(matchesGuideQuery(format, '', 'quality_profile')).toBe(false);
		expect(matchesGuideQuery(format, '   ', 'all')).toBe(true);
	});
});

describe('state badges', () => {
	it('labels every state', () => {
		expect(stateLabel('not_applied')).toBe('Not applied');
		expect(stateLabel('applied')).toBe('Applied');
		expect(stateLabel('synced')).toBe('Synced');
		expect(stateLabel('update_available')).toBe('Update available');
		expect(stateLabel('changed_locally')).toBe('Changed locally');
	});

	it('keeps an unknown state visible', () => {
		expect(stateLabel('weird')).toBe('weird');
		expect(stateBadgeVariant('weird')).toBe('outline');
	});

	it('maps applied states to the filled badge', () => {
		expect(stateBadgeVariant('applied')).toBe('default');
		expect(stateBadgeVariant('synced')).toBe('default');
		expect(stateBadgeVariant('update_available')).toBe('secondary');
		expect(stateBadgeVariant('not_applied')).toBe('outline');
	});
});

describe('planned changes', () => {
	it('labels and colours the actions', () => {
		expect(changeActionLabel('create')).toBe('Create');
		expect(changeActionLabel('update')).toBe('Update');
		expect(changeActionLabel('skip')).toBe('Skip');
		expect(changeActionVariant('create')).toBe('default');
		expect(changeActionVariant('update')).toBe('secondary');
		expect(changeActionVariant('skip')).toBe('outline');
	});

	it('counts the changes by action', () => {
		expect(changeSummary([])).toBe('No changes');
		expect(changeSummary([change()])).toBe('1 item: 1 create');
		expect(
			changeSummary([
				change(),
				change({ action: 'update' }),
				change({ action: 'skip' }),
				change({ action: 'skip' })
			])
		).toBe('4 items: 1 create, 1 update, 2 skip');
	});

	it('labels reasons in plain language', () => {
		expect(changeReasonLabel('changed_locally')).toBe('Changed locally');
		expect(changeReasonLabel('unchanged')).toBe('Up to date');
		expect(changeReasonLabel('name_taken')).toBe('Name already in use');
		expect(changeReasonLabel('browse_only')).toBe('Browse only');
		expect(changeReasonLabel('something_new')).toBe('something_new');
		expect(changeReasonLabel(null)).toBe('');
		expect(changeReasonLabel(undefined)).toBe('');
	});

	it('leaves skipped items out of what is applied', () => {
		const create = change();
		const skip = change({ action: 'skip', name: 'Existing' });
		expect(effectiveChanges([create, skip])).toEqual([create]);
	});
});

describe('applyItems', () => {
	it('uses the stored keep-in-sync value unless it was changed', () => {
		const stored = item({ trashId: 'one', keepInSync: true });
		const changed = item({ trashId: 'two', keepInSync: false });

		expect(applyItems([stored, changed], {})).toEqual([
			{ kind: 'quality_profile', mediaKind: 'movie', trashId: 'one', keepInSync: true },
			{ kind: 'quality_profile', mediaKind: 'movie', trashId: 'two', keepInSync: false }
		]);

		expect(
			applyItems([stored, changed], { 'movie:quality_profile:two': true })[1].keepInSync
		).toBe(true);
	});
});

describe('applyItems with a target profile', () => {
	it('sends the target only with quality profiles', () => {
		const profile = item({ trashId: 'profile' });
		const format = item({ kind: 'custom_format', trashId: 'format' });

		expect(applyItems([profile, format], {}, 42)).toEqual([
			{
				kind: 'quality_profile',
				mediaKind: 'movie',
				trashId: 'profile',
				keepInSync: false,
				targetProfileId: 42
			},
			{ kind: 'custom_format', mediaKind: 'movie', trashId: 'format', keepInSync: false }
		]);
		expect(applyItems([profile], {}, null)).toEqual([
			{ kind: 'quality_profile', mediaKind: 'movie', trashId: 'profile', keepInSync: false }
		]);
	});

	it('sends force only for locally changed items when overwriting', () => {
		const edited = item({ trashId: 'edited', state: 'changed_locally' });
		const plain = item({ trashId: 'plain' });

		expect(applyItems([edited, plain], {}, null, true)).toEqual([
			{
				kind: 'quality_profile',
				mediaKind: 'movie',
				trashId: 'edited',
				keepInSync: false,
				force: true
			},
			{ kind: 'quality_profile', mediaKind: 'movie', trashId: 'plain', keepInSync: false }
		]);
		expect(applyItems([edited], {}, null)).toEqual([
			{ kind: 'quality_profile', mediaKind: 'movie', trashId: 'edited', keepInSync: false }
		]);
		expect(selectionHasChangedLocally([plain, edited])).toBe(true);
		expect(selectionHasChangedLocally([plain])).toBe(false);
	});

	it('sends the media kind of a show item', () => {
		const show = item({ kind: 'custom_format', mediaKind: 'show', trashId: 'show-format' });
		expect(applyItems([show], {})).toEqual([
			{ kind: 'custom_format', mediaKind: 'show', trashId: 'show-format', keepInSync: false }
		]);
	});
});

describe('effectiveTargetProfileId', () => {
	const profiles = [
		{ id: 42, mediaKind: 'movie' },
		{ id: 43, mediaKind: 'show' }
	];

	it('lists the media kinds of the selected guide profiles', () => {
		const movie = item({ trashId: 'movie-profile' });
		const show = item({ trashId: 'show-profile', mediaKind: 'show' });
		const format = item({ kind: 'custom_format', mediaKind: 'show' });
		expect(selectedProfileMediaKinds([movie, show, format])).toEqual(['movie', 'show']);
		expect(selectedProfileMediaKinds([format])).toEqual([]);
	});

	it('keeps a target of the selected media kind only', () => {
		const movie = item({ trashId: 'movie-profile' });
		const show = item({ trashId: 'show-profile', mediaKind: 'show' });
		expect(effectiveTargetProfileId([movie], profiles, 42)).toBe(42);
		expect(effectiveTargetProfileId([show], profiles, 43)).toBe(43);
		expect(effectiveTargetProfileId([movie], profiles, 43)).toBeNull();
		expect(effectiveTargetProfileId([show], profiles, 42)).toBeNull();
		expect(effectiveTargetProfileId([movie, show], profiles, 42)).toBeNull();
		expect(effectiveTargetProfileId([movie], profiles, null)).toBeNull();
		expect(effectiveTargetProfileId([movie], profiles, 999)).toBeNull();
	});
});

describe('scoreChangeLabel', () => {
	const score = (over: Partial<ScoreChange> = {}): ScoreChange => ({
		trashId: 'hdr',
		name: 'HDR',
		oldScore: 0,
		newScore: 500,
		...over
	});

	it('shows old and new scores', () => {
		expect(scoreChangeLabel(score())).toBe('HDR: 0 → 500');
	});

	it('marks a score with no previous value as new', () => {
		expect(scoreChangeLabel(score({ oldScore: null }))).toBe('HDR: new score 500');
	});
});

describe('sizeChangeLabel', () => {
	const size = (over: Partial<SizeChange> = {}): SizeChange => ({
		qualityId: 9,
		name: 'WEBDL-1080p',
		oldMin: 8,
		oldPreferred: 100,
		oldMax: 200,
		newMin: 12.5,
		newPreferred: 1999,
		newMax: 2000,
		...over
	});

	it('shows old and new limits', () => {
		expect(sizeChangeLabel(size())).toBe('WEBDL-1080p: min 8 → 12.5, preferred 100 → 1999, max 200 → 2000');
	});

	it('names only the limits that change and marks absent ones', () => {
		expect(sizeChangeLabel(size({ newPreferred: 100, newMax: 200 }))).toBe('WEBDL-1080p: min 8 → 12.5');
		expect(sizeChangeLabel(size({ oldPreferred: null }))).toContain('preferred none → 1999');
	});
});

describe('lastSyncLabel', () => {
	it('prompts to sync before the first sync', () => {
		expect(lastSyncLabel(null)).toBe('Not synced yet');
		expect(lastSyncLabel(undefined)).toBe('Not synced yet');
	});

	it('keeps an unparseable stamp readable', () => {
		expect(lastSyncLabel('not a date')).toBe('Last synced not a date');
	});
});

describe('hasDiff', () => {
	it('needs the snapshots for the item state', () => {
		expect(hasDiff(item({ state: 'not_applied' }))).toBe(false);
		expect(
			hasDiff(item({ state: 'changed_locally', currentLocal: { name: 'HDR' } }))
		).toBe(false);
		expect(
			hasDiff(
				item({
					state: 'changed_locally',
					appliedLocal: { name: 'HDR' },
					currentLocal: { name: 'HDR' }
				})
			)
		).toBe(true);
		expect(
			hasDiff(
				item({
					state: 'update_available',
					appliedLocal: { name: 'HDR' },
					guideData: { name: 'HDR' }
				})
			)
		).toBe(true);
	});
});

describe('diffLines', () => {
	it('lists nested leaves that differ, including added keys', () => {
		const before = { name: 'HDR', specs: [{ value: 'a' }, { value: 'b' }], gone: 1 };
		const after = { name: 'HDR', specs: [{ value: 'a' }, { value: 'c' }], added: true };
		expect(diffLines(before, after)).toEqual([
			{ path: 'specs[1].value', before: '"b"', after: '"c"' },
			{ path: 'gone', before: '1', after: '(absent)' },
			{ path: 'added', before: '(absent)', after: 'true' }
		]);
	});

	it('reports no lines for equal snapshots', () => {
		expect(diffLines({ a: [1, 2] }, { a: [1, 2] })).toEqual([]);
	});
});

describe('toggleSelected', () => {
	it('adds and removes a key', () => {
		expect(toggleSelected([], 'a')).toEqual(['a']);
		expect(toggleSelected(['a', 'b'], 'b')).toEqual(['a']);
	});
});

describe('updatedLabel', () => {
	it('returns the raw value when it is not a date', () => {
		expect(updatedLabel('not a date')).toBe('not a date');
	});

	it('formats a date', () => {
		expect(updatedLabel('2026-01-02T03:04:05Z')).not.toBe('');
	});
});

describe('syncSummary', () => {
	it('reports an unchanged guide', () => {
		expect(syncSummary(sync())).toBe('The guides are up to date.');
	});

	it('counts the guide changes and the re-applied items', () => {
		expect(syncSummary(sync({ changed: true, added: 2, updated: 1, removed: 3 }))).toBe(
			'Guides updated: 2 added, 1 updated, 3 removed.'
		);
		expect(
			syncSummary(
				sync({ changed: true, added: 1, applied: [change(), change({ trashId: 'other' })] })
			)
		).toBe('Guides updated: 1 added, 0 updated, 0 removed. 2 items re-applied.');
	});
});

describe('hiddenSelectionCount', () => {
	it('counts selected keys outside the visible list', () => {
		expect(hiddenSelectionCount(['a', 'b', 'c'], ['a'])).toBe(2);
		expect(hiddenSelectionCount(['a'], ['a', 'b'])).toBe(0);
		expect(hiddenSelectionCount([], ['a'])).toBe(0);
	});
});
