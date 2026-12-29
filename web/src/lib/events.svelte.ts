import type { QueryClient, QueryKey } from '@tanstack/svelte-query';
import { withBase } from './base-path.js';
import { patchQueueProgress, type QueueItem } from './queue.js';
import { session } from './session.svelte.js';

/** The events URL, prefixed for sub-path hosting like the API and auth clients. */
export function eventsUrl(): string {
	return withBase('/api/v1/events');
}

export const INITIAL_BACKOFF_MS = 1_000;
export const MAX_BACKOFF_MS = 30_000;

export interface DownloadProgressEvent {
	id: number;
	progress: number;
	speed?: number;
	eta?: number | null;
	state?: string;
}

export interface DownloadStateEvent {
	id: number;
	oldState: string;
	newState: string;
}

export interface MovieUpdatedEvent {
	id: number;
}

export function movieUpdatedQueryKeys(payload: MovieUpdatedEvent): QueryKey[] {
	const queryKeys: QueryKey[] = [['movies']];
	if (typeof payload.id === 'number') queryKeys.push(['movie', payload.id]);
	queryKeys.push(['calendar']);
	return queryKeys;
}

export interface ShowUpdatedEvent {
	id: number;
}

export function showUpdatedQueryKeys(payload: ShowUpdatedEvent): QueryKey[] {
	const queryKeys: QueryKey[] = [['shows']];
	if (typeof payload.id === 'number') queryKeys.push(['show', payload.id]);
	queryKeys.push(['calendar']);
	return queryKeys;
}

export interface RequestUpdatedEvent {
	id: number;
	state: string;
}

export function requestUpdatedQueryKeys(payload: RequestUpdatedEvent): QueryKey[] {
	const queryKeys: QueryKey[] = [['my-requests'], ['requests']];
	if (typeof payload.id === 'number') queryKeys.push(['request', payload.id]);
	return queryKeys;
}

export interface TaskStatusEvent {
	name: string;
	status: string;
}

const DOWNLOAD_STATE_QUERY_KEYS: QueryKey[] = [['queue'], ['history'], ['blocklist']];

function parseJson<T>(raw: unknown): T | null {
	if (typeof raw !== 'string') return null;
	try {
		return JSON.parse(raw) as T;
	} catch {
		return null;
	}
}

/**
 * Single `EventSource` client for `GET /api/v1/events` with reconnect backoff
 * and TanStack Query invalidation (docs/16-frontend.md, "State with runes").
 */
class Events {
	connected = $state(false);

	private source: EventSource | null = null;
	private queryClient: QueryClient | null = null;
	private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
	private backoffMs = INITIAL_BACKOFF_MS;
	private needsResync = false;
	private active = false;

	connect(queryClient: QueryClient): void {
		this.queryClient = queryClient;
		if (this.active || typeof EventSource === 'undefined') return;
		this.active = true;
		this.backoffMs = INITIAL_BACKOFF_MS;
		this.needsResync = false;
		this.open();
	}

	disconnect(): void {
		this.active = false;
		this.connected = false;
		this.needsResync = false;
		this.backoffMs = INITIAL_BACKOFF_MS;
		if (this.reconnectTimer !== null) {
			clearTimeout(this.reconnectTimer);
			this.reconnectTimer = null;
		}
		this.closeSource();
		this.queryClient = null;
	}

	private open(): void {
		if (!this.active || typeof EventSource === 'undefined') return;
		this.closeSource();

		const source = new EventSource(eventsUrl());
		this.source = source;

		source.onopen = () => {
			if (this.source !== source || !this.active) return;
			this.connected = true;
			this.backoffMs = INITIAL_BACKOFF_MS;
			if (this.needsResync) {
				this.needsResync = false;
				void this.queryClient?.invalidateQueries();
			}
		};

		source.onerror = () => {
			if (this.source !== source || !this.active) return;
			this.connected = false;
			this.needsResync = true;
			this.closeSource();
			this.scheduleReconnect();
		};

		source.addEventListener('download.progress', (event) => {
			const payload = parseJson<DownloadProgressEvent>((event as MessageEvent).data);
			if (!payload) return;
			if (typeof this.queryClient?.setQueryData === 'function') {
				this.queryClient.setQueryData<QueueItem[]>(['queue'], (current) =>
					current ? patchQueueProgress(current, payload) : current
				);
			}
			void this.queryClient?.invalidateQueries({ queryKey: ['queue'] });
		});

		source.addEventListener('download.state', (event) => {
			const payload = parseJson<DownloadStateEvent>((event as MessageEvent).data);
			if (!payload) return;
			for (const queryKey of DOWNLOAD_STATE_QUERY_KEYS) {
				void this.queryClient?.invalidateQueries({ queryKey });
			}
		});

		source.addEventListener('movie.updated', (event) => {
			const payload = parseJson<MovieUpdatedEvent>((event as MessageEvent).data);
			if (!payload) return;
			for (const queryKey of movieUpdatedQueryKeys(payload)) {
				void this.queryClient?.invalidateQueries({ queryKey });
			}
		});

		source.addEventListener('show.updated', (event) => {
			const payload = parseJson<ShowUpdatedEvent>((event as MessageEvent).data);
			if (!payload) return;
			for (const queryKey of showUpdatedQueryKeys(payload)) {
				void this.queryClient?.invalidateQueries({ queryKey });
			}
		});

		source.addEventListener('request.updated', (event) => {
			const payload = parseJson<RequestUpdatedEvent>((event as MessageEvent).data);
			if (!payload) return;
			for (const queryKey of requestUpdatedQueryKeys(payload)) {
				void this.queryClient?.invalidateQueries({ queryKey });
			}
		});

		source.addEventListener('task.status', (event) => {
			const payload = parseJson<TaskStatusEvent>((event as MessageEvent).data);
			if (!payload) return;
			void this.queryClient?.invalidateQueries({ queryKey: ['tasks'] });
		});

		source.addEventListener('permissions.changed', () => {
			void this.reloadPermissions(source);
		});
	}

	private async reloadPermissions(source: EventSource): Promise<void> {
		const me = await session.load();
		if (!me) return;
		if (this.source !== source || !this.active) return;
		await this.queryClient?.resetQueries();
	}

	private scheduleReconnect(): void {
		if (!this.active || this.reconnectTimer !== null) return;
		const delay = this.backoffMs;
		this.backoffMs = Math.min(this.backoffMs * 2, MAX_BACKOFF_MS);
		this.reconnectTimer = setTimeout(() => {
			this.reconnectTimer = null;
			this.open();
		}, delay);
	}

	private closeSource(): void {
		if (!this.source) return;
		this.source.onopen = null;
		this.source.onerror = null;
		this.source.close();
		this.source = null;
	}
}

export const events = new Events();
