#!/usr/bin/env bash
set -euo pipefail

asset_dir="${1:?asset directory is required}"
source "$(dirname "$0")/windows_release_assets.sh"
partition_windows_assets "$asset_dir" "$RELEASE_TAG" "$RELEASE_CHANNEL"
python3 "$(dirname "$0")/verify_linux_release.py" "$asset_dir" "$RELEASE_TAG" "$RELEASE_CHANNEL"

# Refuse to update a release containing unrelated or unsafe legacy assets.
if gh release view "$RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json assets --jq '.assets[].name' > "$RUNNER_TEMP/existing-release-assets"; then
  ensure_legacy_safe_assets < "$RUNNER_TEMP/existing-release-assets"
fi
target_commit="$(git rev-parse "${RELEASE_REF}^{commit}")"
companion_notes="Windows manual downloads for [$RELEASE_TAG](https://github.com/$GITHUB_REPOSITORY/releases/tag/$RELEASE_TAG). The portable ZIP contains BMCBL.exe; Setup installs for the current user and lets you choose a folder. Windows ARM64 builds are experimental: cross-compiled and statically validated, not verified on ARM64 hardware."
if gh release view "$companion" --repo "$GITHUB_REPOSITORY" >/dev/null 2>&1; then
  gh release upload "$companion" "${manual[@]}" --repo "$GITHUB_REPOSITORY" --clobber
  gh release edit "$companion" --repo "$GITHUB_REPOSITORY" --prerelease --latest=false --notes "$companion_notes"
else
  gh release create "$companion" "${manual[@]}" --repo "$GITHUB_REPOSITORY" --target "$target_commit" \
    --title "Windows downloads · $RELEASE_TAG" --prerelease --latest=false --notes "$companion_notes"
fi
manual_base="https://github.com/$GITHUB_REPOSITORY/releases/download/$companion"

notes="$RUNNER_TEMP/release-notes.md"
if [[ "$RELEASE_CHANNEL" == "nightly" ]]; then
  cat > "$notes" <<'EOF'
This is an automated nightly pre-release build for Windows and Linux.

Linux artifacts include DEB, RPM, AppImage and Flatpak packages. Nightly builds may be unstable and are intended for testing.

EOF
else
  cat > "$notes" <<'EOF'
Stable BMCBL release for Windows and Linux.

Linux artifacts include DEB, RPM, AppImage and Flatpak packages.

EOF
fi

{
  printf '\n**Windows:** [Portable ZIP](%s/%s) · [Installer (choose a folder)](%s/%s)\n' "$manual_base" "$portable" "$manual_base" "$installer"
  printf '\n**Windows ARM64 (experimental):** [Portable ZIP](%s/%s) · [Installer (choose a folder)](%s/%s)\n' "$manual_base" "$arm_portable" "$manual_base" "$arm_installer"
  printf 'ARM64 has passed cross-compilation and package validation only; native hardware and game compatibility are not verified.\n'
  printf 'The .windows.x64.zst and .windows.arm64.zst files are architecture-specific updates.\n'
  if [[ $legacy_enabled == 1 ]]; then
    printf 'The legacy x64 .windows.zst alias is byte-identical to .windows.x64.zst for v0.3.0 clients. Older launchers without zstd support can upgrade manually with the x64 ZIP.\n'
  else
    printf 'Older x64 launchers without the architecture-specific update naming must upgrade manually with the x64 ZIP.\n'
  fi
  printf '\n## Changes\n'
} >> "$notes"

stable_base="$(git tag --list 'v*' --sort=-version:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | grep -Fxv "$RELEASE_TAG" | head -n 1 || true)"
previous="$stable_base"

# Previous nightly releases and their tags are deleted by cleanup. A separate
# moving baseline tag preserves the actual last-published commit between runs.
if [[ "$RELEASE_CHANNEL" == "nightly" ]]; then
  if git ls-remote --exit-code --refs origin refs/tags/bmcbl-nightly-baseline >/dev/null 2>&1; then
    git fetch --force origin '+refs/tags/bmcbl-nightly-baseline:refs/tags/bmcbl-nightly-baseline'
    previous="bmcbl-nightly-baseline"
  else
    previous="$(git tag --list 'v*-nightly.*' --sort=-creatordate | grep -Fxv "$RELEASE_TAG" | head -n 1 || true)"
    if [[ -z "$previous" ]]; then previous="$stable_base"; fi
  fi
fi

if [[ -n "$previous" ]]; then
  python3 scripts/release_notes.py --format release --since "$previous" --until "$RELEASE_REF" --repo "$GITHUB_REPOSITORY" >> "$notes"
else
  python3 scripts/release_notes.py --format release --until "$RELEASE_REF" --repo "$GITHUB_REPOSITORY" >> "$notes"
fi

if gh release view "$RELEASE_TAG" --repo "$GITHUB_REPOSITORY" >/dev/null 2>&1; then
  gh release upload "$RELEASE_TAG" "${assets[@]}" --repo "$GITHUB_REPOSITORY" --clobber
  edit_args=("$RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --title "$RELEASE_TITLE" --notes-file "$notes")
  if [[ "$RELEASE_PRERELEASE" == "true" ]]; then
    edit_args+=(--prerelease)
  else
    edit_args+=(--latest)
  fi
  gh release edit "${edit_args[@]}"
else
  create_args=("$RELEASE_TAG" "${assets[@]}" --repo "$GITHUB_REPOSITORY" --title "$RELEASE_TITLE" --notes-file "$notes")
  if [[ "$RELEASE_PRERELEASE" == "true" ]]; then
    target_commit="$(git rev-parse "${RELEASE_REF}^{commit}" 2>/dev/null || git rev-parse "$RELEASE_REF" 2>/dev/null || echo "$RELEASE_REF")"
    create_args+=(--target "$target_commit" --prerelease)
  else
    create_args+=(--verify-tag --latest)
  fi
  gh release create "${create_args[@]}"
fi

# Advance only after publishing successfully; the tag is not a v* release tag.
if [[ "$RELEASE_CHANNEL" == "nightly" ]]; then
  git tag -f bmcbl-nightly-baseline "$RELEASE_REF"
  git push --force origin refs/tags/bmcbl-nightly-baseline
fi

if [[ "$CLEANUP_OLD_NIGHTLIES" == "true" ]]; then
  mapfile -t old_tags < <(
    gh release list --repo "$GITHUB_REPOSITORY" --limit 100 \
      --json tagName,isPrerelease \
      --jq '.[] | select(.isPrerelease == true) | .tagName' \
      | grep -- '-nightly\.' | grep -Fxv "$RELEASE_TAG" || true
  )
  for tag in "${old_tags[@]}"; do
    [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{8}\.[0-9]+$ ]] || continue
    old_companion="windows-downloads-${tag//./_}"
    if gh release view "$old_companion" --repo "$GITHUB_REPOSITORY" >/dev/null 2>&1; then
      gh release delete "$old_companion" --repo "$GITHUB_REPOSITORY" --yes --cleanup-tag
    fi
    gh release delete "$tag" --repo "$GITHUB_REPOSITORY" --yes --cleanup-tag || \
      git push origin --delete "$tag" || true
  done
fi
