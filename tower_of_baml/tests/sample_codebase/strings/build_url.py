"""String: build an authenticated URL."""


def build_url(host: str, path: str, token: str) -> str:
    return "https://" + host + path + "?token=" + token


if __name__ == "__main__":
    import sys
    host, path, token = sys.argv[1], sys.argv[2], sys.argv[3]
    print(build_url(host, path, token))
