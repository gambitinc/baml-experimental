"""Arithmetic: two-argument addition."""


def add(x: int, y: int) -> int:
    return x + y


if __name__ == "__main__":
    import sys
    print(add(int(sys.argv[1]), int(sys.argv[2])))
