# Headless Bedrock world queries

The world command reuses bedrock-world, bedrock-leveldb and Bedrock NBT. It reads an explicitly named offline LevelDB world directory (or its level.dat), never launches Minecraft, and never writes, repairs or upgrades the source.

Every command requires `--offline`. Use a closed offline backup. The CLI refuses a running Minecraft process and databases without an existing accessible shared lock. Locks cannot guarantee consistency with external noncooperating writers. Reject linked/reparse files, limit inputs to 32 GiB and 65,536 database files, 16 MiB level.dat, and 128 MiB manifest. A bounded entity query checks 16 MiB raw data and at most 1,024 actor references. These are safeguards for trusted offline worlds, not a hostile archive sandbox.

```text
BMCBL world info <PATH> --offline --json
BMCBL world chunks <PATH> --offline --dimension 0 --min-x -8 --min-z -8 --max-x 8 --max-z 8 --limit 100 --json
BMCBL world chunk <PATH> --offline --x -1 --z -1 --dimension 1 --json
BMCBL world block <PATH> --offline --x -1 --y -63 --z -1 --json
BMCBL world blocks <PATH> --offline --min-x -2 --max-x 2 --min-y 60 --max-y 64 --min-z -2 --max-z 2 --limit 100 --json
BMCBL world entities <PATH> --offline --x 0 --z 0 --kind actor --json
BMCBL world entities <PATH> --offline --x 0 --z 0 --kind block-entity --text --json
```

Use numeric Bedrock dimension IDs (0 overworld, 1 Nether, 2 End). Chunk/entity commands take chunk coordinates; block commands take absolute block coordinates. Inclusive bounded regions: 4,096 candidate chunks or 4,096 block positions, pages of 1–500 results. Y must be within -2048…2047 (persisted subchunk representation, not necessarily a playable build height).

The standard version-1 JSON envelope uses `ok`, `data` or `error`; exit codes 0/1/2 for success, execution error, and usage error. Paged results contain total, offset, returned, nextOffset and items. Chunk ordering is Z then X, block ordering Z then X then Y. Missing persisted blocks report a null state, not a guessed air value. Legacy numeric blocks retain the legacy ID and data, modern blocks report the base-layer stored palette, not every overlay/liquid layer. NBT Long values use decimal strings to preserve precision. The chunk listing and decoded entities are not an integrity audit. Only explicitly requested sign text is included; private player/inventory information, raw actor IDs, world seed, and command text are not exported. Java Anvil and pre-LevelDB chunks.dat are not included.

Synthetic integration: `cargo test --offline --locked -p bmcbl --test cli_world`. It checks real process calls, negative coordinates, multiple dimensions, metadata, modern and legacy blocks, entities, paging, lock rejection, and byte-for-byte source preservation.
