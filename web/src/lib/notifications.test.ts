import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vite-plus/test';
import {
  createRequestBody,
  defaultEventsForKind,
  draftOf,
  draftProblem,
  effectiveEvents,
  eventLabel,
  eventOptionsForDraft,
  eventOptionsForKind,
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
  'request_fulfilled',
  'seeding_stopped',
  'seeding_disappeared'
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
    const schemaEvents = openapi.components.schemas.NotificationEvent.enum;
    expect([...NOTIFICATION_EVENTS.map((event) => event.value)].sort()).toEqual(
      [...schemaEvents].sort()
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
    expect(eventLabel('seeding_stopped')).toBe('Seeding stopped');
    expect(eventLabel('seeding_disappeared')).toBe('Seeding disappeared');
    expect(eventLabel('other')).toBe('other');
  });

  it('gives request event hints that add context beyond the label', () => {
    const requestEvents = NOTIFICATION_EVENTS.filter((option) =>
      option.value.startsWith('request_')
    );
    expect(requestEvents).toHaveLength(4);
    for (const option of requestEvents) {
      expect(option.hint).not.toBe('');
      expect(option.hint.toLowerCase()).not.toContain(option.label.toLowerCase());
    }
  });

  it('gives a placeholder per kind', () => {
    expect(urlPlaceholder('discord')).toBe('https://discord.com/api/webhooks/…');
    expect(urlPlaceholder('webhook')).toBe('https://example.com/hooks/unseenarr');
  });

  it('starts a new draft with the default events', () => {
    expect(draftOf(null)).toEqual({
      name: '',
      kind: 'webhook',
      url: '',
      events: ['grabbed', 'imported', 'failed'],
      enabled: true,
      storedEvents: []
    });
  });

  it('limits the default events to what a kind can receive', () => {
    expect(defaultEventsForKind('webhook')).toEqual(['grabbed', 'imported', 'failed']);
    expect(defaultEventsForKind('discord')).toEqual(['grabbed', 'imported', 'failed']);
    expect(defaultEventsForKind('radarr_webhook')).toEqual(['grabbed', 'imported']);
    expect(defaultEventsForKind('sonarr_webhook')).toEqual(['grabbed', 'imported']);
  });

  it('fills a draft from an existing target without the URL and keeps unknown events', () => {
    expect(draftOf(target)).toEqual({
      name: 'Ops',
      kind: 'discord',
      url: '',
      events: ['failed', 'bogus'],
      enabled: false,
      storedEvents: ['failed', 'bogus']
    });
  });

  it('keeps every event a target has when nothing changes', () => {
    const draft = draftOf({ ...target, kind: 'discord', events: allEvents });
    expect(draft.events).toEqual(allEvents);
    expect(draft.storedEvents).toEqual(allEvents);
    expect(effectiveEvents(draft)).toEqual(allEvents);
    expect(requestBody(draft).events).toEqual(allEvents);
  });

  it('keeps stored events a kind cannot receive so they can be unchecked', () => {
    const draft = draftOf({
      ...target,
      kind: 'radarr_webhook',
      events: ['grabbed', 'failed', 'request_created']
    });
    expect(draft.events).toEqual(['grabbed', 'failed', 'request_created']);
    expect(draft.storedEvents).toEqual(['grabbed', 'failed', 'request_created']);
    expect(effectiveEvents(draft)).toEqual(['grabbed', 'failed', 'request_created']);
    expect(requestBody(draft).events).toEqual(['grabbed', 'failed', 'request_created']);
    expect(draftProblem(draft, true)).toBe(
      'Webhook (Radarr format) targets cannot receive Failed and Request created events. Uncheck Failed and Request created.'
    );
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

  it('refuses unsupported stored events for arr-format kinds and allows them elsewhere', () => {
    for (const kind of ['radarr_webhook', 'sonarr_webhook'] as const) {
      expect(isArrKind(kind)).toBe(true);
      expect(
        draftProblem(
          { ...valid(), kind, events: ['grabbed', 'failed'], storedEvents: ['failed'] },
          false
        )
      ).toBe(`${kindLabel(kind)} targets cannot receive Failed events. Uncheck Failed.`);
      expect(
        draftProblem(
          {
            ...valid(),
            kind,
            events: ['grabbed', 'request_created'],
            storedEvents: ['request_created']
          },
          false
        )
      ).toBe(
        `${kindLabel(kind)} targets cannot receive Request created events. Uncheck Request created.`
      );
      expect(
        draftProblem(
          {
            ...valid(),
            kind,
            events: ['failed', 'request_created'],
            storedEvents: ['failed', 'request_created']
          },
          false
        )
      ).toBe(
        `${kindLabel(kind)} targets cannot receive Failed and Request created events. Uncheck Failed and Request created.`
      );
      expect(
        draftProblem(
          {
            ...valid(),
            kind,
            events: ['failed', 'request_created', 'request_fulfilled'],
            storedEvents: ['failed', 'request_created', 'request_fulfilled']
          },
          false
        )
      ).toBe(
        `${kindLabel(kind)} targets cannot receive Failed, Request created and Request fulfilled events. Uncheck Failed, Request created and Request fulfilled.`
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

  it('omits session-only unsupported events without blocking the form', () => {
    const draft = {
      ...draftOf(null),
      name: ' Alerts ',
      kind: 'radarr_webhook' as const,
      url: ' https://hooks.test/x '
    };
    expect(effectiveEvents(draft)).toEqual(['grabbed', 'imported']);
    expect(draftProblem(draft, false)).toBe('');
    expect(requestBody(draft).events).toEqual(['grabbed', 'imported']);
    expect(createRequestBody(draft).events).toEqual(['grabbed', 'imported']);
    expect(
      eventOptionsForDraft(draft.kind, draft.events, draft.storedEvents).map(
        (option) => option.value
      )
    ).toEqual(['grabbed', 'imported']);
  });

  it('keeps session selections when switching to an arr kind and back', () => {
    const draft = draftOf(null);
    draft.events = [...draft.events, 'request_created'];
    draft.kind = 'sonarr_webhook';
    expect(effectiveEvents(draft)).toEqual(['grabbed', 'imported']);
    expect(
      eventOptionsForDraft(draft.kind, draft.events, draft.storedEvents).map(
        (option) => option.value
      )
    ).toEqual(['grabbed', 'imported']);
    draft.kind = 'webhook';
    expect(draft.events).toEqual(['grabbed', 'imported', 'failed', 'request_created']);
    expect(effectiveEvents(draft)).toEqual(['grabbed', 'imported', 'failed', 'request_created']);
    expect(
      eventOptionsForDraft(draft.kind, draft.events, draft.storedEvents).map(
        (option) => option.value
      )
    ).toEqual(allEvents);
  });

  it('keeps a stored request_created visible and blocking when switched to an arr kind', () => {
    const draft = draftOf({
      ...target,
      kind: 'webhook',
      events: ['grabbed', 'request_created']
    });
    draft.kind = 'radarr_webhook';
    expect(draft.storedEvents).toEqual(['grabbed', 'request_created']);
    expect(
      eventOptionsForDraft(draft.kind, draft.events, draft.storedEvents).map(
        (option) => option.value
      )
    ).toEqual(['grabbed', 'imported', 'request_created']);
    expect(effectiveEvents(draft)).toEqual(['grabbed', 'request_created']);
    expect(draftProblem(draft, true)).toBe(
      'Webhook (Radarr format) targets cannot receive Request created events. Uncheck Request created.'
    );
    expect(requestBody(draft).events).toEqual(['grabbed', 'request_created']);
  });

  it('requires at least one event that would be sent', () => {
    expect(
      draftProblem(
        {
          ...valid(),
          kind: 'radarr_webhook',
          events: ['failed'],
          storedEvents: []
        },
        true
      )
    ).toBe('Select at least one event.');
    expect(
      draftProblem(
        {
          ...valid(),
          kind: 'radarr_webhook',
          events: [],
          storedEvents: ['failed']
        },
        true
      )
    ).toBe('Select at least one event.');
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

  it('adds only stored events a kind does not offer to the draft options', () => {
    const future = 'future_event' as unknown as NotificationEvent;
    const stored: NotificationEvent[] = ['grabbed', 'failed', 'request_created', future];
    const arrOptions = eventOptionsForDraft(
      'radarr_webhook',
      ['grabbed', 'failed', 'request_created', future, 'failed'],
      stored
    );
    expect(arrOptions.map((option) => option.value)).toEqual([
      'grabbed',
      'imported',
      'failed',
      'request_created',
      'future_event'
    ]);
    expect(arrOptions.find((option) => option.value === 'failed')?.label).toBe('Failed');
    expect(arrOptions.find((option) => option.value === future)).toEqual({
      value: future,
      label: future,
      hint: 'Stored event this version does not recognize. Uncheck it to remove it.'
    });
    expect(
      eventOptionsForDraft('radarr_webhook', ['grabbed', 'failed'], []).map(
        (option) => option.value
      )
    ).toEqual(['grabbed', 'imported']);

    const webhookOptions = eventOptionsForDraft('webhook', ['grabbed', future], [future]);
    expect(webhookOptions.map((option) => option.value)).toEqual([...allEvents, 'future_event']);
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
