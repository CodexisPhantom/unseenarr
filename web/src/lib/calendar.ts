import type { components } from './api/schema.js';
import { episodeCode } from './shows.js';

export type CalendarEvent = components['schemas']['CalendarEvent'];

export interface Month {
	year: number;
	/** 1 to 12. */
	month: number;
}

export interface EventGroup {
	day: string;
	events: CalendarEvent[];
}

export const weekdays = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'] as const;
export const CELL_EVENT_LIMIT = 3;

const monthNames = [
	'January',
	'February',
	'March',
	'April',
	'May',
	'June',
	'July',
	'August',
	'September',
	'October',
	'November',
	'December'
] as const;

const dayNames = [
	'Sunday',
	'Monday',
	'Tuesday',
	'Wednesday',
	'Thursday',
	'Friday',
	'Saturday'
] as const;

const pad2 = (value: number): string => String(value).padStart(2, '0');

function utcDate(iso: string): Date {
	const [year, month, day] = iso.split('-').map(Number);
	const date = new Date(0);
	date.setUTCFullYear(year, month - 1, day);
	return date;
}

function isoFromUtc(date: Date): string {
	return `${String(date.getUTCFullYear()).padStart(4, '0')}-${pad2(date.getUTCMonth() + 1)}-${pad2(date.getUTCDate())}`;
}

/** `YYYY-MM-DD` of the local date, which is the day shown to the user. */
export function todayIso(now = new Date()): string {
	return `${String(now.getFullYear()).padStart(4, '0')}-${pad2(now.getMonth() + 1)}-${pad2(now.getDate())}`;
}

export function monthOf(iso: string): Month {
	const [year, month] = iso.split('-').map(Number);
	return { year, month };
}

export function monthKey({ year, month }: Month): string {
	return `${String(year).padStart(4, '0')}-${pad2(month)}`;
}

export function addMonths({ year, month }: Month, delta: number): Month {
	const total = year * 12 + (month - 1) + delta;
	return { year: Math.floor(total / 12), month: (((total % 12) + 12) % 12) + 1 };
}

export function daysInMonth({ year, month }: Month): number {
	const date = new Date(0);
	date.setUTCFullYear(year, month, 0);
	return date.getUTCDate();
}

export function firstDay(month: Month): string {
	return `${monthKey(month)}-01`;
}

export function lastDay(month: Month): string {
	return `${monthKey(month)}-${pad2(daysInMonth(month))}`;
}

export function monthLabel(month: Month): string {
	return `${monthNames[month.month - 1]} ${String(month.year).padStart(4, '0')}`;
}

/** Weeks covering `month`, Sunday first, each holding seven `YYYY-MM-DD` days. */
export function monthGrid(month: Month): string[][] {
	const first = utcDate(firstDay(month));
	const last = utcDate(lastDay(month));
	const cursor = new Date(first);
	cursor.setUTCDate(cursor.getUTCDate() - cursor.getUTCDay());
	const end = new Date(last);
	end.setUTCDate(end.getUTCDate() + (6 - end.getUTCDay()));
	const weeks: string[][] = [];
	let week: string[] = [];
	while (cursor <= end) {
		week.push(isoFromUtc(cursor));
		if (cursor.getUTCDay() === 6) {
			weeks.push(week);
			week = [];
		}
		cursor.setUTCDate(cursor.getUTCDate() + 1);
	}
	return weeks;
}

/** The first and last grid day shown for `month`, including adjacent days. */
export function gridRange(month: Month): { start: string; end: string } {
	const weeks = monthGrid(month);
	return { start: weeks[0][0], end: weeks[weeks.length - 1][6] };
}

export function dayOfMonth(iso: string): number {
	return Number(iso.slice(8, 10));
}

export function dayLabel(iso: string): string {
	const date = utcDate(iso);
	return `${dayNames[date.getUTCDay()]}, ${monthNames[date.getUTCMonth()]} ${date.getUTCDate()}, ${date.getUTCFullYear()}`;
}

/** The day selected when `month` opens: today in this month, else its first day. */
export function initialSelection(month: Month, today: string): string {
	return monthKey(month) === monthKey(monthOf(today)) ? today : firstDay(month);
}

export function releaseLabel(releaseType: string): string {
	if (releaseType === 'cinema') return 'Cinema release';
	if (releaseType === 'digital') return 'Digital release';
	if (releaseType === 'physical') return 'Physical release';
	return 'Release';
}

export function eventKey(event: CalendarEvent): string {
	if (event.kind === 'movie') {
		return `movie-${event.movieId}-${event.releaseType}-${event.date}`;
	}
	return `episode-${event.episodeId}-${event.date}`;
}

export function eventKindLabel(event: CalendarEvent): string {
	return event.kind === 'movie' ? 'Movie' : 'Episode';
}

export function eventCellLabel(event: CalendarEvent): string {
	if (event.kind === 'movie') return event.title;
	return `${event.title} ${episodeCode(event)}`;
}

export function eventMeta(event: CalendarEvent): string {
	if (event.kind === 'movie') {
		return `${releaseLabel(event.releaseType)} · ${event.year}`;
	}
	return `${episodeCode(event)} · ${event.episodeTitle}`;
}

function compareEvents(a: CalendarEvent, b: CalendarEvent): number {
	const byDate = a.date.localeCompare(b.date);
	if (byDate !== 0) return byDate;
	const byKind = eventKindOrder(a) - eventKindOrder(b);
	if (byKind !== 0) return byKind;
	const byTitle = a.title.localeCompare(b.title);
	if (byTitle !== 0) return byTitle;
	if (a.kind === 'movie' && b.kind === 'movie') {
		const byId = a.movieId - b.movieId;
		if (byId !== 0) return byId;
		return releaseTypeOrder(a.releaseType) - releaseTypeOrder(b.releaseType);
	}
	if (a.kind === 'episode' && b.kind === 'episode') {
		const bySeason = a.seasonNumber - b.seasonNumber;
		if (bySeason !== 0) return bySeason;
		const byEpisode = a.episodeNumber - b.episodeNumber;
		if (byEpisode !== 0) return byEpisode;
		return a.episodeId - b.episodeId;
	}
	return 0;
}

function eventKindOrder(event: CalendarEvent): number {
	return event.kind === 'movie' ? 0 : 1;
}

function releaseTypeOrder(releaseType: string): number {
	if (releaseType === 'cinema') return 0;
	if (releaseType === 'digital') return 1;
	if (releaseType === 'physical') return 2;
	return 3;
}

/** A sorted copy of `events`; never changes the input. */
export function sortEvents(events: readonly CalendarEvent[]): CalendarEvent[] {
	return [...events].sort(compareEvents);
}

export function eventsInMonth(
	events: readonly CalendarEvent[],
	month: Month
): CalendarEvent[] {
	const prefix = `${monthKey(month)}-`;
	return sortEvents(events.filter((event) => event.date.startsWith(prefix)));
}

export function eventsOnDay(
	events: readonly CalendarEvent[],
	day: string
): CalendarEvent[] {
	return sortEvents(events.filter((event) => event.date === day));
}

export function groupEventsByDay(events: readonly CalendarEvent[]): EventGroup[] {
	const groups: EventGroup[] = [];
	for (const event of sortEvents(events)) {
		const last = groups[groups.length - 1];
		if (last?.day === event.date) {
			last.events.push(event);
		} else {
			groups.push({ day: event.date, events: [event] });
		}
	}
	return groups;
}
