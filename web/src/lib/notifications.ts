import type { components } from './api/schema.js';

export type NotificationTarget = components['schemas']['NotificationTarget'];
export type NotificationKind = 'webhook' | 'discord' | 'radarr_webhook' | 'sonarr_webhook';
export type NotificationEvent = components['schemas']['NotificationEvent'];

export const NOTIFICATION_KINDS: readonly { value: NotificationKind; label: string }[] = [
  { value: 'webhook', label: 'Webhook' },
  { value: 'discord', label: 'Discord' },
  { value: 'radarr_webhook', label: 'Webhook (Radarr format)' },
  { value: 'sonarr_webhook', label: 'Webhook (Sonarr format)' }
];

export interface NotificationEventOption {
  value: NotificationEvent;
  label: string;
  hint: string;
}

const NOTIFICATION_EVENT_DETAILS: Record<NotificationEvent, { label: string; hint: string }> = {
  grabbed: { label: 'Grabbed', hint: 'A release was sent to a download client.' },
  imported: { label: 'Imported', hint: 'A completed download was added to the library.' },
  failed: { label: 'Failed', hint: 'A download or an import failed.' },
  request_created: { label: 'Request created', hint: 'A user asked for a movie or show.' },
  request_approved: {
    label: 'Request approved',
    hint: 'An approver accepted the request for fulfilment.'
  },
  request_denied: { label: 'Request denied', hint: 'An approver rejected the request.' },
  request_fulfilled: {
    label: 'Request fulfilled',
    hint: 'The requested movie or show is now in the library.'
  },
  seeding_stopped: {
    label: 'Seeding stopped',
    hint: 'A torrent with an open seeding obligation stopped seeding.'
  },
  seeding_disappeared: {
    label: 'Seeding disappeared',
    hint: 'A torrent with an open seeding obligation left the download client.'
  }
};

export const NOTIFICATION_EVENTS: readonly NotificationEventOption[] = (
  Object.keys(NOTIFICATION_EVENT_DETAILS) as NotificationEvent[]
).map((value) => ({
  value,
  ...NOTIFICATION_EVENT_DETAILS[value]
}));

/** Whether an arr-format payload has a shape for the event. */
const ARR_EVENTS: Record<NotificationEvent, boolean> = {
  grabbed: true,
  imported: true,
  failed: false,
  request_created: false,
  request_approved: false,
  request_denied: false,
  request_fulfilled: false,
  seeding_stopped: false,
  seeding_disappeared: false
};

function isArrEvent(event: NotificationEvent): boolean {
  return ARR_EVENTS[event] === true;
}

export function isNotificationKind(value: string): value is NotificationKind {
  return (
    value === 'webhook' ||
    value === 'discord' ||
    value === 'radarr_webhook' ||
    value === 'sonarr_webhook'
  );
}

export function isNotificationEvent(value: string): value is NotificationEvent {
  return NOTIFICATION_EVENTS.some((event) => event.value === value);
}

/** Whether the kind uses the Radarr/Sonarr webhook payload shapes. */
export function isArrKind(kind: NotificationKind): boolean {
  return kind === 'radarr_webhook' || kind === 'sonarr_webhook';
}

/** The events the form offers for a kind, in event order. */
export function eventOptionsForKind(kind: NotificationKind): readonly NotificationEventOption[] {
  return isArrKind(kind)
    ? NOTIFICATION_EVENTS.filter((option) => isArrEvent(option.value))
    : NOTIFICATION_EVENTS;
}

/**
 * The checkboxes for a draft: the kind's events plus any stored event the
 * kind does not offer, so an existing row can be seen and unchecked. Session
 * selections the kind cannot receive stay hidden until the kind can use them.
 */
export function eventOptionsForDraft(
  kind: NotificationKind,
  events: readonly NotificationEvent[],
  storedEvents: readonly NotificationEvent[] = []
): readonly NotificationEventOption[] {
  const offered = eventOptionsForKind(kind);
  const extras: NotificationEventOption[] = [];
  for (const event of events) {
    if (offered.some((option) => option.value === event)) continue;
    if (!storedEvents.includes(event)) continue;
    if (extras.some((option) => option.value === event)) continue;
    const known = NOTIFICATION_EVENTS.find((option) => option.value === event);
    extras.push(
      known ?? {
        value: event,
        label: event,
        hint: 'Stored event this version does not recognize. Uncheck it to remove it.'
      }
    );
  }
  return [...offered, ...extras];
}

function kindAcceptsEvent(kind: NotificationKind, event: NotificationEvent): boolean {
  return !isArrKind(kind) || isArrEvent(event);
}

/** The selected events that would be sent for the draft's current kind. */
export function effectiveEvents(draft: Draft): NotificationEvent[] {
  const stored = draft.storedEvents ?? [];
  return draft.events.filter(
    (event) => kindAcceptsEvent(draft.kind, event) || stored.includes(event)
  );
}

export function kindLabel(kind: string): string {
  return NOTIFICATION_KINDS.find((option) => option.value === kind)?.label ?? kind;
}

export function eventLabel(event: string): string {
  return NOTIFICATION_EVENTS.find((option) => option.value === event)?.label ?? event;
}

export function urlPlaceholder(kind: NotificationKind): string {
  return kind === 'discord'
    ? 'https://discord.com/api/webhooks/…'
    : 'https://example.com/hooks/unseenarr';
}

/** The test button for one target row. */
export interface TestButton {
  disabled: boolean;
  label: string;
}

/**
 * The test button state for one target, given the target ids whose test request
 * is in flight. Only those rows are disabled and relabelled.
 */
export function testButton(pendingIds: ReadonlySet<number>, targetId: number): TestButton {
  return pendingIds.has(targetId)
    ? { disabled: true, label: 'Sending…' }
    : { disabled: false, label: 'Send test' };
}

/**
 * The confirmation after the test endpoint queues a delivery. It only queues
 * it: the remote service has not necessarily received anything yet.
 */
export function testQueuedMessage(name: string): string {
  return `Test queued for ${name}`;
}

export interface Draft {
  name: string;
  kind: NotificationKind;
  /** Empty keeps the stored URL when editing. */
  url: string;
  events: NotificationEvent[];
  enabled: boolean;
  /** Events stored on the target when editing; empty for a new target. */
  storedEvents?: NotificationEvent[];
}

const DEFAULT_EVENTS: readonly NotificationEvent[] = ['grabbed', 'imported', 'failed'];

/** The events selected for a new target of a kind. */
export function defaultEventsForKind(kind: NotificationKind): NotificationEvent[] {
  return DEFAULT_EVENTS.filter((event) => !isArrKind(kind) || isArrEvent(event));
}

/** The form values for a new target, or for the target being edited. */
export function draftOf(target: NotificationTarget | null): Draft {
  const kind = target && isNotificationKind(target.kind) ? target.kind : 'webhook';
  return {
    name: target?.name ?? '',
    kind,
    url: '',
    events: target ? [...target.events] : defaultEventsForKind(kind),
    enabled: target?.enabled ?? true,
    storedEvents: target ? [...target.events] : []
  };
}

function joinLabels(labels: readonly string[]): string {
  if (labels.length <= 2) return labels.join(' and ');
  return `${labels.slice(0, -1).join(', ')} and ${labels[labels.length - 1]}`;
}

/** Why the form cannot be saved, or an empty string. */
export function draftProblem(draft: Draft, editing: boolean): string {
  const url = draft.url.trim();
  if (draft.name.trim() === '') return 'Enter a name.';
  if (!editing && url === '') return 'Enter the URL.';
  if (url !== '' && !/^https?:\/\//.test(url)) return 'The URL must start with http:// or https://.';
  const events = effectiveEvents(draft);
  if (events.length === 0) return 'Select at least one event.';
  const unsupported = isArrKind(draft.kind)
    ? events.filter((event) => !isArrEvent(event))
    : [];
  if (unsupported.length > 0) {
    const labels = joinLabels(unsupported.map(eventLabel));
    return `${kindLabel(draft.kind)} targets cannot receive ${labels} events. Uncheck ${labels}.`;
  }
  return '';
}

/**
 * The request body for an update. The URL is left out when it is empty,
 * which keeps the stored URL on an edit. Call `draftProblem` first.
 */
export function requestBody(draft: Draft) {
  const url = draft.url.trim();
  return {
    name: draft.name.trim(),
    url: url ? url : undefined,
    events: effectiveEvents(draft),
    enabled: draft.enabled
  };
}

/** The request body for creating a target, including kind and URL. */
export function createRequestBody(draft: Draft) {
  return {
    ...requestBody(draft),
    kind: draft.kind,
    url: draft.url.trim()
  };
}
