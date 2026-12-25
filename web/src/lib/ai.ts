import type { components } from './api/schema.js';
import { withBase } from './base-path.js';

export type AiProvider = components['schemas']['AiProvider'];
export type AiThread = components['schemas']['ThreadSummary'];
export type AiThreadDetail = components['schemas']['ThreadDetail'];
export type AiThreadMessage = components['schemas']['ThreadMessage'];
export type AiMessagePart = components['schemas']['MessagePart'];
export type AiApproval = Omit<
	components['schemas']['Approval'],
	'arguments' | 'effectiveArguments'
> & {
	arguments: unknown;
	effectiveArguments?: unknown;
};
export type ProviderKind = 'openai_compatible' | 'ollama';

export const PROVIDER_KINDS: readonly { value: ProviderKind; label: string; hint: string }[] = [
	{
		value: 'openai_compatible',
		label: 'OpenAI-compatible',
		hint: 'OpenAI, OpenRouter, llama.cpp, LM Studio or vLLM.'
	},
	{
		value: 'ollama',
		label: 'Ollama',
		hint: 'A local Ollama server, usually http://ollama:11434.'
	}
];

export function isProviderKind(value: string): value is ProviderKind {
	return value === 'openai_compatible' || value === 'ollama';
}

/** The readable name of a provider kind. */
export function providerKindLabel(kind: string): string {
	return PROVIDER_KINDS.find((option) => option.value === kind)?.label ?? kind;
}

export interface ProviderDraft {
	name: string;
	kind: ProviderKind;
	url: string;
	model: string;
	/** Empty keeps the stored key when editing. */
	apiKey: string;
	/** Removes the stored key when editing and no new key is typed. */
	clearApiKey: boolean;
	enabled: boolean;
}

export function providerDraftOf(provider: AiProvider | null): ProviderDraft {
	return {
		name: provider?.name ?? '',
		kind: provider && isProviderKind(provider.kind) ? provider.kind : 'openai_compatible',
		url: provider?.url ?? '',
		model: provider?.model ?? '',
		apiKey: '',
		clearApiKey: false,
		enabled: provider?.enabled ?? true
	};
}

/** Why a provider form cannot be saved, or an empty string. */
export function providerDraftProblem(draft: ProviderDraft): string {
	if (draft.name.trim() === '') return 'Enter a name.';
	if (!isProviderKind(draft.kind)) return 'Choose a provider kind.';
	const url = draft.url.trim();
	if (url === '') return 'Enter the API URL.';
	if (!/^https?:\/\//i.test(url)) return 'The URL must start with http:// or https://.';
	if (/\s/.test(url)) return 'The URL must not contain spaces.';
	if (url.includes('?') || url.includes('#')) {
		return 'The URL must not include a query string or fragment.';
	}
	if (draft.model.trim() === '') return 'Enter a model.';
	return '';
}

export function providerCreateBody(draft: ProviderDraft) {
	const apiKey = draft.apiKey.trim();
	return {
		name: draft.name.trim(),
		kind: draft.kind,
		url: draft.url.trim(),
		model: draft.model.trim(),
		enabled: draft.enabled,
		...(apiKey ? { apiKey } : {})
	};
}

export function providerUpdateBody(draft: ProviderDraft) {
	const body: { name: string; url: string; model: string; enabled: boolean; apiKey?: string } = {
		name: draft.name.trim(),
		url: draft.url.trim(),
		model: draft.model.trim(),
		enabled: draft.enabled
	};
	const apiKey = draft.apiKey.trim();
	if (apiKey) body.apiKey = apiKey;
	else if (draft.clearApiKey) body.apiKey = '';
	return body;
}

/** The stream URL for a thread, with the last part sequence already seen. */
export function threadStreamUrl(threadId: number, after: number): string {
	return withBase(`/api/v1/ai/threads/${threadId}/stream?after=${Math.max(0, Math.floor(after))}`);
}

/** Parses one SSE `part` payload; null when it is not a stored part. */
export function parsePart(raw: string): AiMessagePart | null {
	try {
		const value = JSON.parse(raw) as Partial<AiMessagePart> | null;
		if (!value || typeof value !== 'object') return null;
		if (
			typeof value.seq !== 'number' ||
			typeof value.role !== 'string' ||
			typeof value.kind !== 'string' ||
			typeof value.content !== 'string' ||
			typeof value.createdAt !== 'string'
		) {
			return null;
		}
		return value as AiMessagePart;
	} catch {
		return null;
	}
}

function replaceLast(
	messages: readonly AiThreadMessage[],
	last: AiThreadMessage,
	patch: Partial<AiThreadMessage>
): AiThreadMessage[] {
	return [...messages.slice(0, -1), { ...last, ...patch }];
}

/**
 * Applies one stored stream part to the assembled message list. Deltas append
 * to the open assistant message; done and error close it.
 */
export function applyPart(
	messages: readonly AiThreadMessage[],
	part: AiMessagePart
): AiThreadMessage[] {
	const last = messages.at(-1);
	if (part.role === 'user' && part.kind === 'message') {
		return [
			...messages,
			{
				role: 'user',
				content: part.content,
				state: 'complete',
				createdAt: part.createdAt
			}
		];
	}
	if (part.role !== 'assistant') return [...messages];
	const streaming = last?.role === 'assistant' && last.state === 'streaming';
	if (part.kind === 'delta') {
		if (streaming && last) {
			return replaceLast(messages, last, { content: last.content + part.content });
		}
		return [
			...messages,
			{
				role: 'assistant',
				content: part.content,
				state: 'streaming',
				createdAt: part.createdAt
			}
		];
	}
	if (part.kind === 'done') {
		if (streaming && last) return replaceLast(messages, last, { state: 'complete' });
		return [
			...messages,
			{
				role: 'assistant',
				content: '',
				state: 'complete',
				createdAt: part.createdAt
			}
		];
	}
	if (part.kind === 'error') {
		if (streaming && last) {
			return replaceLast(messages, last, { state: 'error', error: part.content });
		}
		return [
			...messages,
			{
				role: 'assistant',
				content: '',
				state: 'error',
				error: part.content,
				createdAt: part.createdAt
			}
		];
	}
	return [...messages];
}

/** Whether the last assistant reply is still streaming. */
export function isGenerating(messages: readonly AiThreadMessage[]): boolean {
	const last = messages.at(-1);
	return last?.role === 'assistant' && last.state === 'streaming';
}

/** The exact tool arguments pretty-printed for review before approval. */
export function approvalArguments(args: unknown): string {
	try {
		return JSON.stringify(args, null, 2) ?? '';
	} catch {
		return '';
	}
}

/** A local expiry label for a pending approval. */
export function approvalExpiry(iso: string): string {
	const date = new Date(iso);
	if (Number.isNaN(date.getTime())) return '';
	return `Expires ${date.toLocaleString(undefined, {
		month: 'short',
		day: 'numeric',
		hour: 'numeric',
		minute: '2-digit'
	})}`;
}

/** A short local timestamp for a thread row. */
export function threadTime(iso: string): string {
	const date = new Date(iso);
	if (Number.isNaN(date.getTime())) return '';
	return date.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}
