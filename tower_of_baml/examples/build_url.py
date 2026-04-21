"""Phase 3 source: build an authenticated URL via string concatenation.

The transpiler's job is to emit BAML that constructs the byte-identical
string for every possible (host, path, token) triple. Z3's theory of
strings proves equivalence for all inputs — not just the ones we spot
test.
"""


def build_url(host: str, path: str, token: str) -> str:
    return "https://" + host + path + "?token=" + token


if __name__ == "__main__":
    import sys
    host, path, token = sys.argv[1], sys.argv[2], sys.argv[3]
    print(build_url(host, path, token))
