# Headless CLI coverage

The terminal client runs in its own process. It shares the launcher's paths, catalog, resource importer and options validators with the GUI. It does not control an already running GUI.

| Area | Commands | Boundary |
|---|---|---|
| Installed instances | `instance list/show/path/stats/rename/remove`; existing `launch` | Folder names take precedence; ambiguous versions fail. Rename and remove require exact folder names. Removal requires `--yes`. |
| Instance preferences | `instance settings NAME list/get/set/reset` | The list includes defaults. Booleans are true/false; hotkeys: ALT, CTRL, SHIFT, LWIN or RWIN; reduce_pixels is a nonnegative integer. Reset touches one key only. Reads do not migrate legacy fields; updates preserve unknown keys. No raw redirects or configuration dumps. |
| Player options | `instance options NAME [--player ID] list/get/set` | Existing typed options only. Edits apply the same availability, value and concurrency checks as the GUI and retain unrelated lines. No universal reset value is assumed. |
| Instance inventory | `instance assets NAME KIND [--player ID]` | Choose worlds, resource-packs, behavior-packs, skins or screenshots. GDK requires an explicit player directory. |
| Game catalog and store | `game catalog`; `game store show/download/install/launch` | Catalog uses the configured metadata source; the store is the official Windows retail product, not an arbitrary historical instance. WinGet and Windows enforce entitlements. No purchase, interactive sign-in or automatic acceptance of agreements. [Offline downloads](https://learn.microsoft.com/windows/package-manager/winget/download) may require organizational licensing. |
| Resource discovery | `resource search/files/download` | Bedrock CurseForge source. File listing returns the 50 recent files; download can resolve an exact older file ID. Requires distribution permission, an available file and an offered HTTPS URL. Checks size and MD5 when supplied by the source. |
| Resource import | `resource inspect/install` | Local packs and maps; headless install refuses conflicts. Existing `import` opens the GUI. |
| Launcher plugins | `plugin list/inspect` | Metadata, enablement, permissions and package fingerprint; no code execution or automatic approvals. |
| Local export/restore | `world export/backup/restore/import`, `resource export/restore/import`, `instance backup/restore` | [Offline asset backup](BACKUP.en.md), new destinations only. |
| World analysis | `world info/chunks/chunk/block/blocks/entities` | [Offline read-only queries for agents](WORLD.en.md). |
| Game diagnostics | `diagnostics list/show` | Persisted crash history summaries and exit codes, not raw logs, dumps or live cross-process task control. |
| Not exposed here | Account/permission flows, original managed historical game install, cloud sync, mod-loader install, arbitrary plugin actions, interactive map editing and global settings | A command that opens a GUI does not count as headless parity. Store operations require Windows. |

Example:

```powershell
$cli = ".\target\debug\BMCBL.exe"
& $cli instance list --json
& $cli instance settings "26.70" set shortcut_silent_launch false --json
& $cli instance settings "26.70" reset shortcut_silent_launch --json
& $cli resource files 1624543 --json
& $cli resource download 1624543 8832891 --json
& $cli resource inspect "C:\Packs\example.mcpack" --json
& $cli resource install "C:\Packs\example.mcpack" --instance "26.70" --player "PlayerDirectory" --json
& $cli game store install --dry-run --json
```

For these new groups, place `--json` after the group name. Success is a single version-1 envelope on stdout with `ok:true` and `data` (exit 0); command failures go to stderr with `ok:false` and `error` (exit 1), and CLI argument errors exit 2. Read the exit code before accessing the data. Legacy verbs retain their previous success payloads.

Run the isolated Windows smoke suite against a binary: `python scripts/tests/test_cli_contract.py target/debug/BMCBL.exe`. It uses synthetic fixtures and does not launch a game or use the network.


Reference: [LeviLauncher official CLI overview](https://github.com/LiteLDev/LeviLauncher#command-line). Our grouped verbs, `play` alias, explicit instance paths and JSON interface adopt the same script-friendly idea. New BMCBL groups do not prompt for input. BMCBL deliberately uses explicit instance targets rather than changing an implicit persistent default. Instance copying/registration, arbitrary mod operations and other documented LeviLauncher features are not claimed as implemented here. BMCBL additionally exposes structured offline world analysis.