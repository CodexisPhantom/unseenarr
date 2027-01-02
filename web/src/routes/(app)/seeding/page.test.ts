// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { QueryClient } from '@tanstack/svelte-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { SeedingItem } from '#lib/seeding.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import SeedingPageView from './+page.svelte';

vi.mock('$app/paths', () => ({
  resolve: (path: string, params?: Record<string, string>) => {
    let resolved = (path.startsWith('/') ? path : `/${path}`).replace('/(app)', '');
    for (const [key, value] of Object.entries(params ?? {})) {
      resolved = resolved.replace(`[${key}]`, value);
    }
    return resolved;
  }
}));
vi.mock('#lib/api/client.js', () => ({
  api: { GET: vi.fn() }
}));

const get = vi.mocked(api.GET);

function item(overrides: Partial<SeedingItem> = {}): SeedingItem {
  return {
    id: 1,
    movieId: 42,
    movieTitle: 'The Matrix',
    movieYear: 1999,
    showId: null,
    showTitle: null,
    releaseTitle: 'The.Matrix.1999.1080p.BluRay',
    downloadClientId: 1,
    downloadClientName: 'qBit',
    indexerId: 2,
    indexerName: 'Alpha',
    torrentHash: 'abc',
    crossSeed: false,
    sourceDownloadId: 1,
    sourceHash: 'abc',
    status: 'open',
    reason: null,
    torrentState: 'uploading',
    ratio: 0.75,
    seedingTimeSeconds: 1800,
    minimumRatio: 1.5,
    minimumSeedTimeSeconds: 7200,
    rule: 'both',
    remainingRatio: 0.75,
    remainingSeedTimeSeconds: 5400,
    ...overrides
  };
}

const openItem = item();
const atRiskItem = item({
  id: 2,
  movieId: 43,
  movieTitle: 'The Matrix Reloaded',
  movieYear: 2003,
  status: 'atRisk',
  reason: 'paused',
  torrentState: 'pausedUP'
});
const unknownItem = item({
  id: 3,
  movieId: null,
  movieTitle: null,
  movieYear: null,
  showId: 7,
  showTitle: 'Example Show',
  status: 'unknown',
  reason: 'unreachable',
  torrentState: null,
  ratio: null,
  seedingTimeSeconds: null,
  remainingRatio: null,
  remainingSeedTimeSeconds: null
});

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
    permissions: ['queue:read'],
    scopedPermissions: []
  };
  get.mockImplementation((async (path: string, options?: { params?: { query?: { status?: string } } }) => {
    if (path === '/api/v1/seeding') {
      const status = options?.params?.query?.status;
      const all = [openItem, atRiskItem, unknownItem];
      return {
        data: status ? all.filter((entry) => entry.status === status) : all,
        error: undefined,
        response: { status: 200 }
      };
    }
    throw new Error(`Unexpected GET ${path}`);
  }) as never);
});

afterEach(() => {
  cleanup();
  session.me = null;
  vi.clearAllMocks();
});

describe('SeedingPage', () => {
  it('lists torrents with indexer, ratio, seed time, status and what is left', async () => {
    render(SeedingPageView, {}, { wrapper: QueryWrapper });

    expect(await screen.findByText('The Matrix')).toBeTruthy();
    expect(get).toHaveBeenCalledWith('/api/v1/seeding', { params: { query: {} } });
    expect(screen.getByText('3 torrents')).toBeTruthy();
    expect(screen.getAllByText('The.Matrix.1999.1080p.BluRay').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Alpha').length).toBeGreaterThan(0);
    expect(screen.getAllByText('0.75 / 1.5').length).toBeGreaterThan(0);
    expect(screen.getAllByText('30m / 2h').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Open').length).toBeGreaterThan(0);
    expect(screen.getAllByText('At risk').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Unknown').length).toBeGreaterThan(0);
    expect(screen.getAllByText(/ratio 0.75, time 1h 30m/).length).toBeGreaterThan(0);
    expect(screen.getByText('The Matrix').closest('a')?.getAttribute('href')).toBe(
      '/library/42'
    );
    expect(screen.getByText('Example Show').closest('a')?.getAttribute('href')).toBe('/shows/7');
    expect(screen.getByText(/torrent is paused/)).toBeTruthy();
    expect(screen.getByText(/could not be reached/)).toBeTruthy();
  });

  it('filters by status on the server', async () => {
    render(SeedingPageView, {}, { wrapper: QueryWrapper });
    await screen.findByText('The Matrix');

    await fireEvent.change(screen.getByLabelText('Status'), { target: { value: 'atRisk' } });

    expect(await screen.findByText('The Matrix Reloaded')).toBeTruthy();
    expect(get).toHaveBeenLastCalledWith('/api/v1/seeding', {
      params: { query: { status: 'atRisk' } }
    });
    expect(screen.getByText('1 torrent')).toBeTruthy();
  });

  it('shows no access without queue:read', async () => {
    session.me = { ...session.me!, permissions: [] };

    render(SeedingPageView, {}, { wrapper: QueryWrapper });

    expect(screen.getByText('No access')).toBeTruthy();
    expect(get).not.toHaveBeenCalled();
  });

  it('shows a loading state and an error message', async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    let resolve!: (value: unknown) => void;
    get.mockReturnValueOnce(
      new Promise((done) => {
        resolve = done;
      }) as never
    );

    render(SeedingPageView, {}, { wrapper: QueryWrapper, wrapperProps: { client } });

    expect(screen.getByText('Loading…')).toBeTruthy();
    resolve({
      data: undefined,
      error: { detail: 'The seeding list is unavailable.' },
      response: { status: 500 }
    });
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toBe('The seeding list is unavailable.');
  });

  it('shows the empty message when no torrent is listed', async () => {
    get.mockResolvedValue({
      data: [],
      error: undefined,
      response: { status: 200 }
    } as never);

    render(SeedingPageView, {}, { wrapper: QueryWrapper });

    expect(await screen.findByText(/No seeding torrents/)).toBeTruthy();
  });

  it('shows a source torrent and its cross-seed targets together', async () => {
    const source = item({
      id: 4,
      releaseTitle: 'The.Matrix.1999.1080p.BluRay',
      torrentHash: 'source',
      sourceHash: 'source',
      sourceDownloadId: 4,
      crossSeed: false
    });
    const target = item({
      id: 1,
      releaseTitle: 'The.Matrix.1999.2160p.BluRay.x265-TARGET',
      indexerName: 'Target',
      torrentHash: 'target',
      sourceHash: 'source',
      sourceDownloadId: 4,
      crossSeed: true
    });
    get.mockResolvedValue({
      data: [target, source],
      error: undefined,
      response: { status: 200 }
    } as never);

    render(SeedingPageView, {}, { wrapper: QueryWrapper });

    expect(await screen.findByText('The.Matrix.1999.2160p.BluRay.x265-TARGET')).toBeTruthy();
    expect(screen.getByText('Cross-seed')).toBeTruthy();
    const rows = document.querySelectorAll('tr[data-cross-seed-group="1:source"]');
    expect(rows.length).toBe(2);
    expect(rows[0].textContent).toContain('The.Matrix.1999.1080p.BluRay');
    expect(rows[1].textContent).toContain('The.Matrix.1999.2160p.BluRay.x265-TARGET');
  });
});
