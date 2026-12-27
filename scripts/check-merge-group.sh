#!/usr/bin/env bash
# Stops a merge group's job when the queue has dropped the group.
#
# The queue deletes a group's branch when a pull request ahead of it fails or
# leaves, but GitHub doesn't cancel the group's jobs, and a job that starts
# later still checks out its commit. A live group always has its branch, so a
# missing branch fails the job and frees the runner. A failed lookup lets the
# job go on.
set -uo pipefail

ref=${GITHUB_REF:?}
git ls-remote --exit-code "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY.git" "$ref" > /dev/null
status=$?
if [[ $status -eq 2 ]]; then
  echo "::error::The merge queue dropped this group ($ref is gone), so its checks no longer count."
  exit 1
elif [[ $status -ne 0 ]]; then
  echo "::warning::Couldn't look up $ref, so the job goes on."
fi
