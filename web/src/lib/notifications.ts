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

const NOTIFICATION_EVENT_DETAILS: Record<NotificationEvent, { label: string; hint: string }> = {
  grabbed: { label: 'Grabbed', hint: 'A release was sent to a download client.' },
  imported: { label: 'Imported', hint: 'A completed download was added to the library.' },
  failed: { label: 'Failed', hint: 'A download or an import failed.' },
  request_created: { label: 'Request created', hint: 'A media request was submitted.' },
  request_approved: { label: 'Request approved', hint: 'A request was approved.' },
  request_denied: { label: 'Request denied', hint: 'A request was denied.' },
  request_fulfilled: { label: 'Request fulfilled', hint: 'A request was fulfilled.' }
};

export const NOTIFICATION_EVENTS: readonly {
  value: NotificationEvent;
  label: string;
  hint: string;
}[] = (Object.keys(NOTIFICATION_EVENT_DETAILS) as NotificationEvent[]).map((value) => ({
  value,
  ...NOTIFICATION_EVENT_DETAILS[value]
}));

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

const ARR_EVENTS: readonly NotificationEvent[] = ['grabbed', 'imported'];

/** The events the form offers for a kind, in event order. */
export function eventOptionsForKind(kind: NotificationKind) {
  return isArrKind(kind)
    ? NOTIFICATION_EVENTS.filter((option) => ARR_EVENTS.includes(option.value))
    : NOTIFICATION_EVENTS;
}

/** Limits selected events to those the kind can receive. */
export function eventsForKind(
  kind: NotificationKind,
  events: readonly NotificationEvent[]
): NotificationEvent[] {
  return isArrKind(kind) ? events.filter((event) => ARR_EVENTS.includes(event)) : [...events];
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
}

/** The form values for a new target, or for the target being edited. */
export function draftOf(target: NotificationTarget | null): Draft {
  const kind = target && isNotificationKind(target.kind) ? target.kind : 'webhook';
  return {
    name: target?.name ?? '',
    kind,
    url: '',
    events: target
      ? eventsForKind(kind, target.events.filter(isNotificationEvent))
      : NOTIFICATION_EVENTS.map((event) => event.value),
    enabled: target?.enabled ?? true
  };
}

/** Why the form cannot be saved, or an empty string. */
export function draftProblem(draft: Draft, editing: boolean): string {
  const url = draft.url.trim();
  if (draft.name.trim() === '') return 'Enter a name.';
  if (!editing && url === '') return 'Enter the URL.';
  if (url !== '' && !/^https?:\/\//.test(url)) return 'The URL must start with http:// or https://.';
  if (draft.events.length === 0) return 'Select at least one event.';
  const unsupported = isArrKind(draft.kind)
    ? draft.events.filter((event) => !ARR_EVENTS.includes(event))
    : [];
  if (unsupported.length > 0) {
    const labels = unsupported.map(eventLabel).join(', ');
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
    events: draft.events,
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
