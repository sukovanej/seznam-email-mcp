#!/bin/sh
# Print the body of one version's section of CHANGELOG.md: the lines after
# its "## [VERSION]" heading, up to the next "## " heading, without leading
# or trailing blank lines. Fails when the section is missing or empty.
# Usage: changelog-section.sh VERSION [FILE]
set -eu
version=$1
file=${2:-CHANGELOG.md}
awk -v v="$version" '
  index($0, "## [" v "]") == 1 { found = 1; next }
  found && /^## / { exit }
  found { lines[++n] = $0 }
  END {
    first = 1
    while (first <= n && lines[first] ~ /^[ \t]*$/) first++
    last = n
    while (last >= first && lines[last] ~ /^[ \t]*$/) last--
    if (first > last) exit 1
    for (i = first; i <= last; i++) print lines[i]
  }
' "$file" || {
  echo "error: $file has no notes under '## [$version]'" >&2
  exit 1
}
