#!/usr/bin/env bash
# Clones submodules for CI, retrying on failure.
#
# Submodule pins are usually far behind their remote's tip, so a shallow
# `submodule update` has to fetch the pinned commit by hash. On Linux and macOS
# that fetch intermittently fails with "shallow file has changed since we read
# it", and once it has failed in a clone, retrying in that clone fails the same
# way. So each retry first discards the submodules that didn't check out.
#
# Tags are never needed here; not auto-following them avoids a second fetch
# request that rewrites the shallow file.
set -uo pipefail

git submodule sync --recursive

for attempt in 1 2 3; do
  if git -c protocol.version=2 -c remote.origin.tagOpt=--no-tags \
    submodule update --init --force --depth=10 --recursive; then
    exit 0
  fi
  echo "::warning::submodule update failed (attempt $attempt)"
  # A leading '-' or '+' means the submodule isn't checked out at its pin.
  git submodule status --recursive | awk '/^[-+]/ { print $2 }' |
    while read -r path; do
      echo "discarding submodule $path"
      git submodule deinit --force -- "$path" || true
      rm -rf ".git/modules/$path" "$path"
    done
  sleep $((attempt * 10))
done

exit 1
