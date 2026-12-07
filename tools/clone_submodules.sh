#!/usr/bin/env bash
# Clones submodules for CI.
#
# Submodule pins are usually far behind their remote's tip, so a shallow
# `submodule update` has to fetch the pinned commit by hash. On Linux and macOS
# that fetch sometimes fails with "shallow file has changed since we read it",
# and keeps failing on that runner even in a fresh shallow clone. So a submodule
# that fails is re-cloned as a blobless partial clone instead: it has the full
# commit history, so no shallow file is involved, and file contents are only
# downloaded for the checked out commit.
set -uo pipefail

log=$(mktemp)
git submodule sync --recursive

for attempt in 1 2 3; do
  if git -c protocol.version=2 \
    submodule update --init --force --depth=10 --recursive 2>&1 | tee "$log"; then
    exit 0
  fi
  echo "::warning::submodule update failed (attempt $attempt)"
  failed=$(sed -n "s/^fatal: Fetched in submodule path '\(.*\)', but it did not contain .*/\1/p" "$log")
  for path in $failed; do
    echo "re-cloning $path as a partial clone"
    git submodule deinit --force -- "$path" || true
    rm -rf ".git/modules/$path" "$path"
    git -c protocol.version=2 \
      submodule update --init --force --filter=blob:none -- "$path"
  done
  sleep $((attempt * 5))
done

exit 1
