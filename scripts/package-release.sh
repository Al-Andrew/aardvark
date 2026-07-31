#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: $0 <output-directory>" >&2
  exit 2
fi

package_id="$(cargo pkgid -p aardvark)"
version="${package_id##*#}"
version="${version##*@}"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?$ ]]; then
  echo "could not derive the aardvark package version from Cargo package ID: ${package_id}" >&2
  exit 1
fi

output_directory="$1"
package_name="aardvark-${version}-x86_64-unknown-linux-gnu"
package_root="${output_directory}/${package_name}"
archive="${output_directory}/${package_name}.tar.gz"
checksum="${archive}.sha256"

mkdir -p "$output_directory"
for output in "$package_root" "$archive" "$checksum"; do
  if [[ -e "$output" || -L "$output" ]]; then
    echo "refusing to reuse existing release output: ${output}" >&2
    exit 1
  fi
done

if ! mkdir "$package_root"; then
  echo "could not create clean package root: ${package_root}" >&2
  exit 1
fi

mkdir "$package_root/plugins" "$package_root/docs"
install -m 0755 target/release/aardvark "$package_root/aardvark"
aardvark_sha256="$(sha256sum "$package_root/aardvark" | cut -d ' ' -f 1)"
{
  echo "version=${version}"
  echo "target=x86_64-unknown-linux-gnu"
  echo "aardvark_sha256=${aardvark_sha256}"
} > "$package_root/release-metadata.txt"

for plugin in archive ftp smb; do
  plugin_root="$package_root/plugins/org.aardvark.${plugin}"
  mkdir -p "$plugin_root"
  install -m 0644 "plugins/${plugin}/plugin.toml" "$plugin_root/plugin.toml"
  install -m 0755 \
    "target/release/libaardvark_${plugin}_plugin.so" \
    "$plugin_root/libaardvark_${plugin}_plugin.so"
done

install -m 0644 docs/installation.md "$package_root/docs/installation.md"
install -m 0644 docs/releasing.md "$package_root/docs/releasing.md"
install -m 0644 docs/native-plugins.md "$package_root/docs/native-plugins.md"
install -m 0644 docs/ftp-ftps.md "$package_root/docs/ftp-ftps.md"
install -m 0644 docs/smb-qualification.md "$package_root/docs/smb-qualification.md"
install -m 0644 sdk/include/aardvark_plugin_v0.h "$package_root/docs/aardvark_plugin_v0.h"

"$package_root/aardvark" --package-smoke-test
tar -C "$output_directory" -czf "$archive" "$package_name"
(
  cd "$output_directory"
  sha256sum "${package_name}.tar.gz" > "${package_name}.tar.gz.sha256"
)
