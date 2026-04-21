"""String: compose a greeting."""


def greet(name: str, punctuation: str) -> str:
    return "Hello, " + name + punctuation


if __name__ == "__main__":
    import sys
    print(greet(sys.argv[1], sys.argv[2]))
