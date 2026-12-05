import type { components } from './api/schema.js';

export type GuideItem = components['schemas']['GuideItem'];
export type AppliedChange = components['schemas']['AppliedChange'];
export type ApplyItem = components['schemas']['ApplyItem'];
export type SyncResult = components['schemas']['SyncResult'];
export type GuideBadgeVariant = 'destructive' | 'default' | 'secondary' | 'outline';

const KIND_LABELS: Record<string, string> = {
	quality_profile: 'Quality profiles',
	custom_format: 'Custom formats'
};

/** The order guide kinds are listed in; unknown kinds follow alphabetically. */
const KIND_ORDER = ['quality_profile', 'custom_format'];

/** A stable selection key: the same trash id can exist in several kinds. */
export function guideKey(item: Pick<GuideItem, 'kind' | 'trashId'>): string {
	return `${item.kind}:${item.trashId}`;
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

/** The apply request body for the selected items, with their keep-in-sync choices. */
export function applyItems(
	items: GuideItem[],
	keepInSync: Record<string, boolean>
): ApplyItem[] {
	return items.map((item) => ({
		kind: item.kind,
		trashId: item.trashId,
		keepInSync: keepInSync[guideKey(item)] ?? item.keepInSync
	}));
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
