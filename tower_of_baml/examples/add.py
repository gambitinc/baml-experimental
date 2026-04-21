"""Phase 1 source: straight-line integer addition."""


def add(x: int, y: int) -> int:
    return x + y


if __name__ == "__main__":
    import sys
    x, y = int(sys.argv[1]), int(sys.argv[2])
    print(add(x, y))
