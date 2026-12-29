# Command reference

All signatures omit the `BMCBL` prefix. New command groups accept `--json` after the group name. Brackets denote optional arguments. Use `BMCBL <group> <verb> --help` for generated parameter help.

## Startup and basic information

| Command | Purpose |
|---|---|
| `launch [VERSION] [--silent / --gui] [--game-args ARGS] [--json]` (alias: `play`) | Launch an installed instance, headless by default; --gui conflicts with --json. |
| `list [--json]` | Installed instance list. |
| `info [--json]` | Build and data paths. |
| `import FILE` | Legacy graphical import; headless commands below. |
| `help` / `--help` / `--version` | Help and version. |

## Instances and preferences

| Command | Purpose |
|---|---|
| `instance list` | Installed instances. |
| `instance show NAME` / `instance path NAME` / `instance stats NAME` | Details, path and usage statistics. |
| `instance rename NAME NEW_NAME` | Rename an exact folder. |
| `instance remove NAME --yes` | Confirmed instance removal. |
| `instance settings NAME list` / `get KEY` / `set KEY VALUE` / `reset KEY` | Seven supported launcher preferences; list includes defaults. |
| `instance options NAME [--player ID] list` / `get KEY` / `set KEY VALUE` | Existing typed player options; GDK requires a player directory. |
| `instance assets NAME KIND [--player ID]` | Worlds, resource-packs, behavior-packs, skins, screenshots. |
| `instance backup NAME --kind KIND --folder FOLDER [--player ID] --output FILE --offline` (alias: export) | Archive one explicit instance asset. |
| `instance restore NAME --kind KIND --folder NEW_FOLDER [--player ID] --archive FILE --offline --yes` (alias: import) | Restore one asset to a new directory. |

## Games and resources

| Command | Purpose |
|---|---|
| `game catalog [--query TEXT] [--refresh] [--limit 20]` | Remote game catalog. |
| `game store show [--dry-run]` | Store product metadata. |
| `game store download --directory PATH [--dry-run]` | WinGet offline download; requires entitlement. |
| `game store install [--dry-run]` / `launch [--dry-run]` | OS Store installation/launch, not historical managed instances. |
| `resource search QUERY [--limit 10] [--offset 0]` | CurseForge Bedrock search. |
| `resource files PROJECT_ID` | Recent files and availability. |
| `resource download PROJECT_ID FILE_ID` | Download exact publicly offered file. |
| `resource inspect FILE` | Package metadata and validity. |
| `resource install FILE --instance NAME [--player ID]` | Headless instance import; refuses conflict. |
| `resource export SOURCE --output ARCHIVE --offline` (alias: backup) | Export one standalone resource/behavior/skin pack. |
| `resource restore ARCHIVE --destination NEW_DIR --offline --yes` (alias: import、unpack) | Safe restore to a new directory. |

## Offline worlds

| Command | Purpose |
|---|---|
| `world info PATH --offline` | World and LevelDB metadata. |
| `world chunks PATH --offline [--dimension 0] --min-x X --min-z Z --max-x X --max-z Z [--limit N] [--offset N]` | Bounded chunk coordinates. |
| `world chunk PATH --offline [--dimension 0] --x X --z Z` | Single-chunk records. |
| `world block PATH --offline [--dimension 0] --x X --y Y --z Z` | Absolute block position. |
| `world blocks PATH --offline [--dimension 0] --min-x X --min-y Y --min-z Z --max-x X --max-y Y --max-z Z [--limit N] [--offset N]` | Bounded exact block state batch. |
| `world entities PATH --offline [--dimension 0] --x X --z Z [--kind actor / block-entity] [--text] [--limit N] [--offset N]` | Chunk entities or block entities. |
| `world export SOURCE --output ARCHIVE --offline` (alias: backup) | Archive a world to a new file. |
| `world restore ARCHIVE --destination NEW_DIR --offline --yes` (alias: import) | Validate and atomically restore a world. |

See [world queries](WORLD.en.md) and [backups](BACKUP.en.md) for limits, outputs and examples.

## Plugins and diagnostics

| Command | Purpose |
|---|---|
| `plugin list` | Installed plugins and enablement, no execution. |
| `plugin inspect PACKAGE` | Plugin manifest, capabilities and SHA-256. |
| `diagnostics list [--limit 20]` | Persisted abnormal game session summaries. |
| `diagnostics show REPORT_ID` | Report exit status and summary. |

See the [coverage matrix](CAPABILITIES.en.md) for gaps. Do not assume every desktop GUI action has a terminal implementation.
