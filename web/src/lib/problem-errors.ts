import type { components } from '#lib/api/schema.js';

/** An RFC 9457 problem as the API returns it (docs/05-api.md). */
export type Problem = components['schemas']['Problem'];

/** Where a save problem goes: next to its field, or as one line above the buttons. */
export type AppliedProblem = {
	fields: Record<string, string>;
	formError: string;
};

/**
 * Which problem fields a form can show next to a control. `fields` are the
 * keys the form renders itself. `aliases` rename a server field whose name
 * differs from the form's key (`qualityProfileIds` is shown under the profile
 * picker). `prefixes` do the same for indexed server fields: `items[2]` and
 * `specifications[0].fields.value` land on the list editor that owns them.
 */
export type ProblemFields = {
	fields?: readonly string[];
	aliases?: Readonly<Record<string, string>>;
	prefixes?: Readonly<Record<string, string>>;
};

function usable(text: string | null | undefined): string {
	const trimmed = text?.trim() ?? '';
	return trimmed;
}

function joinField(current: string | undefined, message: string): string {
	return current ? `${current} ${message}` : message;
}

function targetFor(field: string, options: ProblemFields): string | null {
	const alias = options.aliases?.[field];
	if (alias !== undefined) return alias;
	for (const [prefix, target] of Object.entries(options.prefixes ?? {})) {
		if (field.startsWith(prefix)) return target;
	}
	return (options.fields ?? []).includes(field) ? field : null;
}

/**
 * Splits a problem into per-field messages and one form-level line.
 * errors[] entries with no rendered field stay visible as `field: message`
 * instead of being dropped; a problem without errors[] shows its detail,
 * then its title, then `fallback`.
 */
export function applyProblem(
	problem: Problem | null | undefined,
	options: ProblemFields = {},
	fallback = 'Request failed.'
): AppliedProblem {
	const fields: Record<string, string> = {};
	const unmapped: string[] = [];
	for (const entry of problem?.errors ?? []) {
		const message = usable(entry.message);
		if (!message) continue;
		const target = targetFor(entry.field, options);
		if (target !== null) {
			fields[target] = joinField(fields[target], message);
		} else {
			unmapped.push(`${entry.field}: ${message}`);
		}
	}
	if (unmapped.length > 0) return { fields, formError: unmapped.join('; ') };
	if ((problem?.errors ?? []).some((entry) => usable(entry.message))) {
		return { fields, formError: '' };
	}
	return { fields, formError: usable(problem?.detail) || usable(problem?.title) || fallback };
}

/** The problem a thrown save error carries, if it carries one. */
export function problemFromError(error: unknown): Problem | null {
	if (!(error instanceof Error)) return null;
	const cause: unknown = error.cause;
	if (cause === null || typeof cause !== 'object') return null;
	const problem = cause as Partial<Problem>;
	if (typeof problem.title !== 'string' || typeof problem.status !== 'number') return null;
	return cause as Problem;
}

/**
 * Applies whatever a mutation failed with: a problem keeps its field errors,
 * anything else (a client-side refusal, a network error) is one form line.
 */
export function applyError(error: unknown, options: ProblemFields = {}): AppliedProblem {
	const problem = problemFromError(error);
	if (problem) return applyProblem(problem, options);
	return {
		fields: {},
		formError: error instanceof Error ? usable(error.message) || 'Request failed.' : 'Request failed.'
	};
}

/**
 * Throws the problem as an Error that keeps it as `cause`, so the mutation's
 * onError can still map errors[] onto fields. The message stays the detail
 * or title for callers that only show one line.
 */
export function problemError(
	problem: Problem | null | undefined,
	fallback = 'Request failed.'
): Error {
	return new Error(
		usable(problem?.detail) || usable(problem?.title) || fallback,
		problem ? { cause: problem } : undefined
	);
}

/** Client-side zod issues as field messages, keyed by the first path segment. */
export function fieldErrorsFromIssues(
	issues: readonly { path: PropertyKey[]; message: string }[]
): Record<string, string> {
	const fields: Record<string, string> = {};
	for (const issue of issues) {
		const key = issue.path[0];
		if (key === undefined || key === '') continue;
		const message = usable(issue.message);
		if (!message) continue;
		const name = String(key);
		fields[name] = joinField(fields[name], message);
	}
	return fields;
}
