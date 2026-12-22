#!/usr/bin/env bash
# Prints the version that comes after the newest release.
#
# The title of the merged pull request decides which number goes up:
#   "feat: ..."                a new feature, 1.2.3 to 1.3.0
#   "feat!: ..." or "fix!: ..." something old stops working, 1.2.3 to 2.0.0
#   anything else              1.2.3 to 1.2.4
#
# Usage: next_version.sh "<title>"
set -euo pipefail
title=${1:-}
newest=$(git tag --list 'v[0-9]*' --sort=-version:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | head -n 1 || true)
if [[ -z $newest ]]; then
  echo "0.1.0"
  exit
fi
IFS=. read -r major minor patch <<< "${newest#v}"
breaking='^[a-zA-Z]+(\([^)]*\))?!:'
feature='^feat(\([^)]*\))?:'
shopt -s nocasematch
if [[ $title =~ $breaking ]]; then
  # Before 1.0.0 anything may change, so the middle number is enough.
  if ((major == 0)); then echo "0.$((minor + 1)).0"; else echo "$((major + 1)).0.0"; fi
elif [[ $title =~ $feature ]]; then
  echo "$major.$((minor + 1)).0"
else
  echo "$major.$minor.$((patch + 1))"
fi
