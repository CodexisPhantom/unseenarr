# 0015 AI agent and MCP server

Status: accepted (2026-12-20), amended 2026-12-26 (#663). Design issue #518.
Implementation: #519 to #529 (listed under Consequences). Built so far: #519
(tool catalog), #520 (MCP endpoint), #521 (providers), #522 (chat), #523 (tool
loop), #524 (approval flow), #525 (events), #526 (rules), #527 (MCP read tools,
resources and prompts), #528 (MCP write and destructive tools with
confirmation), #662 (configuration, profile and TRaSH guide tools) and #663
(scheduled rules, rule approvals and the Automations page). #665 adds library
tools and more rule events.

Amendment (2026-12-26, #663). A rule may use the reserved event kind
`schedule` with a 5-field UTC cron expression instead of an event. One run is
created per slot and downtime runs once, not once per missed slot. The API
adds run now for a scheduled rule and lists the caller's usable tools at
`GET /api/v1/ai/tools`. A listed tool that needs approval now waits as a
pending approval in one Assistant thread owned by the rule's creator, and the
run output is appended there. Tools outside the rule's list stay forbidden.

## Context

Owners want to ask the app things in plain language ("why did Dune not
import?") and to have it react when something happens (a release was grabbed,
an import failed). Other AI clients should reach the same abilities through the
Model Context Protocol (MCP) instead of scraping the web UI.

Both features run the same operations the REST API already offers, with the
same permissions, library scoping and audit rows. The risk is that a model, or
text a model reads, makes a call the user could not make. Release names, file
names and provider text are written by strangers.

## Decision

### One tool catalog, one execution path

- A new crate `crates/tools` holds the catalog: tool name, description, input
  types (schemars), the permission each tool needs and a risk class (`read`,
  `mutate`, `destructive`). It depends on `core` only, so it follows the crate
  rule in [02-architecture.md](../02-architecture.md). It contains no HTTP code.
- The executor lives in `api`. It calls the existing `/api/v1` router in
  process with the caller's `Caller` attached. Validation, library scoping and
  audit rows therefore stay on the one path the REST API uses. The tool
  handlers do not copy handler logic into service functions.
- A request from the network cannot supply a `Caller` extension: request
  extensions are set by the server only, and the extractor in `access.rs`
  builds the `Caller` from the session or the API key.
- A contract test ties every tool to its backing route and checks that the
  tool's permission equals the route's permission.
- A caller sees only the tools its permissions allow. A tool it lacks is not
  listed, and a call to it is refused on the server.
- Not exposed through either feature: users, roles, API keys, ownership,
  backups, proxy settings, AI providers, AI rules, library writes, root folder
  writes, and secrets, connection URLs, usernames or host paths.
- Change (2026-12-26, #662): the assistant and MCP expose tools for selected
  settings sections, quality profiles, custom formats, quality sizes,
  language profiles, tags, TRaSH guides, indexers, download clients,
  notification targets, root folders, tasks and the subtitle settings. No
  tool accepts or returns a secret, connection URL, username or host path;
  people enter those in the web interface. Settings writes, task runs,
  indexer, download client and notification writes, and every delete are
  destructive or security relevant: they wait for a person, never
  auto-approve and MCP clients must confirm them. Quality profile, custom
  format, quality size, language profile, tag and TRaSH apply and sync writes
  are mutate. This changes the earlier exclusion of settings writes.
- Change (2026-12-27, #665): the assistant and MCP expose tools for movie and
  show lookup, adding a show, searching releases for a movie, episode or
  season, starting the automatic search for a movie or show, setting season
  and episode monitoring, approving, denying and cancelling requests, listing
  and removing blocklist entries, scanning and downloading subtitles, listing
  and changing collections, and listing libraries. Removing a blocklist entry
  is destructive; the other writes are mutate. New rule events:
  `show.added`, `show.requested`, `request.approved`, `request.denied`,
  `subtitle.downloaded` and `task.failed`. Events caused by an agent action
  keep an `agent:` actor and never trigger rules.

### AI agent

- A new crate `crates/ai` holds the provider trait, the chat loop and the rule
  filter code. It depends on `core` and `tools`. `db` holds the tables and
  `api` holds the routes, as for other features.
- Providers in V1: OpenAI-compatible endpoints (OpenAI, OpenRouter, llama.cpp,
  LM Studio, vLLM) and Ollama. The clients are thin `reqwest` code, like the
  existing indexer and download clients. No agent framework: the loop must call
  our approval and audit code between steps. A native Anthropic provider can
  come later behind the same trait.
- Provider URLs pass the existing outbound request check. API keys are
  encrypted with the same scheme as other integration secrets (ADR 0011), are
  write-only in the API and never appear in logs, audit rows or transcripts.
- New permissions `ai:chat` (use the assistant) and `ai:manage` (providers,
  rules, pending approvals of other users). Both follow the usual rules: Owner
  gets them, custom roles only through an explicit grant.
- **Approval by default.** Every `mutate` and `destructive` tool call is stored
  with its exact arguments and waits for a person to approve it. A pending call
  expires after 24 hours. Approval checks the approver's live permissions
  again. A rule may auto-approve named `mutate` tools; `destructive` tools
  never auto-approve. `remove_queue_item` is destructive because
  `removeFromClient` defaults to true and deletes files from the download
  client. `run_task` is destructive because it can start recycle bin cleanup,
  prune tasks and backups.
- **Rules.** A rule is a trigger (event kind plus declarative field filters, no
  expressions), a prompt template, a provider and the tools it may use. Rules
  run as the user who created them and stop when that user is disabled or
  loses a permission. Limits per rule: debounce, cooldown, runs per hour, daily
  tokens. A run is stored, so a restart does not lose it.
- **Events.** A new `events` table records domain events: `movie.added`,
  `movie.requested` (from the request flow of ADR 0013), `release.grabbed`,
  `download.completed`, `download.failed`, `import.completed`, `import.failed`,
  `search.empty`, `show.added`, `show.requested`, `request.approved`,
  `request.denied`, `subtitle.downloaded` and `task.failed`. Code that now
  calls notifications directly calls
  `events::emit`, which stores the event, queues notifications and wakes
  matching rules. The SSE bus stays UI-only.
- **Loop prevention.** An event caused by an agent action carries an `agent:`
  actor. Such events never trigger rules. A turn runs at most 8 tool
  iterations, and an identical repeated call is refused.
- **Untrusted text.** Tool results are passed to the model as quoted data with
  a source label, truncated, with secrets removed. Model output never reaches
  SQL, paths or a shell; tool arguments are parsed into typed structs. The
  server decides permissions, never the model.
- **Chat.** Threads belong to one user. A turn runs in a worker, not in the
  request. `GET /ai/threads/{id}/stream?after={seq}` replays stored parts
  after `seq` and then follows live, so a dropped connection loses nothing.
  Chats are kept for 90 days by default (setting).
- Audit rows `ai.provider_*`, `ai.rule_*`, `ai.tool_called`,
  `ai.tool_approved`, `ai.tool_denied`, `ai.rule_run` and `ai.budget_exceeded`.
  Rows hold ids and tool names, not prompt text.

### MCP server

- The SDK is `rmcp`, pinned to an exact version (3.16.0 when written; MSRV
  1.88, the workspace pins 1.100.1). It implements the 2026-07-28 revision and
  stays compatible with 2025-11-25. We wrap it behind our own handler so the
  SDK stays replaceable.
- One endpoint, `POST /mcp`, Streamable HTTP, on the existing port. Setting
  `mcp.enabled`, on by default; every call still needs a key.
- **Bearer API key only.** `Authorization: Bearer <key>`. Cookies and
  `?apikey=` are refused on `/mcp`. The key resolves to a `Caller` through the
  existing key code, so it never holds more than its owner and its own subset.
  Origin and Host are checked.
- Tools come from the same catalog, hand-curated, not generated from the
  OpenAPI document. Read tools first, then write tools, then destructive ones.
- **Destructive tools** ask the client to confirm through elicitation. The
  confirmation is sealed to the key and the exact arguments with an HMAC, a
  single-use random nonce and a 2 minute expiry. The accepted response must
  carry `confirm: true` in its content. A client without elicitation does not
  see destructive tools. A confirm flag set by the model is never accepted.
  Legacy elicitation sessions are bound to the API key and capped at 8 per key
  and 64 in total.
- Resources (`unseenarr://movie/{id}` and similar, permission-filtered) and a
  few prompts (`request_movie`, `triage_queue`, `why_not_downloaded`).
- Audit rows `mcp.tool_called` and `mcp.tool_denied` with the key id.
- Not in V1: OAuth 2.1, a stdio bridge, server subscriptions, the tasks
  extension. A bearer key is enough for the Owner and the household; OAuth is
  needed only for hosted connectors and gets its own design when wanted.

## Out of scope

Nothing here starts work on a Seerr replacement, a media server or a GPUI app.
The non-goals in [01-product.md](../01-product.md), including media playback
and transcoding, do not change.

## Consequences

- The permission catalog grows by `ai:chat` and `ai:manage` with #521. The
  Owner gets both; no existing role changes.
- Cloud providers receive library titles, ids and states the user's tools
  return. The provider settings page says so. Paths and error text from the
  host are removed from tool results by default.
- A key holder can reach MCP at once, with only what the key may do.
- Implementation, in this order, each a separate issue:
  #519 tool catalog crate and executor with three read tools,
  #520 `/mcp` with bearer keys,
  #521 AI providers, permissions, migration,
  #522 chat threads, streaming and page,
  #523 AI tool loop with read tools,
  #524 approval flow for mutating calls,
  #527 MCP read tools, resources and prompts,
  #528 MCP write and destructive tools,
  #525 persisted events,
  #526 AI rules,
  #529 budgets, injection tests and docs.
