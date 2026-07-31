#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 4 ]]; then
  echo "usage: $0 <old-package-dir> <new-package-dir> <external-plugin-dir> <xdg-config-home>" >&2
  exit 2
fi

old_package="$(realpath "$1")"
new_package="$(realpath "$2")"
external_plugins="$(realpath "$3")"
config_home="$(realpath "$4")"
config_file="${config_home}/aardvark/config.toml"

if [[ "$old_package" == "$new_package" ]]; then
  echo "old and new package directories must be distinct versioned installations" >&2
  exit 1
fi
declare -a package_versions=()
declare -a package_digests=()
for package in "$old_package" "$new_package"; do
  package_name="$(basename "$package")"
  if [[ ! "$package_name" =~ ^aardvark-([0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?)-x86_64-unknown-linux-gnu$ ]]; then
    echo "package directory is not versioned: ${package}" >&2
    exit 1
  fi
  expected_version="${BASH_REMATCH[1]}"
  metadata="${package}/release-metadata.txt"
  if [[ ! -f "$metadata" ]]; then
    echo "package release metadata is missing: ${metadata}" >&2
    exit 1
  fi
  metadata_version="$(sed -n 's/^version=//p' "$metadata")"
  metadata_target="$(sed -n 's/^target=//p' "$metadata")"
  metadata_digest="$(sed -n 's/^aardvark_sha256=//p' "$metadata")"
  actual_digest="$(sha256sum "$package/aardvark" | cut -d ' ' -f 1)"
  if [[ "$metadata_version" != "$expected_version" ||
        "$metadata_target" != "x86_64-unknown-linux-gnu" ||
        "$metadata_digest" != "$actual_digest" ]]; then
    echo "package release metadata does not match artifact: ${package}" >&2
    exit 1
  fi
  package_versions+=("$metadata_version")
  package_digests+=("$actual_digest")
done
if [[ "${package_versions[0]}" == "${package_versions[1]}" ]]; then
  echo "old and new packages declare the same release version" >&2
  exit 1
fi
if [[ "${package_digests[0]}" == "${package_digests[1]}" ]]; then
  echo "old and new package executables are byte-identical" >&2
  exit 1
fi
for executable in "$old_package/aardvark" "$new_package/aardvark"; do
  if [[ ! -x "$executable" ]]; then
    echo "package executable is missing or not executable: ${executable}" >&2
    exit 1
  fi
done
if [[ ! -f "$config_file" ]]; then
  echo "rehearsal configuration is missing: ${config_file}" >&2
  exit 1
fi
if ! find "$external_plugins" -mindepth 2 -maxdepth 2 -name plugin.toml -print -quit |
  grep -q .; then
  echo "external plugin directory contains no plugin manifests: ${external_plugins}" >&2
  exit 1
fi

config_before="$(sha256sum "$config_file")"

run_candidate() {
  local phase="$1"
  local package="$2"
  echo "rehearsal: ${phase}: ${package}"
    AARDVARK_PLUGIN_DIR="$external_plugins" \
    XDG_CONFIG_HOME="$config_home" \
    "$package/aardvark" --upgrade-smoke-test
  if [[ "$(sha256sum "$config_file")" != "$config_before" ]]; then
    echo "configuration changed during ${phase}" >&2
    exit 1
  fi
}

run_candidate "baseline" "$old_package"
run_candidate "upgrade" "$new_package"
run_candidate "rollback" "$old_package"
echo "rehearsal: compatible external plugins and configuration survived upgrade and rollback"
