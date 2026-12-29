// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import {
	CELL_EVENT_LIMIT,
	addMonths,
	dayLabel,
	gridRange,
	monthKey,
	monthLabel,
	monthGrid,
	monthOf,
	todayIso
} from '#lib/calendar.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import CalendarPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string, params?: Record<string, string>) => {
		if (path === '/(app)/library/[id]') return `/library/${params?.id}`;
		if (path === '/(app)/shows/[id]') return `/shows/${params?.id}`;
		return path.startsWith('/') ? path : `/${path}`;
	}
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn() }
}));

const get = vi.mocked(api.GET);

const today = todayIso();
const month = monthOf(today);
const todayNumber = Number(today.slice(8, 10));
const movieNumber = todayNumber === 10 ? 11 : 10;
const episodeNumber = todayNumber === 12 ? 13 : 12;
const day = (number: number) => `${monthKey(month)}-${String(number).padStart(2, '0')}`;
const movieDate = day(movieNumber);
const episodeDate = day(episodeNumber);

const events = [
	{
		kind: 'movie',
		date: movieDate,
		movieId: 1,
		title: 'Alpha Movie',
		year: 2026,
		releaseType: 'digital',
		posterPath: '/alpha.jpg'
	},
	{
		kind: 'episode',
		date: episodeDate,
		showId: 2,
		episodeId: 3,
		title: 'Default Show',
		seasonNumber: 1,
		episodeNumber: 2,
		episodeTitle: 'Pilot',
		posterPath: null
	}
];

function mockCalendar(data: unknown[] = events) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/calendar') return { data, error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

beforeEach(async () => {
	await setup();
	session.me = {
		user: {
			id: 'u1',
			name: 'Member',
			email: 'member@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: ['library:read'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('CalendarPage', () => {
	it('shows movie releases and episode air dates in the month view', async () => {
		mockCalendar();
		render(CalendarPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByRole('heading', { name: monthLabel(month) })).toBeTruthy();
		expect(await screen.findByText('2 events this month')).toBeTruthy();
		const movieLink = await screen.findByRole('link', {
			name: 'Alpha Movie: Digital release · 2026'
		});
		expect(movieLink.getAttribute('href')).toBe('/library/1');
		expect(movieLink.getAttribute('title')).toBe('Alpha Movie: Digital release · 2026');
		const showLink = screen.getByRole('link', { name: 'Default Show: S01E02 · Pilot' });
		expect(showLink.getAttribute('href')).toBe('/shows/2');
		expect(screen.getByText('No releases or episodes on this day.')).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/calendar', {
			params: { query: gridRange(month) }
		});
	});

	it('selects a day to show its releases and episodes below the grid', async () => {
		mockCalendar();
		render(CalendarPage, {}, { wrapper: QueryWrapper });

		await screen.findByText('2 events this month');
		const movieDay = screen.getByRole('button', {
			name: `${dayLabel(movieDate)}, 1 event`
		});
		await fireEvent.click(movieDay);

		expect(await screen.findByRole('heading', { name: dayLabel(movieDate) })).toBeTruthy();
		const links = screen.getAllByRole('link', { name: /Alpha Movie/ });
		expect(links.length).toBeGreaterThanOrEqual(2);
		expect(links.every((link) => link.getAttribute('href') === '/library/1')).toBe(true);
		expect(screen.getByText('1 event', { selector: 'span' })).toBeTruthy();
	});

	it('switches to a list grouped by day', async () => {
		mockCalendar();
		render(CalendarPage, {}, { wrapper: QueryWrapper });

		await screen.findByText('2 events this month');
		await fireEvent.click(screen.getByRole('button', { name: 'List' }));

		expect(screen.getByRole('heading', { name: dayLabel(movieDate) })).toBeTruthy();
		expect(screen.getByRole('heading', { name: dayLabel(episodeDate) })).toBeTruthy();
		expect(screen.getByRole('link', { name: /Alpha Movie/ }).getAttribute('href')).toBe(
			'/library/1'
		);
		expect(screen.getByRole('link', { name: /Default Show/ }).getAttribute('href')).toBe(
			'/shows/2'
		);
		expect(screen.getByText('Digital release · 2026')).toBeTruthy();
		expect(screen.getByText('S01E02 · Pilot')).toBeTruthy();
		expect(screen.queryByText('Sun')).toBeNull();
	});

	it('moves between months and returns to today', async () => {
		mockCalendar();
		render(CalendarPage, {}, { wrapper: QueryWrapper });

		await screen.findByText('2 events this month');
		const next = addMonths(month, 1);
		await fireEvent.click(screen.getByRole('button', { name: 'Next month' }));
		expect(await screen.findByRole('heading', { name: monthLabel(next) })).toBeTruthy();
		await vi.waitFor(() => {
			expect(get).toHaveBeenCalledWith('/api/v1/calendar', {
				params: { query: gridRange(next) }
			});
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Today' }));
		expect(await screen.findByRole('heading', { name: monthLabel(month) })).toBeTruthy();

		const previous = addMonths(month, -1);
		await fireEvent.click(screen.getByRole('button', { name: 'Previous month' }));
		expect(await screen.findByRole('heading', { name: monthLabel(previous) })).toBeTruthy();
	});

	it('reports a failed calendar load', async () => {
		get.mockResolvedValue({
			data: undefined,
			error: { detail: 'The calendar is unavailable.' }
		} as never);
		const client = new QueryClient({
			defaultOptions: { queries: { retry: false } }
		});
		render(CalendarPage, {}, { wrapper: QueryWrapper, wrapperProps: { client } });

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('The calendar is unavailable.');
	});

	it('shows the empty list message when the month has no events', async () => {
		mockCalendar([]);
		render(CalendarPage, {}, { wrapper: QueryWrapper });

		await screen.findByText('0 events this month');
		await fireEvent.click(screen.getByRole('button', { name: 'List' }));
		expect(
			screen.getByText(`No releases or episode air dates in ${monthLabel(month)}.`)
		).toBeTruthy();
	});

	it('shows every event for a day from the more button', async () => {
		const crowdedDate = day(15);
		const crowded = Array.from({ length: CELL_EVENT_LIMIT + 1 }, (_, index) => ({
			kind: 'movie' as const,
			date: crowdedDate,
			movieId: 100 + index,
			title: `Crowd ${index + 1}`,
			year: 2026,
			releaseType: 'digital' as const,
			posterPath: null
		}));
		mockCalendar(crowded);
		render(CalendarPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText(`${CELL_EVENT_LIMIT + 1} events this month`)).toBeTruthy();
		const more = screen.getByRole('button', {
			name: `Show all ${CELL_EVENT_LIMIT + 1} events on ${dayLabel(crowdedDate)}`
		});
		await fireEvent.click(more);
		expect(await screen.findByRole('heading', { name: dayLabel(crowdedDate) })).toBeTruthy();
		expect(screen.getByRole('link', { name: 'Crowd 4' })).toBeTruthy();
		expect(screen.getByText(`${CELL_EVENT_LIMIT + 1} events`)).toBeTruthy();
	});

	it('selects an adjacent-month day without counting its events in the month header', async () => {
		let targetMonth = month;
		let adjacent = monthGrid(targetMonth)
			.flat()
			.find((value) => !value.startsWith(`${monthKey(targetMonth)}-`));
		if (!adjacent) {
			targetMonth = addMonths(month, 1);
			adjacent = monthGrid(targetMonth)
				.flat()
				.find((value) => !value.startsWith(`${monthKey(targetMonth)}-`));
		}
		if (!adjacent) throw new Error('The month grid has no adjacent day.');

		const key = monthKey(targetMonth);
		const monthEvents = [
			{
				kind: 'movie' as const,
				date: `${key}-10`,
				movieId: 1,
				title: 'Alpha Movie',
				year: 2026,
				releaseType: 'digital' as const,
				posterPath: null
			},
			{
				kind: 'episode' as const,
				date: `${key}-12`,
				showId: 2,
				episodeId: 3,
				title: 'Default Show',
				seasonNumber: 1,
				episodeNumber: 2,
				episodeTitle: 'Pilot',
				posterPath: null
			}
		];
		const adjacentEvent = {
			kind: 'movie' as const,
			date: adjacent,
			movieId: 9,
			title: 'Adjacent Movie',
			year: 2026,
			releaseType: 'digital' as const,
			posterPath: null
		};
		mockCalendar([...monthEvents, adjacentEvent]);
		render(CalendarPage, {}, { wrapper: QueryWrapper });
		if (targetMonth !== month) {
			await screen.findByText('0 events this month');
			await fireEvent.click(screen.getByRole('button', { name: 'Next month' }));
		}

		expect(await screen.findByText('2 events this month')).toBeTruthy();
		await fireEvent.click(
			screen.getByRole('button', { name: `${dayLabel(adjacent)}, 1 event` })
		);
		expect(await screen.findByRole('heading', { name: dayLabel(adjacent) })).toBeTruthy();
		expect(screen.getByRole('link', { name: 'Adjacent Movie' }).getAttribute('href')).toBe(
			'/library/9'
		);
		expect(screen.queryByText('3 events this month')).toBeNull();
	});

	it('shows no access without library:read', async () => {
		session.me = null;
		mockCalendar();
		render(CalendarPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByRole('heading', { name: 'No access' })).toBeTruthy();
		expect(get).not.toHaveBeenCalled();
	});
});
