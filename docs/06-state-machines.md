# 06 State machines

Status: reviewed (2026-11-16).

## Wanted item

A wanted item is one movie profile of a monitored movie that has no file, or
whose file is below the profile cutoff. A movie with two profiles has two
wanted items with independent states. The state is derived from the movie
profile, its file and its active download; only the download state is stored.

```mermaid
stateDiagram-v2
  [*] --> Missing: monitored, no file
  Missing --> Searching: scheduler or "search now"
  Searching --> Missing: no acceptable release
  Searching --> Grabbed: release sent to client
  Grabbed --> Downloading: client reports progress
  Downloading --> Importing: client reports complete
  Importing --> Available: file in library
  Downloading --> Failed: client error or stalled
  Importing --> Grabbed: import error, manual retry, not blocklisted
  Failed --> Missing: release blocklisted, retry allowed
  Available --> Searching: below cutoff and upgrades allowed
  Available --> [*]: cutoff met
```

Rules:
- A movie is not searched before its minimum availability is reached.
- One active download per movie profile.
- After `Failed`, the release goes on the blocklist and the next search skips it.
- The wanted check is per movie profile and shared by the scheduler, the
  per-movie "search now", the poller's re-search after a failure and the
  RSS sync: a profile is searched when it has no file, or when its file is
  below the cutoff and upgrades are allowed. A grab rechecks this and the
  blocklist at grab time (docs/05-api.md, "Release search and grab").

## Download

Stored in `downloads.state`.

```mermaid
stateDiagram-v2
  [*] --> Queued: grab accepted by client
  Queued --> Downloading
  Downloading --> Paused: paused in client
  Paused --> Downloading
  Downloading --> Completed: client reports complete
  Completed --> Importing
  Importing --> Imported: hardlink, copy or move done
  Importing --> ImportFailed: path missing, no match, disk full
  ImportFailed --> Importing: manual retry or match to another movie
  Downloading --> Failed: error, or stalled past the limit
  Queued --> Failed: client rejected or lost the item
  Failed --> [*]: blocklisted
  Imported --> [*]
  Queued --> Removed: removed by user
  Downloading --> Removed: removed by user
  Paused --> Removed: removed by user
  Completed --> Removed: removed by user
  Importing --> Removed: removed by user
  ImportFailed --> Removed: removed by user
  Removed --> [*]
```

A SABnzbd job in a post-processing status (`Repairing`, `Extracting`, `Verifying`, `Unpacking`, `Moving`, and the same phase under the names `QuickCheck`, `Running` and `Postprocessing`) is still `Downloading`, not a lost item and not completed. SABnzbd leaves the percentage at 100 during these phases, so the stall clock does not run while the client reports one of them. A job that reaches the SABnzbd history as `Completed` completes the download, and a job recorded as `Failed` fails it with the SABnzbd failure message.

A qBittorrent torrent in `moving`, `checkingUP`, `checkingDL` or `checkingResumeData` is still `Downloading`, not completed and not a lost item. Its byte progress does not move and a move can take longer than the stall limit, so the stall clock does not run while the client reports one of these states. A torrent completes when qBittorrent reports `uploading`, `stalledUP`, `pausedUP`, `stoppedUP`, `queuedUP` or `forcedUP`.

The stored `content_path` follows the path the client reports on every poll of an active download, so a move out of qBittorrent's incomplete folder updates it before the import. A `Completed` row without a path asks the client again on each poll, and a manual retry asks the client for the current path before it imports.

Torrents import by hardlink, or by copy across filesystems, so they keep seeding. Usenet (SABnzbd) imports by move: the client's copy is removed once the library file is in place.

A failed Usenet item is blocklisted and the movie is searched again, so the next best release is grabbed without a manual retry.

## Retries

| Failure | Behaviour | Blocklisted |
|---|---|---|
| Download client unreachable | Keep state, retry on next poll; mark the client unhealthy after 3 consecutive unreachable polls, cleared by a reachable poll | No |
| Item missing from client (lost) | `Failed` after 2 consecutive polls (1 at startup reconcile); a `Paused` item steps through `Downloading` first | Yes |
| Client error (torrent `error`/`missingFiles`, SABnzbd job `Failed`) | `Failed` | Yes |
| Stalled (no progress) | `Failed` after `downloads.stalled_timeout_minutes` without progress, default 360 (6 hours); 0 turns it off. Time while paused, while the client is unreachable, while SABnzbd reports post-processing, or while qBittorrent moves or checks a torrent does not count. | Yes |
| Import error (path missing, no match, disk full) | `ImportFailed`, no automatic retry, manual retry or manual match to another movie or to a show and its episodes in the queue | No |
| Manual remove from the queue | `Removed` from any non-final state; refused with 409 `import_in_progress` while an import runs | Only when the remove request asks for it |
| Indexer error during search | Skip that indexer, back off, do not fail the item | No |
| Grab source attempt fails (fetch, or client refuses the release) | Try the next accepted source of the group; automatic searches then try the next accepted release, up to five attempts | No |

## Grab attempts

A grab tries the requested source first, then the other accepted sources of
the same grouped release in order. Automatic searches then try the next
accepted release in ranked order. A manual grab never switches to another
release.

- A grab makes at most five source attempts.
- A failed release file fetch or a client refusal of the release moves to the
  next attempt.
- An unclear client answer, or any failure after the client accepted the
  release, stops the grab so two downloads cannot start.
- Each source attempt writes one row in the indexer history once its release
  file fetch or client add starts.

## Blocklist

Which failures blocklist a release is the table above, and nothing else:
`Failed` (stalled, client error, lost) blocklists, `ImportFailed` does not,
and a manual remove blocklists only when requested. On a failed download the
release is removed from the download client when it is still there unless a
row for that client item has a seeding obligation (open or unreadable), the
movie or show is searched again, and scoring rejects the release with reason
`blocklisted` until the entry is deleted. The client item stays in the client
when another row still owns it: an active row from a later grab, or an
imported row for the same client item instance. An imported row is history
and does not keep the item when the failed download's grab added it after the
category listing proved it absent (`downloads.client_item_added`), because
the imported row refers to an earlier torrent instance. A manual remove with
`blocklist=true` adds the entry without starting a search and leaves the
client copy alone when `removeFromClient=false`. The same rejection applies
to a TV release against its show's blocklist, including the grab-time recheck
of a cached search result.

The blocklist key is (the row's target, normalized `release_title`):
`movie_id` for a movie row, `show_id` for a show row. A blocked TV release
is skipped for that show, whatever episodes it covers. Normalization
lower-cases the title, replaces every run of non-alphanumeric characters with
one space, and drops leading and trailing separators, so
`The.Matrix.1999.1080p.BluRay.x264-ALPHA`, `the matrix 1999 1080p bluray x264
alpha` and `THE_MATRIX_1999_1080p_BluRay_x264-ALPHA` are one entry, stored in
`blocklist.release_title_normalized` (docs/04-database.md). The original
title is kept in `release_title` for display. Different words are a different
key: matching by info-hash or guid across indexers is out of scope (#71), so
the same torrent retitled with different tokens can still be grabbed again.

## Queue removal

`DELETE /api/v1/queue/{id}` removes any non-final download through the state
machine to `Removed`. It takes the same import claim as the importer, so a
removal while an import runs answers 409 `import_in_progress` and changes
nothing. `removeFromClient` defaults to true and deletes the item and its
files from the client before the row becomes `Removed`, unless an imported
download owns the same client item instance. An older imported row does not
keep an item that a later grab added after the category listing proved it
absent (`downloads.client_item_added`). When the item stays, the client item
remains in the client under the per-client lock shared with grabs, and the
`queue.removed` audit event records `removeFromClient=false` with
`clientItemKept=true`. A client failure answers 502 and leaves the row
unchanged. `blocklist` defaults to false and adds the release to the movie or
show blocklist independently of `removeFromClient`. A manual removal does not
start a search.

## Restart

On startup, before the scheduler runs:

1. Load downloads whose state is not final (`Imported`, `Failed`, `Removed`).
2. Ask each client for those items by `client_download_id`.
3. Reconcile: update state from the client through the one-step rule; items
   missing from the client start toward `Failed` (a `Paused` item moves to
   `Downloading` on the reconcile poll and to `Failed` on the next poll).
4. `Importing` at crash time: run the import again. Import is idempotent: a
   hardlink that already exists with the same inode counts as success. For
   a Usenet (move) import the source file is gone after the move, so a
   file this download already recorded for its profile at the target path
   counts as placed instead. The planned targets stored on the download row
   before the move let the retry finish a record whose row write did not
   run. A target that belongs to another profile, or to other episodes,
   still fails the import.

Poll tracking is stored on the rows: `downloads.tracked_progress`,
`downloads.last_progress_at` (null until the first poll of a new row) and
`downloads.missing_polls` keep the stall clock and missing-poll count, and
`download_clients.unreachable_polls` keeps the consecutive unreachable poll
count. Nothing is held only in memory. A search that was in progress is
simply lost; the item is `Missing` again and the next run picks it up.

## Removal from the download client

Each download client has the option "remove completed downloads", default
off, as in Radarr.

- Off: Unseenarr never removes a torrent. Seeding rules stay with the client.
- On: after the import succeeded, the client reports that seeding is finished
  (its ratio or time limit is reached and the torrent is stopped) and every
  stored seeding obligation of the rows for that client item is met,
  Unseenarr removes the torrent and its data from the client. A non-null
  obligation that cannot be decoded is treated as open, so that torrent is
  kept. The library
  file is a hardlink or a copy and is not affected. The download poller runs
  this check on every poll, including the startup reconcile, so an imported
  torrent is removed on a later poll once its seeding limit is reached;
  nothing runs at the moment of import itself. When a grab holds the client
  lock for its listing and add, the sweep skips that client instead of
  waiting and retries on the next poll. SABnzbd clients have no seeding, so
  the option is always stored off for them. If the seeding rows cannot be
  loaded, the sweep deletes nothing for that poll. Under the client lock it
  marks every row loaded for the finished items met before the delete, and
  skips the delete when that write fails.
- A torrent grab stores its seeding obligation on the download row. The
  tracker's `minimumratio` and `minimumseedtime` come from the Torznab feed,
  else from the literal text of the indexer's linked definition. The
  indexer's `seed_ratio`, `seed_time_minutes` (or
  `season_pack_seed_time_minutes` for a season pack) and `seed_rule` override
  them. `seed_rule` is `both` by default: when the obligation has a ratio and
  a time, both are required. `seed_rule` `either` makes meeting one enough.
  The seed time is the client-reported `seeding_time` and counts only while
  the client reports the torrent complete in a seeding state or a completed
  paused, stopped or queued state (`uploading`, `stalledUP`, `forcedUP`,
  `queuedUP`, `pausedUP`, `stoppedUP`).
- Upgrading or deleting a library file never removes a torrent. Finished
  download rows keep the torrent in the client, and the library delete and
  upgrade paths do not call the download client.
- The seeding page lists imported torrents with a stored obligation and
  their live client values. A paused or stopped torrent with an open
  obligation, or one missing from a reachable client, is at risk; an
  unreachable client is unknown. The download poller checks these torrents on
  every poll and sends one `seeding_stopped` or `seeding_disappeared`
  notification per event, not on every poll. Seeding again or meeting the
  obligation clears the stored alert; an unreachable client changes no alert
  and sends none. An alert is stored on every row of a shared client item.
  When the status is `met`, the remaining ratio and seed time are reported as
  zero.
- When a sweep sees every obligation of a torrent met, it stores that fact on
  the rows before `remove_completed` can delete the torrent. The page keeps
  showing it as met while the client still lists it; once it is gone, it
  leaves the page and never raises a disappeared alert. A torrent Unseenarr
  removes itself (the completed sweep, a confirmed queue removal or a failed
  insert rollback) is closed the same way and raises no alert. If storing met
  fails, the sweep logs it and skips that torrent's removal, so a missing
  write cannot become a false alarm on a later poll. A later grab of the same
  hash inserts a new row with no met or seen flag, so a stricter obligation
  counts as open again. A disappeared alert needs a sweep that saw the
  torrent in the client before; rows imported before this feature whose
  torrent is already gone therefore send no burst of notifications on the
  first poll after the upgrade.
- A manual removal from the queue of a download with an open seeding
  obligation needs `confirm=true`. A stored obligation that cannot be decoded
  counts as open. Without confirmation the request answers 409
  `seeding_obligation`, names the obligation in the detail and changes
  nothing. The confirmed removal records the obligation and `confirmed` in
  the `queue.removed` audit event. When it removes the item from the client,
  it closes the seeding rows first and restores their previous values if the
  client delete fails, so a poll or failure cannot raise an alert.
- A failed download is removed from the client when it is blocklisted,
  whatever the option says, unless a row for that client item carries a
  seeding obligation (open or unreadable). Then the cleanup logs a warning and
  leaves the item in the client. The cleanup waits for the client lock because
  a skipped cleanup would not run again on a later poll.
- Deleting a movie or show with an active download is refused with 409
  `active_downloads`
  ([05-api.md](05-api.md#deleting-movies-and-shows)). Finished download rows
  do not block the delete. Their torrent stays in the client when the title
  is deleted, so seeding rules stay with the client.

## Cross-seed

Stored in `cross_seeds.state`. A cross-seed is a completed torrent of this
Unseenarr installation matched to the same files on another enabled indexer
that has `enable_cross_seed` on and is not the source indexer.

```mermaid
stateDiagram-v2
  [*] --> adding: files matched, torrent added stopped
  adding --> seeding: recheck 100%, started
  adding --> incomplete: recheck below 100%, stays stopped
  adding --> rejected: release or files refused
  adding --> failed: client or add failed
  [*] --> rejected: file fetched and rejected
  seeding --> [*]
  incomplete --> [*]
  rejected --> [*]
  failed --> [*]
```

Rules:

- The feature is off by default and turned on per target indexer. The global
  `cross_seed.enabled` switch defaults to true but starts no work until an
  indexer is a target. Turning it off or clearing the target indexers leaves
  existing rows and client torrents alone. The source indexer is never a
  target. `indexers.cross_seed_enabled_at` records when the switch was last
  turned on. The tag and cross-seed search categories are configured in
  `cross_seed.tag` and `cross_seed.categories`; empty categories fall back to
  each target indexer's categories.
- A completion search runs after a download poll reports a completed torrent,
  for source downloads whose `completed_at` is at or after the target
  indexer's `cross_seed_enabled_at`. Older torrents are left to the slow
  scheduled scan and RSS matching; turning the switch on does not search the
  whole history at once.
- RSS results also match older completed downloads, and the slow scheduled
  task `cross_seed.scan` visits up to five existing source torrents every six
  hours by default (`tasks.cross_seed_scan_interval_hours`). Starting it by
  hand uses `POST /api/v1/tasks/cross_seed.scan/run` with `system:tasks`.
  `POST /api/v1/cross-seeds/scan` scans one source download or every source
  download now and also needs `system:tasks`. A disabled feature or paused
  automation scans nothing.
- The download poll and RSS sync only queue work for one background worker,
  which stops with shutdown. They return without waiting for a search, file
  fetch or recheck.
- A target release is fetched once per source, target indexer and GUID,
  compared by size and relative path, and remembered in `cross_seeds`. A
  target torrent that is already in any category of the client is rejected as
  already in the client. The release size must be within two percent of the
  source size before the file is fetched; the file match and the recheck still
  decide. Only `exact` and `renamed` matches continue. A `renamed` match is hardlinked into
  `.cross-seed/<info hash>` before the add. For a folder source that folder
  sits beside the source folder; for a single-file source it sits in the
  holder folder of the source file. A renamed target whose remote folder is
  outside the client's mapped `remote_path` is rejected. The folder is
  removed when the add fails for good, when the client cannot be used, or
  when recovery deletes a row whose torrent is missing. Cleanup removes only
  regular links that this code created, never follows a symbolic link and
  removes folders only when they are empty and refuses paths outside
  `.cross-seed/<40-char hash>`. Before cleanup it lists every category of the
  client; it keeps the folder and the row when the torrent is listed in
  another category, marking the row `failed`, and keeps the folder when the
  listing fails.
- The matched torrent is added stopped on top of the existing files. The
  client lock covers only the stopped upload and the category listing. The
  client then rechecks the torrent without that lock, and only a complete
  torrent (100%, `pausedUP` or `stoppedUP`) is started. Every other state
  stays stopped. When the client is already checking the files, that check
  is waited for without sending another recheck. Reading resume data does not
  count as a check: a recheck is sent in every state except `checkingUP` and
  `checkingDL`, and only `checkingUP`, `checkingDL` or a complete torrent
  count as the recheck having started, with the grace period still covering
  a check too fast to see.
- A restart or a temporary client failure between the stopped add and the
  recheck leaves the row `adding`. An unavailable client or a recheck timeout
  keeps it `adding`, so a later run settles it. Recovery rechecks the torrent
  in the client once and starts it only when complete, including when its
  target indexer is disabled or has cross-seeding off, and still applies the
  target indexer's share limits. A missing torrent
  deletes the row so a later scan or RSS run can try the release again; a
  final refusal marks the row `failed`; a refused release or an upload
  qBittorrent answered `Fails.` to is `rejected`.
- A cross-seed never writes a `downloads` row, creates an import, moves or
  changes a library file. It is not a queue item.
- Removing a torrent on any path never deletes files another torrent in the
  client still uses, including a torrent in another category. The check
  compares the content path with every torrent of the client, and a failed
  full listing deletes no files. A delete that shares a path removes only the
  torrent entry and keeps the files. The delete calls still act only on
  torrents of Unseenarr's category.
- Completion searches and the scheduled scan reserve query and release fetch
  grab slots against the target indexer's limits. Backed-off or limited
  indexers are skipped without a request and without a failure; RSS skips a
  backed-off target indexer too, and a successful torrent download clears its
  back-off. The completion search excludes the source's own indexer and
  records `searched_at` only when at least one query ran. RSS feeds are
  queued only for indexers that are cross-seed targets, keeping at most the
  four newest waiting feeds of each indexer. A target release that is not fetched
  because of a grab limit is not remembered, so a later run can check it.
- The target release's seeding obligation is stored on the cross-seed row and
  the target indexer's share limits are sent to qBittorrent. The obligation
  uses the same feed, definition and indexer rules as a normal grab. The
  target appears on the seeding page with its own release title, indexer and
  hash once its state is `seeding`, and its alert state is recorded on the
  cross-seed row.

## TV (M7)

The wanted item of a show is one episode with one show profile (a wanted
episode, see [03-domain-model.md](03-domain-model.md#tv-m7)). It has the
states and transitions of the wanted item above. Its state is derived from the
episode's managed file for that profile and from the active download that
lists the episode in `download_episodes`. The download state machine below is
unchanged. The differences are these.

Rules:
- An episode is not searched before it has aired. This replaces minimum
  availability. An episode without an air date is not wanted.
- A wanted episode has at most one active download per show profile. A release
  is not grabbed when one of the episodes it covers is already in an active
  download of the same profile. A season pack is therefore refused while one of
  its episodes is downloading on its own, and a single episode is refused while
  a pack that covers it is downloading. A manual grab is refused the same way
  (409, naming the download); the user removes the download first.
- Unmonitoring an episode or a show does not cancel an active download. Its
  files are imported.
- A season pack or multi-episode release is one download. Its episodes move
  together to `Grabbed`, `Downloading` and `Importing`, and one by one to
  `Available`.

### Season pack

```mermaid
stateDiagram-v2
  [*] --> Grabbed: pack grabbed, every covered episode
  Grabbed --> Downloading: client reports progress
  Downloading --> Importing: client reports complete
  Importing --> Available: file of this episode imported
  Importing --> Missing: no file for this episode in the pack
  Downloading --> Failed: client error or stalled
  Importing --> Failed: import error
  Failed --> Missing: pack blocklisted, retry allowed
```

- The pack is one row in `downloads` with one row per covered episode in
  `download_episodes`. Its state is the download state above.
- A file of the pack imports only for an episode in `download_episodes`.
  Other video files in the pack are skipped and listed in the history.
- The download is `Imported` when no file failed to import and at least one
  episode got its file. A file that cannot be imported (target folder missing,
  disk full, name collision) makes the download `ImportFailed`. The manual
  retry imports only the files that are not in the library yet. A pack from
  which no file matches an episode is `ImportFailed`, with the reason
  "no match".
- An episode of an `Imported` pack that got no file (the pack lacked it, or
  only a sample was there) is `Missing` again. The next search may grab it on
  its own. The pack is not blocklisted for that.
- A `Failed` pack is blocklisted for the show. The next search for its season
  skips that release, tries other packs, then goes episode by episode.

### Restart

The restart steps above apply to every download. For a pack, an `Importing`
download is imported again file by file. A file that is already in the library
at the target path, with the same inode, counts as imported, so the rerun
creates no duplicate row in `episode_files`. The targets come from
`download_episodes`, not from a new decision. For a SABnzbd pack every file
was moved out of the pack folder, so a rerun finds only the files it skipped,
or none at all. A file this download already recorded for every covered
episode, still at its target path, then counts as imported for the whole
pack and the rerun completes the download without recording a second file.

### Removal from the download client

For a pack, "after import" means after every file has been imported or
skipped. The client removes nothing earlier.

### TV decisions (2026-11-25)

- A pack download is one row, with its episodes in a join table. Each episode
  reaches `Available` on its own.
- A release that overlaps an active download of the same profile is not
  grabbed, by the scheduler or by hand.
- Partial import is not a failure: skipped files and episodes the pack
  lacked go back to the normal flow.

## Request (M11, ADR 0013)

Decided in the request design (#139, ADR 0013) and implemented in #395 to #398.
The state is stored in
`media_requests.state`. Approving and fulfilling are one operation from the
caller's side; `approved` is the recorded step between the decision and the
add attempt, audited as such, and is not a resting state.

```mermaid
stateDiagram-v2
  [*] --> Pending: requester creates the request
  Pending --> Approved: approver approves
  Approved --> Fulfilled: add succeeded, or title already in the library
  Approved --> Failed: add refused (root folder, approver permission)
  Failed --> Approved: approver retries fulfilment
  Pending --> Denied: approver denies
  Pending --> Cancelled: requester cancels
  Pending --> Expired: expiry task, past expires_at
  Denied --> [*]
  Cancelled --> [*]
  Expired --> [*]
  Fulfilled --> [*]
```

Rules:

- Only `pending` can be denied, cancelled or expired. Only the requester
  cancels their own request. Only an approver (never the requester, except
  the Owner) approves or denies, and only with `requests:approve` in the
  request's library.
- `failed` keeps the reason in `failure_reason`. Retrying runs the same
  fulfilment checks again; no transition rewrites the snapshot (root folder,
  profile, ids), though deleting the folder or profile itself nulls its
  foreign key (docs/04-database.md), which fulfilment then reports.
- A request does not touch the wanted-item state until it is fulfilled. The
  add at fulfilment creates the movie or show profile exactly as a direct
  add would, so the wanted item starts from there.
- Expiry reads the stored `expires_at` only. Setting changes do not move it,
  and `approved` or `failed` requests never expire.

## Import list sync (post-V1 design)

Decided in the import list design (#462, ADR 0014). A sync run stores no
state of its own: the list row keeps `last_sync_at` and `last_error`, and
`import_list_items` holds the last successful run's snapshot. The run is
one pipeline:

```mermaid
stateDiagram-v2
  [*] --> Fetching: scheduled task, or manual sync
  Fetching --> Resolving: the whole remote list read
  Fetching --> Failed: any page fails, or no Trakt client id
  Resolving --> Applying: every movie and show resolved or marked unresolved
  Resolving --> Failed: provider failure other than not found
  Applying --> Done: adds applied, snapshot replaced, last_error cleared
  Applying --> Failed: unexpected database error (added items stay)
  Done --> [*]
  Failed --> [*]
```

Rules:

- Fetching reads every page before resolving; resolving finishes before
  the first add. A `season`, `episode` or other unsupported item is skipped
  as `unsupported_type` without a provider lookup. A failed run adds nothing
  (unless the failure is in Applying, where adds already made stay and the
  next run finds them `present`), keeps the previous snapshot and
  `last_sync_at`, and records `last_error`. The Trakt client id is checked
  before fetching.
- Applying is add-only. An item already in the library is `present` and
  untouched; an item that left the remote list is named in the report and
  untouched. Skips (`excluded`, `no_defaults`, `unsupported_type`,
  `deferred`, `folder_taken`, `unresolved`) never fail the run and never
  block later items.
- `Done` replaces `import_list_items` wholesale in the same step, sets
  `last_sync_at` and clears `last_error`. The scheduled task runs each
  enabled list in turn; one list's `Failed` does not stop the others.

## Decisions (2026-11-15)

- Removal after import is a per-client option, default off.
- Stalled limit default: 6 hours. Long enough for slow swarms and for
  metadata fetches on rare torrents, short enough that a dead torrent is
  replaced the same day.
