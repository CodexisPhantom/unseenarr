# 09 File handling

Status: reviewed (2026-11-16). Movies, with the TV rules in their own section
below (M7).

## Folder layout

```
/data
  /torrents/<category>/...     written by qBittorrent
  /media/movies/<Movie Folder>/<Movie File>.<ext>
```

Downloads and library must be on the same filesystem and visible to Unseenarr
under one mount (for example `/data`). Otherwise hardlinks are impossible and
Unseenarr copies instead. Unseenarr warns at startup and in settings when a root
folder and a download path are on different filesystems.

When Unseenarr and qBittorrent see the same folder under different paths, a
remote path mapping per download client translates them, as in Radarr. A
backslash is a separator only in Windows paths and mappings with a drive
letter or UNC prefix. Those mappings match across `/` and `\` and write the
mapped path with the separator style of the local path. A remote `/` root
maps POSIX absolute paths and leaves UNC paths unchanged. Windows drive and
UNC prefixes compare without case. POSIX paths stay case-sensitive and a
backslash in a POSIX path is a literal character.

## Root folders

`GET/POST /api/v1/root-folders`, `DELETE /api/v1/root-folders/{id}`. Reading
needs `settings:read`; adding, deleting and the folder browser
(`GET /api/v1/filesystem`) need `settings:manage`.

A new root folder must be an absolute path that exists, is a directory,
and is writable (Unseenarr creates and removes a probe file). It must not be
the same as, lie inside, or contain another root folder; the comparison uses
whole path components on the resolved paths. A failed check is a 422 on the
field `path`; the same folder twice is a 409. The response carries the free
space of the filesystem and the sub-folders on disk that no movie uses. A
root folder that holds movies cannot be deleted (409). Deleting never touches
the disk.

## Naming templates

Defaults equal the Radarr defaults. The engine is `core::naming`, written
after Radarr's `FileNameBuilder`; the settings are read and saved at
`GET/PUT /api/v1/settings/naming` (`settings:read` / `settings:manage`).

| Setting | Default |
|---|---|
| Movie folder | `{Movie Title} ({Release Year})` |
| Movie file | `{Movie Title} ({Release Year}) {Quality Full}` |
| Rename movies | off (keep the original file name), as in Radarr |
| Replace illegal characters | on |
| Colon replacement | Smart (Radarr 6; Radarr 5 and older default to Delete, which is also available) |

Adding a movie by TMDB id names its folder with the movie folder template:
the movies API, the Radarr compatible API, request fulfilment and a monitored
collection, on monitoring and on scheduled refresh. Adopting or importing an
existing library keeps the folder name on disk.

Supported tokens in V1. The syntax is Radarr's, including the separator
variants (`{Movie.Title}`, `{Movie_Title}`), case variants and the optional
prefix/suffix inside braces (`{[Quality Full]}`, `{-Release Group}`).

| Group | Tokens |
|---|---|
| Movie | `{Movie Title}`, `{Movie CleanTitle}`, `{Movie TitleThe}`, `{Movie OriginalTitle}`, `{Movie TitleFirstCharacter}`, `{Movie Collection}`, `{Release Year}` |
| Ids | `{ImdbId}`, `{TmdbId}` |
| Quality | `{Quality Full}`, `{Quality Title}` |
| Media info | `{MediaInfo Simple}`, `{MediaInfo VideoCodec}`, `{MediaInfo AudioCodec}`, `{MediaInfo AudioChannels}`, `{MediaInfo VideoDynamicRangeType}`, `{MediaInfo 3D}` |
| Release | `{Release Group}`, `{Edition Tags}`, `{Original Title}`, `{Original Filename}` |
| Other | `{Custom Formats}` lists the matching custom formats that have `includeWhenRenaming` |

Rules, as in Radarr:

- Token names ignore case and the separators `. - _` and space. The
  separator written in a token replaces the spaces of the value
  (`{Movie.Title}` gives `The.Matrix`). A token written in all lower or all
  upper case gives a lower or upper case value.
- Prefix and suffix inside the braces (`{[Quality Full]}`, `{-Release Group}`)
  show only when the value is not empty. `{imdb-{ImdbId}}` and
  `{{Edition Tags}}` keep their outer braces the same way.
- `{Release Group}` renders `Unseenarr` when the file has no group and the
  token has no prefix or suffix (Radarr renders `Radarr`).
- `/` and `\` in a template make sub-folders; in a value they become `+`.
  Radarr's `{Original Title}` and `{Original Filename}` are empty when a
  template holds more than one token, so a new name cannot contain itself.
- Radarr's `:` options (`{Movie Title:30}`, `{Custom Formats:-AMZN}`) are not
  supported yet and are refused when saved.
- Colon replacement is `delete`, `dash`, `spaceDash`, `spaceDashSpace` or
  `smart`, as in Radarr. With "replace illegal characters" off, illegal
  characters (including `:`) are removed.

An unknown token is a 422 when the template is saved. The preview endpoint
(`POST /api/v1/settings/naming/preview`) renders Radarr's example movie with
saved or unsaved settings, so the UI can show the result while the user types.
The expected output for each token is tested against what Radarr produces
(the table test in `crates/core/src/naming/tests.rs` holds values from
Radarr's own unit tests and example movie). The `MediaInfo` values in that
table are Radarr's example values; an import reads them from the release
name instead.

Whatever the template says, a rendered name is a relative path that cannot
leave the root folder: no `.` or `..` part, none of `<>:"|?*` or control
characters, no trailing dot or space, and no Windows device name. Radarr
writes `Con_Game` for `Con.Game`; Unseenarr does the same and writes `CON_` for a
part that is the device name alone.

`MediaInfo` tokens read the release name: video codec, audio codec, audio
channels, dynamic range type and 3D come from its tags. Files are not probed,
so a tag the release name lacks renders empty. There is no media-probe
setting.

## Adopting an existing library

1. The user picks a root folder and starts a scan.
2. For each sub-folder: parse title and year (and `{tmdb-123}` / `{imdb-tt123}`
   tags if present), look it up on TMDB, find the video files. The largest
   becomes the file of the primary profile. Other video files (not samples
   or extras) are adopted as unmanaged files.
3. The user reviews the matches and confirms. The review page (`/import`,
   permission `import:run`) lists each folder with its proposed match and main
   file. Only confident matches are selected up front. A match is corrected
   through the movie lookup (this needs `library:add`), a folder is skipped by
   clearing its checkbox, and one quality profile and monitored state apply to
   all adopted movies. The adopt call returns when done; the page then shows one
   summary with the counts of adopted, failed and left-out folders.
4. Unseenarr stores the movie with its existing folder name and relative file path.

The quality of each adopted file comes from its names, not from the file: the
release-name parser reads the file name first and then the movie folder name
(`core::backfill::file_quality`). A name without a source, such as a
resolution alone, gives `Unknown`. Adoption stores the result directly. At
every start Unseenarr also parses the files that are still `Unknown`, which
covers files adopted before this existed, and logs a warning with the path of
each file it cannot parse. Files with a known quality are never changed.
Probing the file with ffprobe is not part of this.

Adoption never moves, renames or deletes library files. It removes stale
temporary files left by interrupted writes. Renaming existing files or
folders to the naming templates is a separate action; a rescan only records
names changed outside Unseenarr in the database.

## Renaming existing files and moving titles

`POST /api/v1/movies/{id}/rename` and `POST /api/v1/shows/{id}/rename` apply
the stored naming templates to the title's existing folder and files. The
body is `{ "dryRun": true }` for a preview or `{ "dryRun": false }` to apply.
A preview lists every old and new path and writes nothing. Applying uses the
same plan and updates each stored path right after its file moved.

- Movie folders use the movie folder template and movie files use the movie
  file template. Show folders, season folders and episode files use their
  templates, with the show's series type, `season_folder` flag and the
  episodes each file covers.
- A renamed video keeps its extension. A file stored at an absolute path
  outside the title folder is left where it is.
- Subtitles and other side files next to a video, such as a subtitle row,
  `.en.srt` or `.nfo`, move with the video and keep the suffix after the video
  stem. Another video file whose name only shares the video stem prefix is
  left where it is. Subtitle rows are updated to their new path.
- A destination that already exists is refused with 409 `path_exists`. A
  folder name that another title in the root folder uses is refused with 409
  `folder_taken`. The same refusal applies when the title's current folder is
  shared with or nested with another title, because moving it would affect
  that title. Nothing changes on a refused preview or apply.
- Renaming a title or moving a hardlinked file keeps a download seeding. A
  rename on the same filesystem moves directory entries. Across filesystems
  the file is copied and the old library link is removed, so the download's
  link and inode stay in place. A folder moved across filesystems syncs every
  copied file before removing the source and refuses a relative symlink that
  leaves the folder. Move staging names carry `.unseenarr.part` and are not
  removed by scans or temporary-file cleanup.
- Rename, move, import, manual import, file delete and the disk rescan take
  the same per-title lock, and folder operations take folder locks in one
  fixed order. A rename or move also rechecks the target folder name inside
  the transaction that stores the new location.
- A failure partway through an apply leaves every stored path equal to the
  disk. Files already moved keep their new stored path and the rest keep
  their old one.
- Changing a naming template in settings never renames existing files. Only
  the rename route does that.

`POST /api/v1/movies/{id}/move` and `POST /api/v1/shows/{id}/move` move the
title folder to another root folder of the same kind. The body is
`{ "rootFolderId": <id>, "dryRun": true | false }`. A target of the other
kind is refused with 422 on `rootFolderId`. The title and its folder stay
unchanged when the target folder exists or another title uses the name
there. Moving needs `library:edit` in both the source and the target
library. A target outside the caller's libraries answers 404.
`GET /api/v1/root-folders/move-targets?mediaKind=movie|show` lists the root
folders of that kind where the caller holds `library:edit`.

## Rescanning disk

Files changed outside Unseenarr are reconciled by a disk rescan:
`POST /library/rescan` for one root folder (permission `import:run`), and
the scheduled `library.disk_scan` task for every root folder. A rescan
reads each movie folder the same way adoption does (samples and extras
skipped) and changes only the library records:

- A stored file that is gone from disk is removed, so its movie profile
  counts as missing and is searched again. Subtitles of a removed file go
  with it.
- A file still at its stored path gets its current size stored.
- A new video file is stored, with its quality and languages read from the
  names as at adoption. The largest new files become the file of a movie
  profile that has none, primary profile first; any others are stored as
  unmanaged files. A new file therefore also settles a renamed replacement:
  the old path is removed and the new one takes the empty profile.
- Subtitle sidecars of the stored files are synced, as by
  `POST /movies/{id}/subtitles/scan`: new sidecars are recorded and
  sidecars gone from disk are forgotten; a subtitle with a provider is
  never changed.

Temporary files this app writes carry the `.unseenarr.tmp` marker; scans
ignore them, remove stale ones, and leave other `.tmp` files alone. No scan
adopts a temporary file as a video or a subtitle. Active temporary file
tracking is process-local, so run one Unseenarr process at a time against a
library.

A movie folder that cannot be read is skipped and left exactly as stored,
so a disk that is offline for one run loses no records. An empty but
readable folder removes every stored file of the movie. The result counts
movies scanned and skipped and files removed, updated, added and matched
to a profile.

This covers movies. Episode files of shows are not reconciled by a rescan
yet.

## Import

1. Find the video files of a completed download (skip samples and extras).
2. Build the target path. The folder is the movie's stored folder name.
   The file name comes from `naming.movie_file` when `naming.rename_movies`
   is on. When it is off (the default), the file keeps its original name
   without the extension, cleaned with the naming rules (see "Naming
   templates" above); its sidecars are then named after that kept name.
3. Hardlink. If the hardlink fails with a cross-device error, copy.
   A copy writes to a hidden temporary name carrying the `.unseenarr.tmp`
   marker in the target folder, syncs it and renames it into place, so a
   stop during the copy leaves no file under the library name. The next
   import replaces or removes the leftover temporary file. A Usenet move
   across filesystems writes the copy the same way before it removes the
   source.
4. Import sidecar subtitle files (see below).
5. For an upgrade: remove the old file of the same movie profile after the
   new one is in place. Files of other profiles and unmanaged files are not
   touched. A file that cannot be discarded stays on disk as an unmanaged
   file and its row stays. The import records a warning in the history and
   the `import.completed` event, and does not list the file as deleted.
   Generic webhook and Discord notifications include the warning. Radarr and
   Sonarr webhook payloads have no warning field, so they cannot carry it.
6. Record the file with the languages parsed from the target file name,
   the movie folder name or the release title, and write a history event.

The settings that change an import are `naming.movie_file`,
`naming.rename_movies`, `naming.replace_illegal_characters` and
`naming.colon_replacement` (the last two also clean a kept original name),
`import.use_hardlinks`, `import.skip_free_space_check`,
`import.extra_file_extensions` and `recycle_bin.path` (see
[10-configuration.md](10-configuration.md)).

Two profiles of one movie share the movie folder. The target name must be
unique in the folder: when the template gives the same name for both files,
the import fails with a clear error instead of overwriting. The default file
template contains `{Quality Full}`, which keeps a 1080p and a 2160p file
apart.

That failure is for a target that belongs to something else. Running the
import again is idempotent. A file already recorded for the same profile at
the target path whose content matches the source (same inode for a hardlink,
same size and first bytes for a copy), an unmanaged file recorded at that
path by an earlier attempt of this download, and an unrecorded target that
is the same file as the source all count as placed. The rerun makes no
second file and no duplicate row. A recorded file of the same profile whose
content differs from the source is a same-name upgrade. When a recycle bin
is set, the old target is copied into it first. The new file then replaces
the target without leaving the target path absent. A Usenet move on the
same filesystem renames the source over the target. Across filesystems the
source is copied to a marked temporary file, renamed over the target, and
removed afterwards. A torrent is hardlinked or copied to the marked
temporary file and renamed over the target, so the source stays seeding.
The new sidecars replace sidecars of the old file after a copy of the old
ones goes into the recycle bin when one is set. Other old sidecars are
discarded after the new file and its sidecars are in place, and the new
sidecars are kept. A failed discard of old sidecars or subtitles after the
new video is in place is recorded as a warning. A failed backup of the old
file into the recycle bin before the swap still fails the import, because
without the backup the old file would be destroyed. The database row of the
old file changes only after the new file and sidecars are in place. The
import stores its planned target paths and the old file row on the download
row before the swap. A retry with a missing source finishes the record from
that plan, including a swap
interrupted after the new file reached the target. After a completed Usenet
import the source file is gone, so the recorded file of this profile at the
target path is what counts on a rerun after a crash. A target recorded for
another profile, and an unrecorded target that is a different file, still
fail the import instead of being overwritten.

### Sidecar subtitles

The name rule below is the one for subtitles that Unseenarr downloads (M10) as
well as for those it imports.

Subtitle files next to the video with the same base name (`.srt`, `.ass`,
`.ssa`, `.sub`, `.idx`) are imported with it and renamed to match, keeping
their language suffix (`Movie (2020) Bluray-1080p.en.srt`). The extension
list is the setting `import.extra_file_extensions`; empty turns it off.

Subtitle names are `<video base name>.<language>[.<kind>].<extension>`:

| Subtitle | Name |
|---|---|
| English | `Movie (2020) Bluray-1080p.en.srt` |
| English, hearing impaired | `Movie (2020) Bluray-1080p.en.hi.srt` |
| French, forced | `Movie (2020) Bluray-1080p.fr.forced.srt` |
| Brazilian Portuguese | `Movie (2020) Bluray-1080p.pt-BR.srt` |

- The language is the code stored in `subtitles.language`. The kind suffix
  is `hi` or `forced`; `normal` has none. These are the names Bazarr, Plex
  and Jellyfin read, so a library that Bazarr filled is adopted as it is.
- An imported file keeps its own language and kind suffix when it has one.
  Reading a name accepts `sdh` and `cc` as `hi`, `foreign` as `forced`, and
  three-letter codes (`eng`); the stored name is the normalised one only when
  Unseenarr renames the file. A file without a language suffix is imported as it is and recorded
  with the language `und` (undetermined), which satisfies no wanted item.
- A downloaded file is always UTF-8 text with the provider's extension
  (`srt`, `ass`). It is written to a temporary name in the movie folder,
  synced and renamed, so a media server never sees a half file. An existing
  file with the target name is never overwritten. A stale temporary file
  with the `.unseenarr.tmp` marker is removed by the next import or library
  scan.
- When the video is renamed or upgraded, its subtitles are renamed with it
  and keep their language and kind. They are deleted with the video.
- Several movie profiles of one movie have separate video names, so each
  video has its own subtitle files, one set per file.
- Adopting a library folder and `POST /movies/{id}/subtitles/scan` record the
  subtitle files in the folder of each video file, found by the name rule
  above (a `Subs` folder is not read). A scan adds new files and forgets
  files that are gone. It never changes a subtitle that has a provider, and
  it changes nothing on disk. When two files have the same language and kind
  (`.en.srt` and `.en.ass`), `.srt` is kept. At import the placed sidecars
  are recorded the same way, with the language and kind their names parse
  to, so an imported subtitle satisfies a wanted item without a provider.
  The same rules apply to episode files: adoption and
  `POST /shows/{id}/subtitles/scan` record their sidecars, and a TV import
  records the sidecars it places.
- Deleting a subtitle (`DELETE /movies/{id}/subtitles/{sid}`, and for an
  episode file `DELETE /shows/{id}/subtitles/{sid}`) takes the file
  off disk and removes its row. The file is discarded like a deleted movie
  file: moved into the recycle bin when one is configured, erased when the
  bin is off. A subtitle whose file is already gone loses only its row once
  the root folder check passes. The row goes only after the file is
  discarded, so a failed discard (for example a recycle bin that overlaps a
  root folder) changes nothing.
- Deleting a movie file or an episode file also discards its subtitle files.
  A subtitle stored at an absolute path under another root folder needs the
  delete permission in that root's library and an available root folder
  before anything is discarded. If the subtitle discard fails after the video
  file left the disk, the request fails with 500 `recycle_bin_discard_failed`,
  and the stored file and subtitle rows stay so a retry can finish the
  delete.

Other extra files (`.nfo`, images, samples) are not imported: Unseenarr does
not manage them and they would be left behind on upgrades.

## Matching a torrent to existing files

`core::torrent` reads the info hash, name, piece size and file list of a
`.torrent`: single file, multi-file movie or season pack, in v1, v2 or hybrid
form. File paths are relative to the torrent's root content folder and use
`/` between components. A path with a `.` or `..` component, an absolute
path, a path separator inside a component, an empty component, a trailing
dot or space, a control character, a drive prefix, a character Windows
forbids (`<>:"|?*`) or a Windows device name is refused on every platform. A
BEP 47 padding file, marked by an `attr` with `p`, is skipped. A hybrid
torrent with meta version 2 uses its v2 file tree. A torrent may list at
most 10000 files, 4096 bytes per path and 1048576 bytes of paths in total.

`core::torrent_match` compares every torrent file with the files of a
completed download or library folder by size and relative path. Paths and
duplicate or file-and-folder collisions compare without regard to case.

| Result | Condition |
|---|---|
| `exact` | every torrent file is at the same relative path with the same size |
| `renamed` | every torrent file has the same size as an existing file, at least one is at another relative path, and every pairing is unambiguous |
| `partial` | some torrent files match and at least one is missing or has another size |
| `no match` | no torrent file matches |

Only `exact` and `renamed` matches can continue. A same-size pairing is
unambiguous when the file name is unique on both sides, or when one torrent
file and one existing file remain. Ambiguous same-size files stay unmatched,
so the match cannot continue. A missing sample, NFO or subtitle makes the
match `partial`. Files in the source folder that the torrent does not list
are ignored. The torrent's root folder name takes no part in the comparison,
so the caller passes the content root: a folder, or the file itself for a
single-file torrent.

`torrent_match::hardlink_renamed` hardlinks a `renamed` match into a separate
target folder. The links follow the torrent's relative paths, including
sub-folders. The source folder and the library are never changed, and no file
is copied. The target must be absent or an empty folder and must not lie
inside the source folder. A source path that is a symbolic link is refused,
and a symbolic link target is refused even with a trailing separator. On
Unix, a source file on another filesystem than the target fails before
anything is linked. On Windows the check compares volume prefixes, so a
volume mounted inside a folder is caught by the hardlink call itself and the
call rolls back. A failure while linking removes only the links and folders
that the call created, including parent folders it created for the target.

Cross-seeding uses these matches (issue #746). An `exact` match adds the
torrent stopped on the source content folder with `NoSubfolder`, so
qBittorrent rechecks the existing files in place. A `renamed` match hardlinks
the files into `.cross-seed/<info hash>` and uses that folder as the save
path. For a folder source the link folder sits beside the source folder; for
a single-file source it sits in the holder folder of the source file, which
`hardlink_renamed` allows below the source root only for a `.cross-seed`
folder. Remote paths from the client keep the client's separator style through
`import_sources::remote_parent` and `remote_join`, so a Windows client and a
Linux server produce a correct save path. A UNC share root has no parent.
A renamed target outside the client's mapped path is rejected. Neither path
changes the library or creates an import. The renamed link folder is removed
when the add fails for good or recovery deletes a missing torrent, removing
only regular hardlinked files, never following symbolic links, never touching
the source files and removing folders only when they are empty.

Deleting a torrent with its files lists every torrent of the client,
including torrents in other categories, before any delete. When another
torrent shares an overlapping content path, only the torrent entry is removed
and the files stay. If the full listing fails, no files are deleted.

## Case-insensitive and Windows filesystems

Supported, not best effort. The same code must be correct on ext4, on NTFS
and on case-insensitive network shares.

- Paths are compared through one helper that knows whether the root folder
  is case-insensitive (probed once per root folder).
- Name collisions are checked case-insensitively everywhere, so a library
  can move between filesystems.
- Templates replace the characters Windows forbids (`<>:"/\|?*`), trailing
  dots and spaces, and reserved names (`CON`, `NUL`, `COM1` and others) on
  every platform.
- Long paths: the full target path is checked against the platform limit
  before the import starts.
- Hardlinks are used on NTFS as on Linux; the cross-device fallback is the
  same.
- CI runs the `core` tests on Linux and on Windows. The import tests run on
  Linux only.

A packaged Windows install is a different question and not offered yet
([13-deployment.md](13-deployment.md)).

| Case | Action |
|---|---|
| Torrent, same filesystem | Hardlink; the torrent keeps seeding |
| Torrent, other filesystem | Copy, with a warning |
| Usenet (M9) | Move |

## Ownership and permissions

- The container runs as `PUID`:`PGID` (default 1000:1000).
- New folders use mode 755 and files 644, adjustable with `UMASK`.
- Unseenarr never changes ownership of existing files.

## TV (M7)

Files of shows. Everything above applies unless this section changes it:
hardlink and copy, the case-insensitive rules, ownership and sidecar
subtitles are the same for episode files.

### Folder layout

```
/data
  /torrents/<category>/...     written by qBittorrent
  /media/tv/<Show Folder>/Season 1/<Episode File>.<ext>
  /media/tv/<Show Folder>/Specials/<Episode File>.<ext>
```

- A root folder holds movies or shows, never both: the kind is chosen when
  the folder is added (`root_folders.media_kind`, default `movie` for the
  folders of V1) and cannot change while the folder is in use. The rules for
  a new root folder (absolute, exists, writable, no nesting) are the same, and
  the nesting check covers folders of both kinds. Adding a movie or show,
  adopting a folder and setting a collection's defaults refuse a root folder
  of the other kind with 422. The Sonarr import creates show root folders.
  Migration `m0052_root_folder_kind` repairs a root folder whose stored kind
  disagrees with the only kind of item it holds; a folder holding both kinds
  is left as stored.
- The season folder is named by the season folder template, and season 0 by
  the specials folder template. A show can turn season folders off
  (`shows.season_folder`): its files then sit in the show folder.
- Several show profiles share the show folder and the season folder. The
  target name must be unique in the folder, as for movies; the default
  templates contain `{Quality Full}`.
- Two shows in one root folder cannot share a folder name or have one folder
  inside the other, compared without regard to case and path separator. The
  native add, Sonarr add, Sonarr import, adoption and request fulfilment all
  refuse or skip the second show. Deleting a show with `deleteFiles=true`
  keeps the folder on disk while another show uses it or a folder inside it.

### Naming templates for TV

Defaults equal the defaults of Sonarr's `NamingConfig` (read in its source on
2026-11-25). They are stored in the settings table as `naming.show_folder`,
`naming.season_folder`, `naming.specials_folder`, `naming.episode_standard`,
`naming.episode_daily`, `naming.episode_anime`, `naming.multi_episode_style`
and `naming.rename_episodes` (docs/10-configuration.md). A show folder comes
from the show folder template, and a show is added with its season folders
on unless the add asks for them off (`seasonFolder` on the show create and
patch routes).

| Setting | Default |
|---|---|
| Show folder | `{Series Title}` |
| Season folder | `Season {season}` |
| Specials folder | `Specials` |
| Standard episode file | `{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}` |
| Daily episode file | `{Series Title} - {Air-Date} - {Episode Title} {Quality Full}` |
| Anime episode file | `{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}` |
| Multi-episode style | Prefixed range |
| Rename episodes | off (keep the original file name), as in Sonarr |
| Replace illegal characters, colon replacement | The settings for movies, one setting each for both kinds. Sonarr's own default for the colon is Smart |

The syntax is the one of movies: Radarr's and Sonarr's, with the separator
variants (`{Series.Title}`), case variants, prefix and suffix inside braces,
and the number format after a colon (`{season:00}`). Tokens for TV, on top of
the groups for media info, release, quality and custom formats:

| Group | Tokens |
|---|---|
| Show | `{Series Title}`, `{Series CleanTitle}`, `{Series TitleYear}`, `{Series CleanTitleYear}`, `{Series TitleWithoutYear}`, `{Series TitleThe}`, `{Series TitleTheYear}`, `{Series TitleFirstCharacter}`, `{Series Year}` |
| Numbers | `{season}`, `{season:00}`, `{episode}`, `{episode:00}`, `{absolute}`, `{absolute:000}`, `{Air Date}` (`{Air-Date}` gives `2024-05-17`) |
| Episode | `{Episode Title}`, `{Episode CleanTitle}` |
| Ids | `{ImdbId}`, `{TvdbId}`, `{TmdbId}` |

- `{absolute}` renders only for a show of type `anime` whose covered episodes
  all have an absolute number; otherwise it and the text around it in the
  pattern are dropped, as in Sonarr. The default anime template does not use
  it.
- The multi-episode style applies to a file that covers several episodes. For
  episodes 1 to 3 of season 1 with the standard template:

  | Style | Result |
  |---|---|
  | Extend | `S01E01-02-03` |
  | Duplicate | the whole `S01E01` pattern, once per episode |
  | Repeat | `S01E01E02E03` |
  | Scene | `S01E01-E02-E03` |
  | Range | `S01E01-03` |
  | Prefixed range (default) | `S01E01-E03` |

- `{Episode Title}` of a multi-episode file joins the titles with ` + `
  (`{Episode CleanTitle}` with ` and `). When the file name would be longer
  than the limit, the title is shortened and ends in `...`; no other part of
  the name is cut. The limit is 255 bytes per name, and the full-path check of
  the Windows section applies.
- An unknown token is a validation error on save, and the tests compare every
  token with what Sonarr produces. The settings are in
  [10-configuration.md](10-configuration.md).

### Import of an episode or a season pack

Extends the steps of "Import" above.

1. Find the video files of the completed download (skip samples and extras).
   A pack has many files, often in sub-folders.
2. Match each file to episodes: parse the file name, and when the name has
   no season, the folder name. Use the show's series type and numbering (see
   [07-release-scoring.md](07-release-scoring.md)).
3. A file imports only for episodes that are in `download_episodes` of the
   download. A file for other episodes, or that matches none, is skipped and
   listed in the history with the reason. A hand-grabbed pack lists every
   episode it holds there.
4. Build the target path: show folder, season folder (or specials folder),
   file name from the template for the series type. Create the season folder
   when it does not exist.
5. Hardlink each file, or copy on a cross-device error. A file with the target
   name already in the library for the same episodes and profile is the
   upgrade case of step 7. When its content differs from the source, the old
   target is copied into the recycle bin first when one is set, then the new
   file replaces it with the same swap as a movie upgrade, without leaving
   the target path absent. A failed backup of the old file into the recycle
   bin before the swap still fails that file, because without the backup the
   old file would be destroyed. Any other existing target fails that file
   with a clear error.
6. Import the sidecar subtitles of each file (rules above; names use the
   episode file's base name, one set per file). On a same-name upgrade the
   new sidecars are placed after the new file is in place. A new sidecar with
   the same name as an old sidecar replaces it, after a copy of the old one
   goes into the recycle bin when one is set. Other old sidecars of the
   replaced file are discarded after the new file and sidecars are in place,
   and the new sidecars are recorded for the new file row. A failed discard
   of old sidecars or subtitles after the new video is in place is recorded
   as a warning.
7. Upgrade: after the new file is in place, remove its episodes from the old
   managed file of the same show profile. An old file that covers no episode
   any more is deleted; a multi-episode file that still covers another
   episode stays. Files of other profiles and unmanaged files are not touched.
   A failed discard keeps the old file on disk as an unmanaged file and keeps
   its original episode links. The import records a warning in the history
   and the file's `import.completed` event, and does not list the old file as
   deleted. Generic webhook and Discord notifications include the warning.
   Radarr and Sonarr webhook payloads have no warning field, so they cannot
   carry it. The import still succeeds.
8. Record the `episode_files` row and its links, and write a history event for
   each file. On a same-name upgrade the old row is replaced only after the
   new file and sidecars are in place.

The download is `Imported` when every file was imported or skipped, and
`ImportFailed` when a file failed (see
[06-state-machines.md](06-state-machines.md)). The manual retry imports the
files that are not in the library yet. For Usenet (M9) every file is moved,
not linked. A move takes the imported files out of the pack folder, so a
rerun after a crash finds none of them there. Files this download recorded
for every covered episode, still at their target paths, count as imported
for the whole pack. A rerun with only some episodes recorded imports the
files still in the pack folder and keeps the recorded ones. The planned
target paths stored on the download row cover a file that moved without its
row, so the retry records it. A same-name upgrade also stores the old file
row in the plan, and a retry finishes replacing that row after the new file
reached the target and the source is gone. A planned file missing from its
target fails the import instead of reporting the pack imported. Step 5 applies
throughout: an existing target for other episodes, or for another profile,
fails that file instead of overwriting it.

### Adopting a Sonarr library

As the steps for movies, with these differences. Adoption never moves,
renames or deletes library files; it removes stale temporary files.

1. The user picks a root folder of kind `show` and starts a scan.
2. Per sub-folder: parse the title and year, and the tags `{tvdb-123}`,
   `{tmdb-123}`, `{imdb-tt123}` when present; look the show up with the
   provider order. The user reviews the match.
3. Per video file under the folder: parse its name, and its season folder name
   when the name has no season, and link it to the episodes of the show. A
   file that matches no episode is listed as unmatched in the review and is
   not stored.
4. The request may name several show quality profiles; the first is the
   primary profile. The picker lists show profiles only and sends the
   chosen profile. When the request omits `qualityProfileIds`, the default
   show profile (`Any`) is attached.
5. The primary show profile keeps a non-overlapping set of files that covers
   every episode a non-overlapping selection can cover. A multi-episode file
   counts for every episode it covers, so a larger single-episode file does
   not block it. When two sets cover as many episodes, the larger files win,
   and an equal size keeps the lower file id. The other files are unmanaged.
6. Store the show with its folder name and `season_folder` (on when any file
   sits in a `Season N` or `Specials` folder), and each file with its path
   relative to the show folder.
7. The monitoring option of the add form applies as for a new show; `missing`
   skips the episodes that have a file.

A library that follows Sonarr's default naming is matched completely and its
library files stay byte-identical, which is the test of #92. Migration
`m0053_episode_file_show_profiles` repairs libraries imported or adopted
before these rules. An unmanaged file mapped by a Sonarr import gets that
source's show profile from `import_map`. An adopted or unmapped file gets the
primary profile. A mapped file whose source profile does not match a show
profile stays unmanaged, and re-importing the source assigns it. Each show
profile then keeps the selection above among its files, and the others stay
unmanaged.

### Importing files by hand

`POST /api/v1/import/manual/scan` and `POST /api/v1/import/manual`
(`import:run`) import video files from a folder on the server that no
download client knows. The folder must be a root folder the caller can read
with `import:run` or, when the caller holds `import:run` in every library, a
download client's local path. Both the folder and every file are canonicalized
before the check, so `..` and symlinks cannot escape the allowed folders. A
path outside them is refused with 422.

The scan lists the video files with the quality parsed from their names (movie
or TV parser chosen by `mediaKind`). The import maps each file to an existing
movie, or to a show and its episodes. It then uses the download importer's
placement, sidecars, naming, quality and overwrite rules: the quality must be
allowed by the target profile, an existing managed file must be upgradable
under the profile (equal quality may be replaced), a known-quality file is
never replaced with Unknown, and a movie profile takes only one file per
request. Earlier planned placements do not clear a stored manual show mapping.
A target that belongs to another profile or other episodes fails instead of
being overwritten. Each source is checked again under the title lock before
the import and again when it is opened or linked, so a swapped file or a
symlink is refused. Source files stay in place. A file that fails does not
stop the others.

A failed TV import is finished from Activity: `GET /api/v1/queue/{id}/files`
lists its files and `POST /api/v1/queue/{id}/match` stores the chosen show and
per-file episodes before retrying the import with `queue:manage`. The files
must resolve inside the download's own content folder, and that folder must
stay inside the download client's configured local path when one is set. The
match writes the show, episodes and mapping in one transaction only while the
row is `importFailed`, or claims the retry first.

### TV decisions (2026-11-25)

- A root folder has a kind. Mixed folders are not supported.
- Defaults equal Sonarr's, including `Season {season}` for the season folder
  and the anime template without an absolute number.
- A pack imports into the episodes its download lists. Everything else in the
  pack is skipped with a reason, not failed.

## Decisions (2026-11-15)

- Recycle bin: set an absolute folder under Settings. Replaced and deleted
  files move to `<bin>/<UTC timestamp>/<relative path>`, and the cleanup task
  deletes timestamp folders older than the retention (7 days by default). An
  empty setting keeps the old behaviour: files are deleted. The bin may be
  on a different filesystem than the library (a common Docker split): a
  discard whose rename is refused there is copied into the bin instead —
  a folder recursively, with everything in it, sidecar subtitles included —
  and the original is removed only after the copy. Symlinks in the tree are
  recreated as links and are not followed, so a link that points at the tree
  or at one of its ancestors cannot loop the copy. When the folder discard fails,
  the delete that asked for it removes nothing, and the response is 500
  `recycle_bin_discard_failed` with a detail saying so, so the surviving
  record is not a silently lost delete. A failed setting read stops the
  discard before touching any file. When removing the source fails after a
  full copy, the copy stays in the bin and the response detail names its
  path. For the native
  `DELETE /api/v1/movies/{id}`, when an outside file discard fails after the
  folder or an earlier outside file was discarded, the request still fails
  with 500, the stored file rows whose files are gone are removed in one
  transaction, and the detail keeps the original reason and lists what was
  removed, what was not and what could not be verified because its root
  folder is unavailable. Rows under an unavailable root are kept. The Radarr
  compatible delete removes the library row before discarding and leaves any
  failed folder or file on disk instead of reconciling rows. Retrying after
  fixing the bin path or permissions completes it. A title folder, movie file
  or episode file that is already gone from disk counts as discarded. The
  discard succeeds and creates no timestamp folder in the bin. Before a
  delete with files changes the library it checks the root folder. When that
  check refuses before any discard, the delete fails with 500
  `library_root_unavailable` and changes nothing: the root folder is
  missing, is not a directory, cannot be read, or is empty while the item
  to delete is missing. An unmounted network or bind mount can leave an
  empty folder in place of the root, so the empty check refuses that case
  instead of treating the missing files as discarded. The check cannot
  detect an unmounted mount that still shows other entries. There is no
  restore from the UI (#136 put it out of scope); a discarded entry is moved
  back by hand from `<bin>/<UTC timestamp>/<relative path>` while it is still
  retained.
- Extra files: sidecar subtitles only, in V1.
- Case-insensitive and Windows filesystems: supported.
