"""Should be skipped: function body performs I/O, not a pure expression."""

import http.client


def fetch_status(host: str) -> int:
    conn = http.client.HTTPSConnection(host)
    conn.request("HEAD", "/")
    status = conn.getresponse().status
    conn.close()
    return status
