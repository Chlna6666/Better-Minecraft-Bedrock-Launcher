# Local export, backup, import and restore

Commands operate on an explicitly selected, closed offline world or a single pack. They never run game code, access launcher credentials or replace an existing target. Export and backup are aliases for the same full ZIP-compatible asset archive. Restore/import requires explicit `--offline --yes` and a new destination with an existing parent.

```text
BMCBL world export <WORLD> --output <NEW.mcworld> --offline --json
BMCBL world backup <WORLD> --output <NEW.zip> --offline --json
BMCBL world restore <WORLD.mcworld> --destination <NEW_DIRECTORY> --offline --yes --json
BMCBL world import <WORLD.zip> --destination <NEW_DIRECTORY> --offline --yes --json

BMCBL resource export <PACK_DIRECTORY> --output <NEW.mcpack> --offline --json
BMCBL resource restore <PACK.mcpack> --destination <NEW_DIRECTORY> --offline --yes --json

BMCBL instance backup <INSTANCE> --kind world --folder <FOLDER> --player <PLAYER_DIRECTORY> --output <NEW.mcworld> --offline --json
BMCBL instance restore <INSTANCE> --kind world --folder <NEW_FOLDER> --player <PLAYER_DIRECTORY> --archive <WORLD.mcworld> --offline --yes --json
```

Resource backup/export and resource import/unpack/restore are synonyms. Instance export/import are aliases for backup/restore. Instance assets can be selected with `world`, `resource-pack`, `behavior-pack` or `skin-pack`. For GDK specify the player's directory; omit --player for UWP. Use instance assets to discover the precise folder name. The configured isolation root is respected and no cross-account or Shared fallback occurs. For an explicitly chosen Shared pack use direct resource export.

Only supported single-world LevelDB and flat single-pack archives are included. Nested bundles and complex resource installations retain the existing resource inspection/import workflow. No full executable/launcher account directory backup, credential export, bulk snapshot, or replacement of an existing world is supported. A world backup includes its normal in-world player state. Its volatile db/LOCK is excluded; restore creates a new empty lock file.

The version-1 JSON data contains kind, path, files, contentBytes, archiveBytes and SHA-256 of the archive. The operation holds a shared read-only DB lock, validates Bedrock metadata and database readability, checks ZIP paths/sizes and reads payloads through CRC verification. The archive is staged and published without clobbering. Restore extracts to a private temporary directory in the same parent and atomically renames it with no-replace semantics after validation. Duplicate pack UUIDs in the selected instance collection are refused. Failed operations do not replace existing content.

Linked/reparse/hardlinked input files, ambiguous paths, traversal, duplicate names, obvious credential filenames and nested archives are rejected. 100,000 entries, 16 GiB uncompressed content, 64 MiB aggregate preview budget. These limits are for trusted offline input, not an adversarial concurrent filesystem sandbox. Empty directories and file metadata are not guaranteed to be preserved; this verifies storage and transfer integrity, not every block's gameplay semantics.

Regression fixture: `cargo test --offline --locked -p bmcbl --test cli_backup`. Synthetic worlds and packs only.
