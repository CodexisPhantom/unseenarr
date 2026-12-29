// The Prowlarr import page's pure logic (docs/14-compatibility.md, section C).

/** The resource groups a Prowlarr source imports, in the order it imports them. */
export const resourceGroups = [{ value: 'indexers', label: 'Indexers' }] as const;

export type ResourceGroup = (typeof resourceGroups)[number]['value'];

/** A source's groups. An empty list in a request means all of them. */
export function allResources(): ResourceGroup[] {
	return resourceGroups.map((group) => group.value);
}

export interface Counts {
	created: number;
	matched: number;
	skipped: number;
}

export interface Report {
	indexers: Counts;
	notes: string[];
}

export interface ReportRow extends Counts {
	group: ResourceGroup;
	label: string;
}

/** The report's rows that did something, in report order. */
export function reportRows(report: Report): ReportRow[] {
	return resourceGroups
		.map((group) => ({ group: group.value, label: group.label, ...report[group.value] }))
		.filter((row) => row.created > 0 || row.matched > 0 || row.skipped > 0);
}

/** The report as one line: how much a run created, matched and left out. */
export function totals(report: Report): Counts {
	return reportRows(report).reduce(
		(sum, row) => ({
			created: sum.created + row.created,
			matched: sum.matched + row.matched,
			skipped: sum.skipped + row.skipped
		}),
		{ created: 0, matched: 0, skipped: 0 }
	);
}

/** The list with the item at `from` moved to `to`; out of range is a no-op. */
export function moveItem<T>(items: T[], from: number, to: number): T[] {
	if (from === to || from < 0 || to < 0 || from >= items.length || to >= items.length) {
		return items;
	}
	const next = [...items];
	const [item] = next.splice(from, 1);
	next.splice(to, 0, item);
	return next;
}

/** The groups of a source as a line, for its row in the list. */
export function describeResources(resources: string[]): string {
	const chosen = resourceGroups.filter((group) => resources.includes(group.value));
	if (chosen.length === resourceGroups.length) return 'All resources';
	if (chosen.length === 0) return 'Nothing';
	return chosen.map((group) => group.label).join(', ');
}
