import type { components } from './api/schema.js';

/**
 * The generated snapshot fields are kind-specific JSON (objects for formats
 * and profiles, arrays for quality sizes), so they are `unknown` here and
 * narrowed by the diff helpers instead of a generated record type.
 */
export type GuideItem = Omit<
	components['schemas']['GuideItem'],
	'guideData' | 'appliedLocal' | 'currentLocal'
> & {
	guideData?: unknown;
	appliedLocal?: unknown;
	currentLocal?: unknown;
};
export type GuideList = components['schemas']['GuideList'];
export type AppliedChange = components['schemas']['AppliedChange'];
export type ScoreChange = components['schemas']['ScoreChange'];
export type SizeChange = components['schemas']['SizeChange'];
export type ApplyItem = components['schemas']['ApplyItem'];
export type SyncResult = components['schemas']['SyncResult'];
export type GuideBadgeVariant = 'destructive' | 'default' | 'secondary' | 'outline';

const KIND_LABELS: Record<string, string> = {
	quality_profile: 'Quality profiles',
	custom_format: 'Custom formats',
	quality_size: 'Quality sizes',
	cf_group: 'Custom format groups'
};

/** The order guide kinds are listed in; unknown kinds follow alphabetically. */
const KIND_ORDER = ['quality_profile', 'custom_format', 'quality_size', 'cf_group'];

/**
 * A stable selection key. The same trash id can exist once per kind and
 * once per media kind, so all three parts identify an item.
 */
export function guideKey(item: Pick<GuideItem, 'kind' | 'trashId' | 'mediaKind'>): string {
	return `${item.mediaKind}:${item.kind}:${item.trashId}`;
}

/** Human-readable name of a guide kind, falling back to the raw value. */
export function kindLabel(kind: string): string {
	const known = KIND_LABELS[kind];
	if (known) return known;
	const words = kind.replace(/[_-]+/g, ' ').trim();
	if (words === '') return kind;
	const label = words.charAt(0).toUpperCase() + words.slice(1);
	return label.endsWith('s') ? label : `${label}s`;
}

/** The kinds present in a list, in display order. */
export function guideKinds(items: GuideItem[]): string[] {
	const present = new Set(items.map((item) => item.kind));
	return [...present].sort((a, b) => {
		const rankA = KIND_ORDER.indexOf(a);
		const rankB = KIND_ORDER.indexOf(b);
		if (rankA !== rankB) return (rankA < 0 ? KIND_ORDER.length : rankA) - (rankB < 0 ? KIND_ORDER.length : rankB);
		return kindLabel(a).localeCompare(kindLabel(b));
	});
}

export interface GuideGroup {
	kind: string;
	label: string;
	items: GuideItem[];
}

/** Groups items by kind, keeping the input order inside each group. */
export function groupGuideItems(items: GuideItem[]): GuideGroup[] {
	const groups = new Map<string, GuideItem[]>();
	for (const item of items) {
		const bucket = groups.get(item.kind);
		if (bucket) bucket.push(item);
		else groups.set(item.kind, [item]);
	}
	return guideKinds(items).map((kind) => ({
		kind,
		label: kindLabel(kind),
		items: groups.get(kind) ?? []
	}));
}

/** True when the item matches the search text and the kind filter (`all` for every kind). */
export function matchesGuideQuery(item: GuideItem, search: string, kind: string): boolean {
	if (kind !== 'all' && item.kind !== kind) return false;
	const needle = search.trim().toLowerCase();
	if (needle === '') return true;
	return (
		item.name.toLowerCase().includes(needle) ||
		(item.description ?? '').toLowerCase().includes(needle)
	);
}

/** The label shown on an item's state badge. */
export function stateLabel(state: string): string {
	switch (state) {
		case 'not_applied':
			return 'Not applied';
		case 'applied':
			return 'Applied';
		case 'synced':
			return 'Synced';
		case 'update_available':
			return 'Update available';
		case 'changed_locally':
			return 'Changed locally';
		default:
			return state;
	}
}

/** The badge variant for an item state. The text always carries the meaning. */
export function stateBadgeVariant(state: string): GuideBadgeVariant {
	switch (state) {
		case 'applied':
		case 'synced':
			return 'default';
		case 'update_available':
			return 'secondary';
		case 'changed_locally':
			return 'outline';
		default:
			return 'outline';
	}
}

/** The badge variant for a planned action. */
export function changeActionVariant(action: string): GuideBadgeVariant {
	switch (action) {
		case 'create':
			return 'default';
		case 'update':
			return 'secondary';
		default:
			return 'outline';
	}
}

const REASON_LABELS: Record<string, string> = {
	changed_locally: 'Changed locally',
	unchanged: 'Up to date',
	name_taken: 'Name already in use',
	invalid_guide_item: 'Invalid guide item',
	browse_only: 'Browse only',
	target_taken: 'Target profile already linked to another guide item'
};

/** Plain-language label for a planned change reason; empty when there is none. */
export function changeReasonLabel(reason: string | null | undefined): string {
	if (!reason) return '';
	return REASON_LABELS[reason] ?? reason;
}

/** Title case label for a planned action. */
export function changeActionLabel(action: string): string {
	switch (action) {
		case 'create':
			return 'Create';
		case 'update':
			return 'Update';
		case 'skip':
			return 'Skip';
		default:
			return action;
	}
}

/** One sentence counting the planned changes by action. */
export function changeSummary(changes: AppliedChange[]): string {
	if (changes.length === 0) return 'No changes';
	const counts: Record<string, number> = {};
	for (const change of changes) counts[change.action] = (counts[change.action] ?? 0) + 1;
	const parts = ['create', 'update', 'skip']
		.filter((action) => (counts[action] ?? 0) > 0)
		.map((action) => `${counts[action]} ${action}`);
	return `${changes.length} ${changes.length === 1 ? 'item' : 'items'}: ${parts.join(', ')}`;
}

/** The changes that write something; skipped items are only listed in the preview. */
export function effectiveChanges(changes: AppliedChange[]): AppliedChange[] {
	return changes.filter((change) => change.action !== 'skip');
}

/**
 * The apply request body for the selected items, with their keep-in-sync
 * choices. A chosen target profile is sent only with quality profiles (issue
 * #131); other items create or update on their own. `forceOverwrite`
 * overwrites local edits instead of skipping an item, so it is sent only
 * with items the user marked as changed locally.
 */
export function applyItems(
	items: GuideItem[],
	keepInSync: Record<string, boolean>,
	targetProfileId?: number | null,
	forceOverwrite = false
): ApplyItem[] {
	return items.map((item) => {
		const base: ApplyItem = {
			kind: item.kind,
			mediaKind: item.mediaKind,
			trashId: item.trashId,
			keepInSync: keepInSync[guideKey(item)] ?? item.keepInSync
		};
		if (targetProfileId != null && item.kind === 'quality_profile') {
			base.targetProfileId = targetProfileId;
		}
		if (forceOverwrite && item.state === 'changed_locally') {
			base.force = true;
		}
		return base;
	});
}

/** True when the selection includes an item whose local copy was edited. */
export function selectionHasChangedLocally(items: GuideItem[]): boolean {
	return items.some((item) => item.state === 'changed_locally');
}

/** The media kinds of the selected quality profile items, in selection order. */
export function selectedProfileMediaKinds(items: GuideItem[]): string[] {
	return [
		...new Set(
			items.filter((item) => item.kind === 'quality_profile').map((item) => item.mediaKind)
		)
	];
}

/**
 * The target profile an apply sends, or `null` to create new profiles. The
 * target must be a profile of the one media kind the selected guide
 * profiles belong to. A selection that covers both media kinds, or a target
 * of the other kind, creates new profiles instead.
 */
export function effectiveTargetProfileId(
	items: GuideItem[],
	profiles: { id: number; mediaKind: string }[],
	targetProfileId: number | null | undefined
): number | null {
	if (targetProfileId == null) return null;
	const kinds = selectedProfileMediaKinds(items);
	if (kinds.length !== 1) return null;
	return profiles.some(
		(profile) => profile.id === targetProfileId && profile.mediaKind === kinds[0]
	)
		? targetProfileId
		: null;
}

/** The preview line for one changed custom-format score. */
export function scoreChangeLabel(change: ScoreChange): string {
	if (change.oldScore == null) return `${change.name}: new score ${change.newScore}`;
	return `${change.name}: ${change.oldScore} → ${change.newScore}`;
}

function sizeValue(value: number | null | undefined): string {
	return value == null ? 'none' : `${value}`;
}

/** The preview line for one changed quality size, naming only the limits that change. */
export function sizeChangeLabel(change: SizeChange): string {
	const parts: string[] = [];
	if (change.oldMin !== change.newMin) {
		parts.push(`min ${sizeValue(change.oldMin)} → ${sizeValue(change.newMin)}`);
	}
	if (change.oldPreferred !== change.newPreferred) {
		parts.push(`preferred ${sizeValue(change.oldPreferred)} → ${sizeValue(change.newPreferred)}`);
	}
	if (change.oldMax !== change.newMax) {
		parts.push(`max ${sizeValue(change.oldMax)} → ${sizeValue(change.newMax)}`);
	}
	return parts.length === 0 ? change.name : `${change.name}: ${parts.join(', ')}`;
}

/** The label for the last-sync time, or a prompt to sync when there is none. */
export function lastSyncLabel(value: string | null | undefined): string {
	if (!value) return 'Not synced yet';
	const parsed = new Date(value);
	if (Number.isNaN(parsed.getTime())) return `Last synced ${value}`;
	return `Last synced ${parsed.toLocaleString()}`;
}

/** True when an item carries the snapshots needed to show what differs. */
export function hasDiff(item: GuideItem): boolean {
	if (item.appliedLocal == null) return false;
	if (item.state === 'changed_locally') return item.currentLocal != null;
	if (item.state === 'update_available') return item.guideData != null;
	return false;
}

export interface DiffLine {
	path: string;
	before: string;
	after: string;
}

function diffValue(value: unknown): string {
	if (value === undefined) return '(absent)';
	const text = JSON.stringify(value);
	return text ?? '(absent)';
}

function collectDiff(before: unknown, after: unknown, path: string, lines: DiffLine[]): void {
	if (Array.isArray(before) && Array.isArray(after)) {
		const length = Math.max(before.length, after.length);
		for (let index = 0; index < length; index += 1) {
			collectDiff(before[index], after[index], `${path}[${index}]`, lines);
		}
		return;
	}
	if (
		before !== null &&
		after !== null &&
		typeof before === 'object' &&
		typeof after === 'object' &&
		!Array.isArray(before) &&
		!Array.isArray(after)
	) {
		const beforeRecord = before as Record<string, unknown>;
		const afterRecord = after as Record<string, unknown>;
		const keys = new Set([...Object.keys(beforeRecord), ...Object.keys(afterRecord)]);
		for (const key of keys) {
			collectDiff(beforeRecord[key], afterRecord[key], path === '' ? key : `${path}.${key}`, lines);
		}
		return;
	}
	if (diffValue(before) !== diffValue(after)) {
		lines.push({ path: path === '' ? '(root)' : path, before: diffValue(before), after: diffValue(after) });
	}
}

/** Every leaf that differs between two snapshots, in document order. */
export function diffLines(before: unknown, after: unknown): DiffLine[] {
	const lines: DiffLine[] = [];
	collectDiff(before, after, '', lines);
	return lines;
}

/** Adds or removes a selection key. */
export function toggleSelected(selected: string[], key: string): string[] {
	return selected.includes(key) ? selected.filter((entry) => entry !== key) : [...selected, key];
}

/** How many selected keys are not in the visible (filtered) list. */
export function hiddenSelectionCount(selected: string[], visibleKeys: string[]): number {
	return selected.filter((key) => !visibleKeys.includes(key)).length;
}

/** The date an item was last updated, or the raw value when it is not a date. */
export function updatedLabel(value: string): string {
	const parsed = new Date(value);
	if (Number.isNaN(parsed.getTime())) return value;
	return parsed.toLocaleDateString();
}

/** A sentence describing the result of a sync. */
export function syncSummary(result: SyncResult): string {
	if (!result.changed) return 'The guides are up to date.';
	const counts = `${result.added} added, ${result.updated} updated, ${result.removed} removed`;
	if (result.applied.length === 0) return `Guides updated: ${counts}.`;
	const noun = result.applied.length === 1 ? 'item' : 'items';
	return `Guides updated: ${counts}. ${result.applied.length} ${noun} re-applied.`;
}
