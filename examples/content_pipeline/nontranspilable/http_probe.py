"""Health probe: issue a HEAD request to check if an upstream is alive.

Skipped because the HTTP method is HEAD, not POST — tower's http mode
only recognizes POST-shaped LLM calls.
"""

import http.client


def probe_host(host: str) -> int:
    conn = http.client.HTTPSConnection(host)
    conn.request("HEAD", "/")
    status = conn.getresponse().status
    conn.close()
    return status
