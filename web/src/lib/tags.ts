import type { components } from './api/schema.js';

export type Tag = components['schemas']['Tag'];

/** The label as the server stores it: trimmed and lower case. */
export function normalizeTagLabel(text: string): string {
	return text.trim().toLowerCase();
}

/**
 * Why a label would be refused, or '' when it is usable. Mirrors the server
 * rule (crates/api/src/tags.rs): lower case letters, digits and `-`,
 * 1 to 64 characters, after trimming and lowering.
 */
export function tagProblem(text: string): string {
	const label = normalizeTagLabel(text);
	if (label.length === 0) return 'Enter a label.';
	if (label.length > 64) return 'A label has at most 64 characters.';
	if (!/^[a-z0-9-]+$/.test(label)) {
		return 'A label may hold only lower case letters, digits and `-`.';
	}
	return '';
}
