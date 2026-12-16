#!/usr/bin/env python3
"""Opt-in real-provider smoke; SOURCE_URL and YANDEX_MUSIC_TOKEN stay in environment."""
import os
import urllib.error
import urllib.parse
import urllib.request

if os.environ.get("VOLNA_RANGE_SMOKE") != "1":
    raise SystemExit("Set VOLNA_RANGE_SMOKE=1 to enable real upstream requests.")

endpoint = os.environ.get("VOLNA_URL", "http://127.0.0.1:8080")
source = os.environ["SOURCE_URL"]
token = os.environ["YANDEX_MUSIC_TOKEN"]
url = endpoint.rstrip("/") + "/api/v1/stream?" + urllib.parse.urlencode({"url": source})


def fetch(range_value, validator=None):
    headers = {"Range": range_value, "X-Yandex-Music-Token": token}
    if validator:
        headers["If-Range"] = validator
    try:
        response = urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=60)
    except urllib.error.URLError:
        raise SystemExit("Smoke request failed; check server diagnostics (secrets omitted).") from None
    with response:
        assert response.status == 206, "Provider did not return a verified partial body."
        assert response.headers["Accept-Ranges"] == "bytes"
        content_range = response.headers["Content-Range"]
        length = int(response.headers["Content-Length"])
        assert length <= 2048, "Unexpected partial body size."
        body = response.read(2049)
        assert len(body) == length
        return content_range, response.headers.get("ETag"), body


first_range, etag, first = fetch("bytes=0-2047")
assert etag and not etag.startswith("W/"), "Safe resume smoke requires a strong ETag."
total = int(first_range.split("/")[1])
assert total > 2048, "Choose a representation longer than the smoke prefix."
middle = min(1024 * 1024, total - 1024)
middle_range, resumed_etag, resumed = fetch(f"bytes={middle}-{middle + 511}", etag)
assert resumed_etag == etag
assert middle_range == f"bytes {middle}-{middle + 511}/{total}"
repeat_range, repeat_etag, repeated = fetch(f"bytes={middle}-{middle + 511}", etag)
assert (repeat_range, repeat_etag, repeated) == (middle_range, resumed_etag, resumed)
print("Verified bounded prefix and repeatable middle-range reopen with the same strong ETag.")
