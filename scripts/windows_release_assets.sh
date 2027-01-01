# Sourced by publish-release.sh; assets is the primary release upload list.
# Keep user downloads on a non-semver companion tag until old clients disappear:
# those clients accept *any* EXE/MSI/ZIP/7z as the launcher itself.
partition_windows_assets() {
  local dir=$1 tag=$2 channel=$3 path name
  local prefix="BMCBL-windows-x86_64-$tag"
  local zst="BMCBL-x86_64-${tag}.windows.x64.zst"
  local legacy="BMCBL-x86_64-${tag}.windows.zst"
  local arm_zst="BMCBL-aarch64-${tag}.windows.arm64.zst"
  local bridge="$prefix.exe"
  portable="$prefix-portable.zip"
  installer="$prefix-setup.exe"
  arm_portable="BMCBL-windows-aarch64-$tag-portable.zip"
  arm_installer="BMCBL-windows-aarch64-$tag-setup.exe"
  companion="windows-downloads-${tag//./_}"
  assets=()
  manual=()
  # Verify exact names, sidecars, decompressed PE machine and ZIP payload
  # for BOTH architectures before any upload.
  legacy_enabled=''
  legacy_enabled=$("${BMCBL_RELEASE_PYTHON:-python3}" "$(dirname "${BASH_SOURCE[0]}")/verify_windows_release.py" "$dir" "$tag" "$channel") || return 1
  [[ $legacy_enabled == 0 || $legacy_enabled == 1 ]] || return 1
  for path in "$dir"/*; do
    [[ -f $path ]] || continue
    name=${path##*/}
    case "$name" in
      "$portable"|"$portable.sha256"|"$installer"|"$installer.sha256"|"$arm_portable"|"$arm_portable.sha256"|"$arm_installer"|"$arm_installer.sha256") manual+=("$path");;
      "$zst"|"$zst.sha256"|"$arm_zst"|"$arm_zst.sha256") assets+=("$path");;
      "$legacy"|"$legacy.sha256")
        [[ $legacy_enabled == 1 ]] || { echo "Unexpected disabled x64 compatibility alias: $name" >&2; return 1; }
        assets+=("$path");;
      "$bridge"|"$bridge.sha256")
        [[ $tag == v0.3.0 && $channel == stable ]] || { echo "Unexpected migration EXE" >&2; return 1; }
        assets+=("$path");;
      "BMCBL-linux-x86_64-${tag}.deb"|"BMCBL-linux-x86_64-${tag}.rpm"|"BMCBL-linux-x86_64-${tag}.flatpak"|"BMCBL-linux-x86_64-${tag}.AppImage"|"BMCBL-linux-x86_64-${tag}.sha256") assets+=("$path");;
      *) echo "Unexpected file in release upload: $name" >&2; return 1;;
    esac
  done
}

ensure_legacy_safe_assets() {
  local name
  while IFS= read -r name; do
    case "${name,,}" in
      *.windows.zst|*.windows.zst.sha256)
        [[ $legacy_enabled == 1 ]] || {
          echo "Existing disabled compatibility alias on canonical release: $name" >&2
          return 1
        };;
      *.exe|*.zip|*.msi|*.7z)
        [[ "$RELEASE_CHANNEL" == stable && "$RELEASE_TAG" == v0.3.0 &&
           "$name" == "BMCBL-windows-x86_64-v0.3.0.exe" ]] || {
          echo "Existing asset on canonical release is unsafe for legacy updaters: $name" >&2
          return 1
        };;
    esac
  done
}
