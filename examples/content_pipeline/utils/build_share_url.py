"""Utility: build a share URL with a slug and tracking token."""


def build_share_url(host: str, slug: str, token: str) -> str:
    return "https://" + host + "/article/" + slug + "?t=" + token


if __name__ == "__main__":
    import sys
    print(build_share_url(sys.argv[1], sys.argv[2], sys.argv[3]))
