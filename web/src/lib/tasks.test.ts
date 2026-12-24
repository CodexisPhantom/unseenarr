import { describe, expect, it } from 'vite-plus/test';
import {
	patchTaskStatus,
	taskIntervalLabel,
	taskLastRunLabel,
	taskStatusBadgeVariant,
	taskStatusLabel,
	type TaskStatus
} from './tasks.js';

const task = (over: Partial<TaskStatus> = {}): TaskStatus => ({
	name: 'rss_sync',
	intervalSeconds: 1800,
	lastStatus: null,
	lastRunAt: null,
	lastError: null,
	...over
});

describe('taskIntervalLabel', () => {
	it('formats seconds, minutes, hours and days', () => {
		expect(taskIntervalLabel(5)).toBe('Every 5 seconds');
		expect(taskIntervalLabel(60)).toBe('Every minute');
		expect(taskIntervalLabel(3600)).toBe('Every hour');
		expect(taskIntervalLabel(5400)).toBe('Every 90 minutes');
		expect(taskIntervalLabel(86400)).toBe('Every day');
		expect(taskIntervalLabel(172800)).toBe('Every 2 days');
	});

	it('returns a dash for invalid intervals', () => {
		expect(taskIntervalLabel(0)).toBe('—');
		expect(taskIntervalLabel(Number.NaN)).toBe('—');
	});
});

describe('taskLastRunLabel', () => {
	it('shows Never when the task has not run', () => {
		expect(taskLastRunLabel(null)).toBe('Never');
		expect(taskLastRunLabel(undefined)).toBe('Never');
	});

	it('returns an invalid string unchanged', () => {
		expect(taskLastRunLabel('not a date')).toBe('not a date');
	});

	it('formats a valid timestamp', () => {
		const label = taskLastRunLabel('2026-01-02T03:04:05Z');
		expect(label).not.toBe('');
		expect(label).not.toBe('Never');
	});
});

describe('task status helpers', () => {
	it('labels statuses', () => {
		expect(taskStatusLabel(null)).toBe('Never run');
		expect(taskStatusLabel('running')).toBe('Running');
		expect(taskStatusLabel('ok')).toBe('OK');
		expect(taskStatusLabel('failed')).toBe('Failed');
		expect(taskStatusLabel('skipped')).toBe('Skipped');
		expect(taskStatusLabel('weird')).toBe('weird');
	});

	it('maps statuses to badge variants', () => {
		expect(taskStatusBadgeVariant(null)).toBe('outline');
		expect(taskStatusBadgeVariant('running')).toBe('secondary');
		expect(taskStatusBadgeVariant('ok')).toBe('default');
		expect(taskStatusBadgeVariant('failed')).toBe('destructive');
		expect(taskStatusBadgeVariant('skipped')).toBe('outline');
		expect(taskStatusBadgeVariant('weird')).toBe('outline');
	});
});

describe('patchTaskStatus', () => {
	it('replaces only the matching task', () => {
		const a = task({ name: 'a' });
		const b = task({ name: 'b' });
		const updated = task({ name: 'b', lastStatus: 'ok' });
		expect(patchTaskStatus([a, b], updated)).toEqual([a, updated]);
	});

	it('shows a run-now task as running and then finished in the cached list', () => {
		let cached = [task({ lastStatus: 'ok', lastRunAt: '2026-01-01T00:00:00Z' })];

		cached = patchTaskStatus(cached, task({ lastStatus: 'running' }));
		expect(taskStatusLabel(cached[0].lastStatus)).toBe('Running');
		expect(taskStatusBadgeVariant(cached[0].lastStatus)).toBe('secondary');

		cached = patchTaskStatus(cached, task({ lastStatus: 'ok', lastRunAt: '2026-01-02T00:00:00Z' }));
		expect(taskStatusLabel(cached[0].lastStatus)).toBe('OK');
		expect(taskStatusBadgeVariant(cached[0].lastStatus)).toBe('default');
	});
});
