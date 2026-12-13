#!/usr/bin/env python3
"""Restore tracked files' mtime to their last Git commit timestamp for Cargo cache reuse."""

import os
import subprocess


def main() -> None:
    tracked = set(
        subprocess.check_output(["git", "ls-files", "-z"])
        .decode("utf-8", errors="surrogateescape")
        .split("\0")
    )
    tracked.discard("")
    if not tracked:
        return

    data = subprocess.check_output(["git", "log", "--format=COMMIT:%ct", "--name-only", "-z"])
    current_ts: int | None = None
    for token in data.split(b"\0"):
        if not token:
            continue
        if token.startswith(b"COMMIT:"):
            ts_bytes = token[7:].splitlines()[0]
            current_ts = int(ts_bytes)
            continue
        if current_ts is None:
            continue
        path = token.lstrip(b"\r\n").decode("utf-8", errors="surrogateescape")
        if path in tracked:
            os.utime(path, (current_ts, current_ts))
            tracked.remove(path)
            if not tracked:
                break


if __name__ == "__main__":
    main()
