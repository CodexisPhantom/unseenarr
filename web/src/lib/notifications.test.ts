import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vite-plus/test';
import {
  createRequestBody,
  draftOf,
  draftProblem,
  eventLabel,
  eventOptionsForKind,
  eventsForKind,
  isArrKind,
  isNotificationEvent,
  isNotificationKind,
  kindLabel,
  NOTIFICATION_EVENTS,
  NOTIFICATION_KINDS,
  requestBody,
  testButton,
  testQueuedMessage,
  urlPlaceholder,
  type Draft,
  type NotificationEvent,
  type NotificationTarget
} from './notifications.js';

const allEvents: NotificationEvent[] = [
  'grabbed',
  'imported',
  'failed',
  'request_created',
  'request_approved',
  'request_denied',
  'request_fulfilled'
];

const target: NotificationTarget = {
  id: 3,
  name: 'Ops',
  kind: 'discord',
  hasUrl: true,
  urlMustBeReentered: false,
  events: ['failed', 'bogus'] as unknown as NotificationEvent[],
  enabled: false,
  createdAt: '2026-01-01T00:00:00Z'
};

function valid(): Draft {
  return {
    name: 'Ops',
    kind: 'webhook',
    url: 'https://example.com/hook',
    events: ['grabbed'],
    enabled: true
  };
}

describe('notifications', () => {
  it('lists kinds and events', () => {
    expect(NOTIFICATION_KINDS.map((kind) => kind.value)).toEqual([
      'webhook',
      'discord',
      'radarr_webhook',
      'sonarr_webhook'
    ]);
    expect(NOTIFICATION_EVENTS.map((event) => event.value)).toEqual(allEvents);
  });

  it('lists every event in the generated API schema', () => {
    const openapi = JSON.parse(
      readFileSync(new URL('../../../openapi.json', import.meta.url), 'utf8')
    ) as { components: { schemas: { NotificationEvent: { enum: string[] } } } };
    expect(NOTIFICATION_EVENTS.map((event) => event.value)).toEqual(
      openapi.components.schemas.NotificationEvent.enum
    );
  });

  it('recognizes kinds and events', () => {
    expect(isNotificationKind('webhook')).toBe(true);
    expect(isNotificationKind('discord')).toBe(true);
    expect(isNotificationKind('radarr_webhook')).toBe(true);
    expect(isNotificationKind('sonarr_webhook')).toBe(true);
    expect(isNotificationKind('email')).toBe(false);
    for (const event of allEvents) expect(isNotificationEvent(event)).toBe(true);
    expect(isNotificationEvent('other')).toBe(false);
  });

  it('labels kinds and events, falling back to the raw value', () => {
    expect(kindLabel('webhook')).toBe('Webhook');
    expect(kindLabel('discord')).toBe('Discord');
    expect(kindLabel('radarr_webhook')).toBe('Webhook (Radarr format)');
    expect(kindLabel('sonarr_webhook')).toBe('Webhook (Sonarr format)');
    expect(kindLabel('email')).toBe('email');
    expect(eventLabel('grabbed')).toBe('Grabbed');
    expect(eventLabel('imported')).toBe('Imported');
    expect(eventLabel('failed')).toBe('Failed');
    expect(eventLabel('request_created')).toBe('Request created');
    expect(eventLabel('request_approved')).toBe('Request approved');
    expect(eventLabel('request_denied')).toBe('Request denied');
    expect(eventLabel('request_fulfilled')).toBe('Request fulfilled');
    expect(eventLabel('other')).toBe('other');
  });

  it('gives a placeholder per kind', () => {
    expect(urlPlaceholder('discord')).toBe('https://discord.com/api/webhooks/…');
    expect(urlPlaceholder('webhook')).toBe('https://example.com/hooks/unseenarr');
  });

  it('starts a new draft with defaults', () => {
    expect(draftOf(null)).toEqual({
      name: '',
      kind: 'webhook',
      url: '',
      events: allEvents,
      enabled: true
    });
  });

  it('fills a draft from an existing target without the URL', () => {
    expect(draftOf(target)).toEqual({
      name: 'Ops',
      kind: 'discord',
      url: '',
      events: ['failed'],
      enabled: false
    });
  });

  it('keeps every event a target has when nothing changes', () => {
    const draft = draftOf({ ...target, kind: 'discord', events: allEvents });
    expect(draft.events).toEqual(allEvents);
    expect(requestBody(draft).events).toEqual(allEvents);
  });

  it('drops events the target kind cannot receive', () => {
    expect(draftOf({ ...target, kind: 'radarr_webhook', events: allEvents }).events).toEqual([
      'grabbed',
      'imported'
    ]);
  });

  it('falls back to webhook for an unknown kind', () => {
    expect(draftOf({ ...target, kind: 'email' }).kind).toBe('webhook');
  });

  it('reports each problem', () => {
    expect(draftProblem({ ...valid(), name: '  ' }, false)).toBe('Enter a name.');
    expect(draftProblem({ ...valid(), url: ' ' }, false)).toBe('Enter the URL.');
    expect(draftProblem({ ...valid(), url: 'ftp://x' }, false)).toBe(
      'The URL must start with http:// or https://.'
    );
    expect(draftProblem({ ...valid(), events: [] }, false)).toBe('Select at least one event.');
    expect(draftProblem(valid(), false)).toBe('');
  });

  it('refuses Failed for arr-format kinds but allows it elsewhere', () => {
    for (const kind of ['radarr_webhook', 'sonarr_webhook'] as const) {
      expect(isArrKind(kind)).toBe(true);
      expect(draftProblem({ ...valid(), kind, events: ['grabbed', 'failed'] }, false)).toBe(
        `${kindLabel(kind)} targets cannot receive Failed events. Uncheck Failed.`
      );
      expect(draftProblem({ ...valid(), kind, events: ['request_created'] }, false)).toBe(
        `${kindLabel(kind)} targets cannot receive Request created events. Uncheck Request created.`
      );
      expect(draftProblem({ ...valid(), kind, events: ['grabbed'] }, false)).toBe('');
    }
    for (const kind of ['webhook', 'discord'] as const) {
      expect(isArrKind(kind)).toBe(false);
      expect(draftProblem({ ...valid(), kind, events: ['failed'] }, false)).toBe('');
      expect(
        draftProblem({ ...valid(), kind, events: ['request_created', 'request_fulfilled'] }, false)
      ).toBe('');
    }
  });

  it('offers only the events a kind can receive', () => {
    for (const kind of ['webhook', 'discord'] as const) {
      expect(eventOptionsForKind(kind).map((option) => option.value)).toEqual(allEvents);
    }
    for (const kind of ['radarr_webhook', 'sonarr_webhook'] as const) {
      expect(eventOptionsForKind(kind).map((option) => option.value)).toEqual([
        'grabbed',
        'imported'
      ]);
    }
  });

  it('drops events a kind cannot receive when switching kind', () => {
    expect(eventsForKind('radarr_webhook', allEvents)).toEqual(['grabbed', 'imported']);
    expect(eventsForKind('sonarr_webhook', ['failed'])).toEqual([]);
    expect(eventsForKind('webhook', allEvents)).toEqual(allEvents);
    expect(eventsForKind('discord', ['failed', 'request_created'])).toEqual([
      'failed',
      'request_created'
    ]);
  });

  it('allows an empty URL when editing', () => {
    expect(draftProblem({ ...valid(), url: '' }, true)).toBe('');
    expect(draftProblem({ ...valid(), url: 'nope' }, true)).toBe(
      'The URL must start with http:// or https://.'
    );
  });

  it('omits a blank URL from the update body', () => {
    expect(requestBody({ ...valid(), name: ' Ops ', url: '  ' })).toEqual({
      name: 'Ops',
      url: undefined,
      events: ['grabbed'],
      enabled: true
    });
  });

  it('includes a typed URL in the update body', () => {
    expect(requestBody({ ...valid(), url: ' https://a.test ' }).url).toBe('https://a.test');
  });

  it('adds kind and URL to the create body', () => {
    expect(createRequestBody({ ...valid(), kind: 'discord', url: ' https://a.test ' })).toEqual({
      name: 'Ops',
      url: 'https://a.test',
      events: ['grabbed'],
      enabled: true,
      kind: 'discord'
    });
  });

  it('marks only the target being tested as pending', () => {
    const pending = new Set([3]);
    expect(testButton(pending, 3)).toEqual({ disabled: true, label: 'Sending…' });
    expect(testButton(pending, 4)).toEqual({ disabled: false, label: 'Send test' });
    expect(testButton(new Set(), 3)).toEqual({ disabled: false, label: 'Send test' });
  });

  it('confirms a test as queued without claiming delivery', () => {
    expect(testQueuedMessage('Ops')).toBe('Test queued for Ops');
  });
});
