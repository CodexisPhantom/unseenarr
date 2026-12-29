import { describe, expect, it } from 'vite-plus/test';
import {
	addMonths,
	CELL_EVENT_LIMIT,
	dayLabel,
	dayOfMonth,
	daysInMonth,
	eventCellLabel,
	eventKey,
	eventKindLabel,
	eventMeta,
	eventsInMonth,
	eventsOnDay,
	firstDay,
	gridRange,
	groupEventsByDay,
	initialSelection,
	lastDay,
	monthGrid,
	monthKey,
	monthLabel,
	monthOf,
	releaseLabel,
	sortEvents,
	todayIso,
	weekdays,
	type CalendarEvent
} from './calendar.js';

const movie = (overrides: Partial<Extract<CalendarEvent, { kind: 'movie' }>> = {}): CalendarEvent => ({
	kind: 'movie',
	date: '2026-03-15',
	movieId: 1,
	title: 'Alpha Movie',
	year: 2026,
	releaseType: 'digital',
	posterPath: null,
	...overrides
});

const episode = (
	overrides: Partial<Extract<CalendarEvent, { kind: 'episode' }>> = {}
): CalendarEvent => ({
	kind: 'episode',
	date: '2026-03-05',
	showId: 2,
	episodeId: 3,
	title: 'Default Show',
	seasonNumber: 1,
	episodeNumber: 2,
	episodeTitle: 'Pilot',
	posterPath: null,
	...overrides
});

describe('calendar dates', () => {
	it('formats today from local date parts', () => {
		expect(todayIso(new Date(2026, 2, 5, 23, 59))).toBe('2026-03-05');
		expect(todayIso(new Date(2024, 0, 9, 0, 1))).toBe('2024-01-09');
	});

	it('converts between dates and months', () => {
		expect(monthOf('2026-03-15')).toEqual({ year: 2026, month: 3 });
		expect(monthKey({ year: 2026, month: 3 })).toBe('2026-03');
		expect(monthKey({ year: 42, month: 9 })).toBe('0042-09');
		expect(monthLabel({ year: 2026, month: 3 })).toBe('March 2026');
	});

	it('moves months across year boundaries in both directions', () => {
		expect(addMonths({ year: 2026, month: 12 }, 1)).toEqual({ year: 2027, month: 1 });
		expect(addMonths({ year: 2026, month: 1 }, -1)).toEqual({ year: 2025, month: 12 });
		expect(addMonths({ year: 2026, month: 3 }, -15)).toEqual({ year: 2024, month: 12 });
	});

	it('knows the length of each month', () => {
		expect(daysInMonth({ year: 2024, month: 2 })).toBe(29);
		expect(daysInMonth({ year: 2026, month: 2 })).toBe(28);
		expect(daysInMonth({ year: 2026, month: 4 })).toBe(30);
		expect(firstDay({ year: 2026, month: 3 })).toBe('2026-03-01');
		expect(lastDay({ year: 2026, month: 3 })).toBe('2026-03-31');
	});

	it('builds a Sunday-first month grid and its full range', () => {
		expect(weekdays).toHaveLength(7);
		const february = monthGrid({ year: 2026, month: 2 });
		expect(february).toHaveLength(4);
		expect(february[0]).toEqual([
			'2026-02-01',
			'2026-02-02',
			'2026-02-03',
			'2026-02-04',
			'2026-02-05',
			'2026-02-06',
			'2026-02-07'
		]);
		expect(february[3][6]).toBe('2026-02-28');
		expect(gridRange({ year: 2026, month: 2 })).toEqual({
			start: '2026-02-01',
			end: '2026-02-28'
		});

		const april = monthGrid({ year: 2026, month: 4 });
		expect(april).toHaveLength(5);
		expect(april[0][0]).toBe('2026-03-29');
		expect(april[4][6]).toBe('2026-05-02');
		expect(gridRange({ year: 2026, month: 4 })).toEqual({
			start: '2026-03-29',
			end: '2026-05-02'
		});
	});

	it('keeps years below 100 in the proleptic calendar', () => {
		expect(daysInMonth({ year: 0, month: 2 })).toBe(29);
		expect(monthGrid({ year: 42, month: 9 }).flat()).toContain('0042-09-15');
		expect(dayLabel('0042-09-15')).toContain('September 15, 42');
	});

	it('formats day numbers and labels', () => {
		expect(dayOfMonth('2026-03-05')).toBe(5);
		expect(dayLabel('2026-03-05')).toBe('Thursday, March 5, 2026');
	});

	it('opens on today in the current month and on the first elsewhere', () => {
		const march = { year: 2026, month: 3 };
		expect(initialSelection(march, '2026-03-15')).toBe('2026-03-15');
		expect(initialSelection(march, '2026-04-15')).toBe('2026-03-01');
	});
});

describe('calendar events', () => {
	it('labels release types and event kinds', () => {
		expect(releaseLabel('cinema')).toBe('Cinema release');
		expect(releaseLabel('digital')).toBe('Digital release');
		expect(releaseLabel('physical')).toBe('Physical release');
		expect(releaseLabel('other')).toBe('Release');
		expect(eventKindLabel(movie())).toBe('Movie');
		expect(eventKindLabel(episode())).toBe('Episode');
	});

	it('keys and labels movie and episode events', () => {
		expect(eventKey(movie())).toBe('movie-1-digital-2026-03-15');
		expect(eventKey(episode())).toBe('episode-3-2026-03-05');
		expect(eventCellLabel(movie())).toBe('Alpha Movie');
		expect(eventCellLabel(episode())).toBe('Default Show S01E02');
		expect(eventMeta(movie())).toBe('Digital release · 2026');
		expect(eventMeta(episode())).toBe('S01E02 · Pilot');
	});

	it('sorts copies without changing the input order', () => {
		const input = [
			episode({ date: '2026-03-20', episodeId: 9 }),
			movie({ date: '2026-03-15', releaseType: 'physical' }),
			movie({ date: '2026-03-15', releaseType: 'digital' }),
			episode({ date: '2026-03-05', episodeId: 3 })
		];
		const sorted = sortEvents(input);
		expect(sorted.map(eventKey)).toEqual([
			'episode-3-2026-03-05',
			'movie-1-digital-2026-03-15',
			'movie-1-physical-2026-03-15',
			'episode-9-2026-03-20'
		]);
		expect(input[0].date).toBe('2026-03-20');
	});

	it('filters events by month and day', () => {
		const events = [
			movie({ date: '2026-03-31' }),
			episode({ date: '2026-04-01' }),
			episode({ date: '2026-03-05' }),
			movie({ date: '2026-03-05', releaseType: 'cinema' })
		];
		expect(eventsInMonth(events, { year: 2026, month: 3 }).map(eventKey)).toEqual([
			'movie-1-cinema-2026-03-05',
			'episode-3-2026-03-05',
			'movie-1-digital-2026-03-31'
		]);
		expect(eventsOnDay(events, '2026-03-05').map(eventKey)).toEqual([
			'movie-1-cinema-2026-03-05',
			'episode-3-2026-03-05'
		]);
		expect(eventsOnDay(events, '2026-03-06')).toEqual([]);
	});

	it('groups events by day in order', () => {
		const groups = groupEventsByDay([
			episode({ date: '2026-03-05' }),
			movie({ date: '2026-03-15' }),
			episode({ date: '2026-03-05', episodeId: 7, episodeNumber: 3 })
		]);
		expect(groups.map((group) => group.day)).toEqual(['2026-03-05', '2026-03-15']);
		expect(groups[0].events.map(eventKey)).toEqual([
			'episode-3-2026-03-05',
			'episode-7-2026-03-05'
		]);
		expect(groups[1].events).toHaveLength(1);
		expect(CELL_EVENT_LIMIT).toBe(3);
	});

	it('orders same-day episodes by season and episode number, not episode id text', () => {
		const sorted = sortEvents([
			episode({ date: '2026-03-15', episodeId: 10, seasonNumber: 1, episodeNumber: 10 }),
			episode({ date: '2026-03-15', episodeId: 2, seasonNumber: 1, episodeNumber: 2 })
		]);
		expect(sorted.map((event) => (event.kind === 'episode' ? event.episodeId : 0))).toEqual([
			2, 10
		]);
	});
});
