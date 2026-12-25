import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import {
	applyPart,
	approvalArguments,
	approvalExpiry,
	isGenerating,
	isProviderKind,
	parsePart,
	providerCreateBody,
	providerDraftOf,
	providerDraftProblem,
	providerKindLabel,
	providerUpdateBody,
	threadStreamUrl,
	threadTime,
	type AiMessagePart,
	type AiThreadMessage,
	type ProviderDraft
} from './ai.js';

const draft = (overrides: Partial<ProviderDraft> = {}): ProviderDraft => ({
	name: 'Local',
	kind: 'openai_compatible',
	url: 'https://api.openai.example/v1',
	model: 'gpt-test',
	apiKey: '',
	clearApiKey: false,
	enabled: true,
	...overrides
});

const part = (seq: number, role: string, kind: string, content: string): AiMessagePart => ({
	seq,
	role,
	kind,
	content,
	createdAt: '2026-12-20T12:00:00.000Z'
});

describe('provider helpers', () => {
	afterEach(() => vi.unstubAllGlobals());

	it('labels kinds and checks known values', () => {
		expect(isProviderKind('openai_compatible')).toBe(true);
		expect(isProviderKind('ollama')).toBe(true);
		expect(isProviderKind('anthropic')).toBe(false);
		expect(providerKindLabel('ollama')).toBe('Ollama');
		expect(providerKindLabel('openai_compatible')).toBe('OpenAI-compatible');
		expect(providerKindLabel('other')).toBe('other');
	});

	it('builds an empty draft or copies the stored provider without its key', () => {
		expect(providerDraftOf(null)).toEqual({
			name: '',
			kind: 'openai_compatible',
			url: '',
			model: '',
			apiKey: '',
			clearApiKey: false,
			enabled: true
		});
		const copied = providerDraftOf({
			id: 4,
			name: 'Ollama',
			kind: 'ollama',
			url: 'http://ollama:11434',
			model: 'llama3.2',
			hasApiKey: true,
			apiKeyMustBeReentered: false,
			enabled: false,
			createdAt: '2026-12-20T12:00:00.000Z'
		});
		expect(copied.name).toBe('Ollama');
		expect(copied.kind).toBe('ollama');
		expect(copied.enabled).toBe(false);
		expect(copied.apiKey).toBe('');
	});

	it('validates required fields and the URL shape', () => {
		expect(providerDraftProblem(draft())).toBe('');
		expect(providerDraftProblem(draft({ name: ' ' }))).toBe('Enter a name.');
		expect(providerDraftProblem(draft({ url: '' }))).toBe('Enter the API URL.');
		expect(providerDraftProblem(draft({ url: 'ftp://example' }))).toBe(
			'The URL must start with http:// or https://.'
		);
		expect(providerDraftProblem(draft({ url: 'http://a b' }))).toBe(
			'The URL must not contain spaces.'
		);
		expect(providerDraftProblem(draft({ url: 'http://a?x=1' }))).toBe(
			'The URL must not include a query string or fragment.'
		);
		expect(providerDraftProblem(draft({ model: ' ' }))).toBe('Enter a model.');
	});

	it('omits an empty key on create and keeps, sets or clears it on update', () => {
		expect(providerCreateBody(draft({ name: ' Local ', model: ' gpt ' }))).toEqual({
			name: 'Local',
			kind: 'openai_compatible',
			url: 'https://api.openai.example/v1',
			model: 'gpt',
			enabled: true
		});
		expect(providerCreateBody(draft({ apiKey: ' secret ' })).apiKey).toBe('secret');

		expect(providerUpdateBody(draft())).toEqual({
			name: 'Local',
			url: 'https://api.openai.example/v1',
			model: 'gpt-test',
			enabled: true
		});
		expect(providerUpdateBody(draft({ apiKey: ' new ' })).apiKey).toBe('new');
		expect(providerUpdateBody(draft({ clearApiKey: true })).apiKey).toBe('');
		expect(providerUpdateBody(draft({ apiKey: 'new', clearApiKey: true })).apiKey).toBe('new');
	});
});

describe('chat helpers', () => {
	afterEach(() => vi.unstubAllGlobals());

	it('builds the stream URL with the base path and the last sequence', () => {
		expect(threadStreamUrl(7, 3)).toBe('/api/v1/ai/threads/7/stream?after=3');
		expect(threadStreamUrl(7, -2)).toBe('/api/v1/ai/threads/7/stream?after=0');
		vi.stubGlobal('document', {
			querySelector: () => ({ getAttribute: () => '/unseenarr' })
		});
		expect(threadStreamUrl(7, 10)).toBe('/unseenarr/api/v1/ai/threads/7/stream?after=10');
	});

	it('parses stored parts and rejects malformed payloads', () => {
		expect(parsePart(JSON.stringify(part(1, 'user', 'message', 'hi')))).toEqual(
			part(1, 'user', 'message', 'hi')
		);
		expect(parsePart('not json')).toBeNull();
		expect(parsePart('null')).toBeNull();
		expect(parsePart(JSON.stringify({ ...part(1, 'user', 'message', 'hi'), seq: '1' }))).toBeNull();
	});

	it('assembles user messages, streaming deltas and completion', () => {
		let messages: AiThreadMessage[] = [];
		messages = applyPart(messages, part(1, 'user', 'message', 'hello'));
		messages = applyPart(messages, part(2, 'assistant', 'delta', 'Hel'));
		expect(isGenerating(messages)).toBe(true);
		messages = applyPart(messages, part(3, 'assistant', 'delta', 'lo'));
		messages = applyPart(messages, part(4, 'assistant', 'done', ''));
		expect(isGenerating(messages)).toBe(false);
		expect(messages).toEqual([
			{
				role: 'user',
				content: 'hello',
				state: 'complete',
				createdAt: '2026-12-20T12:00:00.000Z'
			},
			{
				role: 'assistant',
				content: 'Hello',
				state: 'complete',
				createdAt: '2026-12-20T12:00:00.000Z'
			}
		]);
	});

	it('marks errors and handles terminal parts without an open message', () => {
		let messages = applyPart([], part(1, 'assistant', 'delta', 'Hel'));
		messages = applyPart(messages, part(2, 'assistant', 'error', 'rate limited'));
		expect(messages[0].state).toBe('error');
		expect(messages[0].error).toBe('rate limited');
		expect(isGenerating(messages)).toBe(false);

		const done = applyPart([], part(1, 'assistant', 'done', ''));
		expect(done[0].content).toBe('');
		expect(done[0].state).toBe('complete');
		const error = applyPart([], part(1, 'assistant', 'error', 'failed'));
		expect(error[0].content).toBe('');
		expect(error[0].state).toBe('error');
		expect(applyPart(messages, part(3, 'user', 'done', 'ignored'))).toEqual(messages);
		expect(isGenerating([])).toBe(false);
	});

	it('copies only the changed message when appending a delta', () => {
		const user: AiThreadMessage = {
			role: 'user',
			content: 'hello',
			state: 'complete',
			createdAt: '2026-12-20T12:00:00.000Z'
		};
		const assistant: AiThreadMessage = {
			role: 'assistant',
			content: 'Hel',
			state: 'streaming',
			createdAt: '2026-12-20T12:00:00.000Z'
		};
		const messages = [user, assistant];
		const next = applyPart(messages, part(3, 'assistant', 'delta', 'lo'));

		expect(next).not.toBe(messages);
		expect(next[0]).toBe(user);
		expect(next[1]).not.toBe(assistant);
		expect(next[1].content).toBe('Hello');
		expect(assistant.content).toBe('Hel');
	});

	it('formats a thread timestamp and tolerates an invalid one', () => {
		expect(threadTime('not a date')).toBe('');
		expect(threadTime('2026-12-20T12:00:00.000Z')).not.toBe('');
	});
});

describe('approval helpers', () => {
	it('pretty-prints exact arguments and tolerates missing ones', () => {
		expect(approvalArguments({ target: 'movie', id: 7, monitored: false })).toBe(
			'{\n  "target": "movie",\n  "id": 7,\n  "monitored": false\n}'
		);
		expect(approvalArguments(undefined)).toBe('');
		const cyclic: Record<string, unknown> = {};
		cyclic.self = cyclic;
		expect(approvalArguments(cyclic)).toBe('');
	});

	it('labels a local expiry and tolerates an invalid timestamp', () => {
		const iso = '2026-12-21T12:34:00.000Z';
		const local = new Date(iso).toLocaleString(undefined, {
			month: 'short',
			day: 'numeric',
			hour: 'numeric',
			minute: '2-digit'
		});
		expect(approvalExpiry(iso)).toBe(`Expires ${local}`);
		expect(approvalExpiry(iso)).not.toContain('UTC');
		expect(approvalExpiry('not a date')).toBe('');
	});
});
