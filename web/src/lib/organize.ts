import type { components } from './api/schema.js';

export type PathChange = components['schemas']['PathChange'];
export type PathChangeKind = components['schemas']['PathChangeKind'];
export type FileChanges = components['schemas']['FileChanges'];
export type MoveTarget = components['schemas']['MoveTarget'];

export const PATH_KIND_LABELS: Record<PathChangeKind, string> = {
	folder: 'Folder',
	video: 'Video',
	subtitle: 'Subtitle',
	sidecar: 'Side file'
};

export function pathKindLabel(kind: PathChangeKind): string {
	return PATH_KIND_LABELS[kind] ?? kind;
}

export function changeCountLabel(count: number): string {
	if (count === 0) return 'No paths will change.';
	return count === 1 ? '1 path will change.' : `${count} paths will change.`;
}
