#!/usr/bin/env python3
"""Read back the exact npm or MCP Registry version described by a manifest."""

import argparse
from http.client import IncompleteRead
import json
from pathlib import Path
import sys
import time
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

# npm has taken about 75 seconds to serve a version it had already accepted.
WAIT_TIMEOUT_SECONDS = 300
WAIT_INTERVAL_SECONDS = 5


def published(channel, manifest):
    name, version = manifest["name"], manifest["version"]
    encoded_name = quote(name, safe="")
    encoded_version = quote(version, safe="")
    if channel == "npm":
        url = f"https://registry.npmjs.org/{encoded_name}/{encoded_version}"
    else:
        url = f"https://registry.modelcontextprotocol.io/v0.1/servers/{encoded_name}/versions/{encoded_version}"
    request = Request(url, headers={"Accept": "application/json", "Cache-Control": "no-cache"})
    try:
        with urlopen(request, timeout=15) as response:
            record = json.load(response)
    except HTTPError as error:
        if error.code == 404:
            return False
        raise

    if channel == "mcp":
        record = record["server"]
        for package in manifest["packages"]:
            if not any(
                all(candidate.get(key) == package[key] for key in ("registryType", "identifier", "version"))
                for candidate in record.get("packages", [])
            ):
                raise ValueError(f"MCP Registry has a different package for {name}@{version}")
    if record.get("name") != name or record.get("version") != version:
        raise ValueError(f"{channel} returned a different record for {name}@{version}")
    return True


def is_transient(error):
    if isinstance(error, HTTPError):
        return error.code == 429 or error.code >= 500
    return True


def wait_until_published(channel, manifest):
    """Poll until the version is served; a mismatched record or other HTTP error fails at once."""
    label = f"{manifest['name']}@{manifest['version']}"
    print(f"Waiting up to {WAIT_TIMEOUT_SECONDS}s for {label} on {channel}", file=sys.stderr, flush=True)
    deadline = time.monotonic() + WAIT_TIMEOUT_SECONDS
    while True:
        try:
            if published(channel, manifest):
                return
            reason = "version not found"
        except (OSError, IncompleteRead) as error:
            if not is_transient(error):
                raise
            reason = str(error)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise ValueError(
                f"{label} is unavailable on {channel} after {WAIT_TIMEOUT_SECONDS}s (last result: {reason})"
            )
        time.sleep(min(WAIT_INTERVAL_SECONDS, remaining))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("channel", choices=("npm", "mcp"))
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--wait", action="store_true", help="Require the published version, allowing time for propagation")
    args = parser.parse_args()
    try:
        manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
        if args.wait:
            wait_until_published(args.channel, manifest)
            print("true")
        else:
            print("true" if published(args.channel, manifest) else "false")
        return 0
    except (KeyError, OSError, ValueError, IncompleteRead) as error:
        print(f"Registry check failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
