import type { components } from './api/schema.js';

export type DefinitionItem = components['schemas']['DefinitionItem'];
export type DefinitionErrorItem = components['schemas']['DefinitionErrorItem'];
export type DefinitionList = components['schemas']['DefinitionList'];
export type DefinitionSettings = components['schemas']['DefinitionSettings'];
export type DefinitionSyncResult = components['schemas']['DefinitionSyncResult'];

export type BadgeTone = 'default' | 'secondary' | 'destructive' | 'outline';

export function sourceLabel(source: string): string {
	if (source === 'custom') return 'Custom';
	if (source === 'downloaded') return 'Downloaded';
	if (source === 'imported') return 'Imported';
	return source;
}

/** A custom definition takes priority over a downloaded one with the same id. */
export function sourceTone(source: string): BadgeTone {
	if (source === 'custom') return 'default';
	if (source === 'downloaded') return 'secondary';
	return 'outline';
}

export function statusLabel(definition: Pick<DefinitionItem, 'status' | 'replacedBy'>): string {
	if (definition.status === 'active') return 'Active';
	if (definition.status === 'removed') return 'Removed';
	if (definition.status === 'replaced') {
		return definition.replacedBy ? `Replaced by ${definition.replacedBy}` : 'Replaced';
	}
	return definition.status;
}

export function statusTone(status: string): BadgeTone {
	return status === 'active' ? 'outline' : 'destructive';
}

export function schemaLabel(version: number): string {
	return `v${version}`;
}

/** The indexers that use a definition, or `None`. */
export function usedByLabel(definition: Pick<DefinitionItem, 'indexers'>): string {
	if (definition.indexers.length === 0) return 'None';
	return definition.indexers.map((indexer) => indexer.name).join(', ');
}

/** What one update run changed, or `No change.` */
export function syncSummary(result: DefinitionSyncResult): string {
	const parts: string[] = [];
	if (result.added) parts.push(`${result.added} added`);
	if (result.updated) parts.push(`${result.updated} updated`);
	if (result.removed) parts.push(`${result.removed} removed`);
	if (result.replaced) parts.push(`${result.replaced} replaced`);
	if (result.errors) parts.push(`${result.errors} failed to parse`);
	return parts.length > 0 ? parts.join(', ') : 'No change.';
}

/** Definitions matching the filter by id or name. */
export function filterDefinitions(
	definitions: readonly DefinitionItem[],
	query: string
): DefinitionItem[] {
	const needle = query.trim().toLowerCase();
	if (!needle) return [...definitions];
	return definitions.filter(
		(definition) =>
			definition.id.toLowerCase().includes(needle) ||
			definition.name.toLowerCase().includes(needle)
	);
}
