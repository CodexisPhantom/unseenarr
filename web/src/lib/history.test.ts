import { describe, expect, it } from 'vite-plus/test';
import {
	canReadHistory,
	eventBadgeVariant,
	eventLabel,
	historyDate,
	historyDetail,
	historyRelease,
	historyTitle,
	type HistoryItem
} from './history.js';

function item(
	overrides: Partial<Omit<HistoryItem, 'data'>> & { data?: unknown } = {}
): HistoryItem {
	const { data, ...rest } = overrides;
	return {
		id: 1,
		movieId: 7,
		movieTitle: 'The Matrix',
		movieYear: 1999,
		showId: null,
		showTitle: null,
		event: 'grabbed',
		data: data ?? { releaseTitle: 'The.Matrix.1999.1080p.BluRay' },
		createdAt: '2026-12-05T14:30:00.000Z',
		...rest
	} as HistoryItem;
}

describe('history helpers', () => {
	it('requires queue:read', () => {
		expect(canReadHistory(['queue:read'])).toBe(true);
		expect(canReadHistory(['library:read'])).toBe(false);
		expect(canReadHistory([])).toBe(false);
	});

	it('labels the known events and humanizes others', () => {
		expect(eventLabel('grabbed')).toBe('Grabbed');
		expect(eventLabel('imported')).toBe('Imported');
		expect(eventLabel('failed')).toBe('Failed');
		expect(eventLabel('blocklisted')).toBe('Blocklisted');
		expect(eventLabel('deleted')).toBe('Deleted');
		expect(eventLabel('queue.removed')).toBe('Queue removed');
	});

	it('badges failures and blocklistings as destructive', () => {
		expect(eventBadgeVariant('failed')).toBe('destructive');
		expect(eventBadgeVariant('blocklisted')).toBe('destructive');
		expect(eventBadgeVariant('imported')).toBe('default');
		expect(eventBadgeVariant('grabbed')).toBe('secondary');
		expect(eventBadgeVariant('deleted')).toBe('outline');
		expect(eventBadgeVariant('other')).toBe('outline');
	});

	it('prefers joined titles and falls back to the payload', () => {
		expect(historyTitle(item({}))).toBe('The Matrix');
		expect(
			historyTitle(
				item({ movieTitle: null, showTitle: 'Example Show', data: {} })
			)
		).toBe('Example Show');
		expect(
			historyTitle(
				item({
					movieTitle: null,
					showTitle: null,
					data: { showTitle: 'Payload Show' }
				})
			)
		).toBe('Payload Show');
		expect(historyTitle(item({ movieTitle: null, data: {} }))).toBe('Unknown title');
	});

	it('reads the release and the detail line from the payload', () => {
		expect(historyRelease(item({}))).toBe('The.Matrix.1999.1080p.BluRay');
		expect(historyDetail(item({ event: 'failed', data: { message: 'stalled' } }))).toBe(
			'stalled'
		);
		expect(
			historyDetail(item({ event: 'imported', data: { relativePath: 'movie.mkv' } }))
		).toBe('movie.mkv');
		expect(historyDetail(item({ data: {} }))).toBeNull();
		expect(historyRelease(item({ data: 'raw' }))).toBeNull();
	});

	it('formats the timestamp in local time', () => {
		for (const iso of [
			'2026-12-05T00:30:00.000Z',
			'2026-12-05T23:30:00.000Z',
			'2026-12-05T00:30:00.000+05:00',
			'2026-12-05T23:30:00.000-05:00'
		]) {
			expect(historyDate(iso)).toBe(new Date(iso).toLocaleString());
		}
		expect(historyDate('2026-12-05')).toBe('2026-12-05');
		expect(historyDate('')).toBe('-');
	});
});
