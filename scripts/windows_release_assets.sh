# Sourced by publish-release.sh; assets is the primary release upload list.
# Keep user downloads on a non-semver companion tag until old clients disappear:
# those clients accept *any* EXE/MSI/ZIP/7z as the launcher itself.
partition_windows_assets() {
  local dir=$1 tag=$2 channel=$3 path name
  local prefix="BMCBL-windows-x86_64-$tag"
  local zst="BMCBL-x86_64-${tag}.windows.zst"
  local bridge="$prefix.exe"
  portable="$prefix-portable.zip"
  installer="$prefix-setup.exe"
  companion="windows-downloads-${tag//./_}"
  assets=()
  manual=()
  local needed=("$zst" "$portable" "$installer")
  if [[ $channel == stable && $tag == v0.3.0 ]]; then needed+=("$bridge"); fi
  for name in "${needed[@]}"; do
    [[ -s "$dir/$name" && -s "$dir/$name.sha256" ]] || {
      echo "Missing Windows release asset or checksum: $name" >&2; return 1; }
    # Verify the exact basename, not a different file named by the sidecar.
    [[ $(cd "$dir" && sha256sum "$name") == "$(cat "$dir/$name.sha256")" ]] || {
      echo "Invalid release checksum: $name" >&2; return 1; }
  done
  for path in "$dir"/*; do
    [[ -f $path ]] || continue
    name=${path##*/}
    case "$name" in
      "$portable"|"$portable.sha256"|"$installer"|"$installer.sha256") manual+=("$path");;
      "$zst"|"$zst.sha256") assets+=("$path");;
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
      *.exe|*.zip|*.msi|*.7z)
        [[ "$RELEASE_CHANNEL" == stable && "$RELEASE_TAG" == v0.3.0 &&
           "$name" == "BMCBL-windows-x86_64-v0.3.0.exe" ]] || {
          echo "Existing asset on canonical release is unsafe for legacy updaters: $name" >&2
          return 1
        };;
    esac
  done
}
