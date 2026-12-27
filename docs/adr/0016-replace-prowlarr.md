# 0016 Replace Prowlarr, including its definitions

Status: accepted (2026-12-27). Design issue #701. Tracking issue #700.
One decision stays proposed and open: the definition source and licence,
marked in that section below. Implementation: #702 to #748.

## Context

[01-product.md](../01-product.md) says Unseenarr replaces Prowlarr's role for
Torznab and Newznab feeds but not Prowlarr's indexer definitions. A Prowlarr
indexer becomes a feed that still goes through Prowlarr. Issue #700 changes
that goal: a user can stop Prowlarr and keep search, RSS, grabs, feeds for
companion apps and a migration path. This ADR records the decisions that
shape #702 to #748.

Prowlarr describes most trackers in Cardigann YAML files. At commit
`03c8a668f7a76e281b82156318f411568d913183` the
[Prowlarr/Indexers](https://github.com/Prowlarr/Indexers/tree/03c8a668f7a76e281b82156318f411568d913183)
repository holds 588 definitions under `definitions/v11` and one under
`definitions/v12`, with a JSON schema per version. Its README says most
definitions are synced from the
[Jackett](https://github.com/Jackett/Jackett) repository. Other trackers are
C# clients in Prowlarr, about 50 of them, and are handled by #721. Prowlarr
distributes definitions through
`https://indexers.prowlarr.com/{branch}/{version}`, including a metadata
list, single definitions and a `package.zip`, with a local `Definitions`
folder as fallback. These URLs are in
[IndexerDefinitionUpdateService.cs](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/src/NzbDrone.Core/IndexerVersions/IndexerDefinitionUpdateService.cs).

Three licence facts matter. Unseenarr is AGPL-3.0
([LICENSE](https://github.com/CodexisPhantom/unseenarr/blob/main/LICENSE)).
Prowlarr is GPL-3.0
([LICENSE](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/LICENSE)).
Jackett is GPL-2.0
([LICENSE](https://github.com/Jackett/Jackett/blob/14f03c47c2f15653972a5921804869d177ae4554/LICENSE)).
The Prowlarr/Indexers repository has no licence file, and GitHub reports no
licence for it. The definitions are data files with no stated grant, partly
authored in that repository and mostly synced from Jackett.

Prowlarr's API masks fields marked as passwords or API keys with `********`
in
[SchemaBuilder.cs](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/src/Prowlarr.Http/ClientSchema/SchemaBuilder.cs#L25).
Its backup is a zip holding `prowlarr.db`, `config.xml` and an `INFO` file
with the version, built by
[BackupService.cs](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/src/NzbDrone.Core/Backup/BackupService.cs).
The `Indexers` table stores provider settings as JSON through
[ProviderSettingConverter.cs](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/src/NzbDrone.Core/Datastore/Converters/ProviderSettingConverter.cs),
so the values the API masks are in the file. Prowlarr sends a User-Agent of
`Prowlarr/<version> (<os> <version>)`, or a simplified form, from
[UserAgentBuilder.cs](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/src/NzbDrone.Common/Http/UserAgentBuilder.cs).
Its Cardigann engine uses AngleSharp CSS selectors and Newtonsoft JSON paths.
Definitions use the non-standard `:contains` form in HTML selectors, and
[CardigannBase.cs](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/src/NzbDrone.Core/Indexers/Definitions/Cardigann/CardigannBase.cs)
adds `:has`, `:not` and `:contains` to JSON paths.

## Decision

### Scope and product boundary

Unseenarr replaces Prowlarr, including its indexer definitions. That covers
Cardigann definitions, the trackers Prowlarr implements in code (#721),
search and RSS through one indexer trait (#703), login sessions and challenges
(#716 to #720), a catalog and setup forms (#713, #714), limits, statistics and
health (#722 to #729), free-text search (#730), Torznab and Newznab feeds
(#731), the read-only Prowlarr v1 endpoints that companion tools call (#732),
app sync (#733, #734) and migration from Prowlarr (#735). Out of scope stays
out of scope: no engine code in this issue, no IRC announce channels and no
built-in torrent or Usenet client.

Music, book and other non-video categories do not add a media type to
Unseenarr. The definition engine maps every standard Newznab category, the
catalog shows all of them, Torznab and Newznab feeds serve music, book and
other search modes, and a free-text grab (#730) can send such a release to a
download client. Unseenarr's library stays movies and TV only: no metadata
provider, tables, scoring, automatic search, import, naming or request flow
for music, books or other media. Serving those categories to Lidarr, Readarr,
Mylar3, LazyLibrarian or another app is a feed feature, not library
management.

Writing to companion apps is allowed only for indexer sync (#733, #734). This
is the one exception to the non-goal about writing to Sonarr and Radarr in
[01-product.md](../01-product.md). It covers the indexer endpoints of Sonarr,
Radarr, Lidarr, Readarr, Whisparr, Mylar3 and LazyLibrarian. The sync may add,
update or remove only feeds that Unseenarr created or that the user took over
after a preview. It never changes other settings, quality profiles, library
items, files or commands. Reading an app's SQLite database, running its
plugins or custom scripts stays out of scope.

An uploaded Prowlarr backup or SQLite database may be read for migration
(#735). This is a one-way read of a user-supplied file, not a connection to a
running Prowlarr database path. It exists because Prowlarr's API masks secret
fields and does not rebuild definition indexers. The existing import source
that reads a running Prowlarr API stays available for read-only imports. The
non-goal about SQLite databases stays for Sonarr and Radarr, and for every
other app.

### Engine location and libraries

The definition engine lives in a new crate, `crates/definitions`. It depends
on `core` and on no server or database crate. `core` keeps the shared indexer
trait (#703), the release type for torrent and Usenet results, the Torznab
and Newznab clients, the shared HTTP client, the outbound URL check, pacing,
back-off and proxy selection. `api` depends on `definitions` and wires its
implementations into the factory, routes and tasks. `db` stores indexer rows,
definitions, settings and history. The crate is separate from `core` because
the parser, template engine, filters, selector layer, login flow and coded
tracker clients carry their own dependencies and a large test suite. This
follows the existing pattern for `arr-compat`, `ai` and `tools`.

The HTML selector library is `scraper` 0.29.0, which wraps Servo's
`html5ever` and `selectors` crates
([docs.rs](https://docs.rs/scraper/0.29.0/scraper/)). It provides CSS
selectors, including `:has`, `:not`, `:root` and the `nth` forms. Its selector
parser accepts standard CSS, so the jQuery `:contains(...)` form used by 344
of the 588 v11 definitions is handled in our selector wrapper by matching the
element's text content. `:root` in that wrapper means the document node. JSON
responses use `serde_json` with a small path evaluator that follows Prowlarr's
dot paths and the `:has`, `:not` and `:contains` selectors in
[CardigannBase.cs](https://github.com/Prowlarr/Prowlarr/blob/3b8f0d5dffdf150ea70ae07db0c80c9fc3bce792/src/NzbDrone.Core/Indexers/Definitions/Cardigann/CardigannBase.cs).
XML responses are parsed with `roxmltree`, already used by Torznab and
Newznab, and matched with the same selector wrapper for the CSS forms XML
definitions use. Pages that need JavaScript are out of scope (#708).
Character sets other than UTF-8, including windows-1251 and ISO-8859-2, are
decoded with `encoding_rs` before selectors run.

Regexes in filters and templates, including lookaround, run through
`fancy-regex` 0.21, already a workspace dependency, with the limits below.
The template engine is a bounded implementation of the Go template subset
listed in #706. It is not a general Go template interpreter, so every loop,
function and output size has a fixed limit.

Trackers Prowlarr implements in code (#721) get clean-room clients in
`crates/definitions` behind the same `core` trait. No Prowlarr or Jackett code
is copied into Unseenarr until a licence review records that the code can be
combined with AGPL-3.0. Shared clients for UNIT3D, Gazelle and AvistaZ-type
sites come first; each remaining tracker is its own issue.

### Definition source and licence (proposed, open)

This decision is proposed and open until the Prowlarr maintainers answer.
Unseenarr does not bundle definitions in its binary, repository or Docker
image. Bundling redistributes files whose licence is unstated, and definitions
change often enough that a bundled copy would age.

Unseenarr does not use `https://indexers.prowlarr.com`. That URL is an
internal endpoint of Prowlarr, changes with its version, has no published API
or licence terms and is served for Prowlarr's own update flow. Reading the Git
repository or a configured mirror gives a commit to pin, an auditable file
list and a source that works when Prowlarr is stopped. A mirror uses the same
layout, `definitions/v12` and `definitions/v11` plus its schema files.

The proposed source is the `Prowlarr/Indexers` Git repository. The updater
follows `master` and pins the commit it downloaded, and a user-configured
mirror is allowed. It uses the TRaSH guides pattern in
[08-integrations.md](../08-integrations.md): a conditional request to the
commit endpoint, then one codeload archive for the new commit. It reads
`definitions/v12` first and falls back to `definitions/v11` for an id with no
file in v12, matching Prowlarr's schema fallback. A user-supplied definitions
folder takes priority over downloaded files and can hold a custom definition
with the same id. If the maintainers do not permit downloading at run time,
the remote source stays off and the only sources are user-supplied files and
definitions copied from a migrated Prowlarr backup.

Until the maintainers answer, the remote source is off by default. The app
works with user-supplied definitions and definitions read from a Prowlarr
backup. No definitions ship with the app.

Draft question for the Prowlarr maintainers, not yet posted:

> The Prowlarr/Indexers repository has no LICENSE file, and its README says
> most definitions are synced from Jackett, which is GPL-2.0. Are the
> definitions in Prowlarr/Indexers licensed for reuse, and under which
> licence? May Unseenarr, which is AGPL-3.0, download the definitions from
> that repository at run time, and may it redistribute or bundle them? Does
> the answer cover definitions authored in Prowlarr/Indexers as well as
> definitions synced from Jackett?

### Limits for untrusted definitions

Definitions are untrusted input, whether downloaded, supplied by a user or
taken from a backup. The engine applies these limits before and during a
request.

The engine builds a host allowlist for each indexer when it is saved. The
allowlist holds the chosen base URL host, every host in a literal absolute
request URL in the definition, and every host named in a user-entered
setting. The setup form (#714) shows those hosts. A request, redirect or
download URL whose host is not on the list is refused with an error that
names the indexer. A tracker response cannot add a host. Redirects follow at
most 5 hops and every hop is checked against the allowlist and the outbound
URL check in [11-security.md](../11-security.md). The existing rule that
blocks link-local, unspecified, broadcast and multicast addresses applies to
every hop and to forwarded download URLs. A proxy does not bypass the
allowlist or the URL text check. FlareSolverr-compatible solvers (#720)
receive only URLs that passed these checks.

A definition file may be at most 256 KiB. The current repository has 588 v11
definitions, one v12 definition, a largest file of 65,444 bytes and about
3.6 MiB in total. An update archive may be at most 16 MiB with at most 2,000
entries, and an entry that leaves the archive directory is rejected. Stored
definitions stay within 32 MiB. Every tracker response, including search,
login, test, download resolution and the fetched `.torrent` or NZB, uses the
existing 4 MiB `MAX_RESPONSE_BYTES` cap in `core::http`. A response may have
at most 1,000 rows and a definition at most 128 fields per row. Rows beyond
the row cap are dropped and counted in the support report. A missing required
field skips that row and counts it, as #708 requires.

A template source may be at most 16 KiB and its output at most 64 KiB. One
evaluation takes at most 10,000 steps, 1,000 `range` iterations and nesting
depth 32. Values read from a tracker page or from `.Result` are data and are
never parsed as a template.

A regex pattern may be at most 4 KiB. Every compiled regex uses `fancy-regex`
`RegexBuilder` with `max_prog_size(100_000)`, `delegate_size_limit(1 MiB)`,
`delegate_dfa_size_limit(1 MiB)` and `backtrack_limit(100_000)`. One response
may run at most 10,000 regex applications and a parse has a 2 second deadline
checked between fields and rows. A limit hit stops the search or test with an
error that names the indexer, field and filter; it never returns a partial
result as success.

Requests use GET or POST only, schemes `http` and `https` only, and a URL of
at most 8 KiB. A definition cannot write files, run a shell or run JavaScript.
Secrets are scrubbed from errors, logs, audit rows and the support report like
the Torznab key is today. Cookies belong to one indexer and one host, are
encrypted at rest (#716) and are cleared when credentials or the base URL
change.

### User-Agent

Every request sends `Unseenarr/<version>`, the agent in
[08-integrations.md](../08-integrations.md), including requests for
definitions and updates. The app never sends a User-Agent that names Prowlarr
or claims to be Prowlarr.

Definitions may declare a literal `User-Agent` header or a user agent setting.
Those overrides stay supported because some trackers reject the default
agent; 7 v11 definitions contain a literal browser agent and 17 provide a
`useragent` setting. An override that contains `Prowlarr` in any case is
ignored, the app logs the refusal and sends `Unseenarr/<version>` instead. A
user can enter a different user agent in the indexer form (#714); the same
Prowlarr check applies.

### Migration from a Prowlarr backup or database

The migration in #735 accepts an uploaded Prowlarr backup zip
(`prowlarr_backup_v<version>_<date>.zip`) or a `prowlarr.db` SQLite file. It
reads `prowlarr.db` from a temporary copy with SQLite query-only mode, no
extensions and no triggers. It never opens a path on the running Prowlarr
host and writes nothing to Prowlarr.

The upload is at most 512 MiB. A zip may hold at most 16 entries and the
database may be at most 1 GiB uncompressed. A file that is not a Prowlarr
backup or database, a missing `prowlarr.db`, or a version or schema that
Unseenarr does not recognize is refused with a clear message. The version
comes from the `INFO` file of a backup or from the database version table. The
migration reads indexer rows, their JSON settings, tags, priorities, search
switches, limits, proxy assignments and application sync entries. It copies
secret values straight into Unseenarr's encrypted columns (ADR 0011), never
into a report, log line or audit row. The temporary folder is deleted after
the run, including a failed run.

The run is previewable and idempotent. A second run creates nothing new. A
Torznab or Newznab indexer that points at a Prowlarr per-indexer feed is
converted in place and keeps its id, history and download links (#735).
Existing Prowlarr import sources and their API imports keep working. Prowlarr
history and statistics are not migrated.

## Consequences

- [01-product.md](../01-product.md) now says Unseenarr replaces Prowlarr
  including its definitions, with the narrow app sync and Prowlarr backup
  exceptions. README, docs/08, docs/14 and the user guide are updated by
  #748 once the implementation exists.
- [02-architecture.md](../02-architecture.md) gains a `definitions` crate row
  when the crate is created for #703 to #705. `core` stays free of definition
  parsing.
- #712 builds the definition source switch with the remote source off until
  the licence answer. User-supplied files and migrated Prowlarr definitions
  work without it.
- #721 stays clean-room for Prowlarr and Jackett code; its licence check is
  against AGPL-3.0 with a recorded review, not a copy after the fact.
- #731 may serve music and book categories without adding a media type.
  #733 and #734 rely on the narrow app sync exception. #735 may read an
  uploaded Prowlarr backup or database under the limits above.
- #715 includes hostile definitions in the fixture harness: a host escape in
  a request, redirect or download URL, a regex that hits the backtrack limit,
  a template that hits the output or loop limit, an oversized response, a
  zip entry that escapes the directory and a definition that tries to claim
  Prowlarr in its User-Agent.
- The open licence question delays only the default remote download. It does
  not change the parser, engine, catalog, migration, feeds or app sync.
