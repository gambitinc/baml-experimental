"""Arithmetic: double a number."""


def double(x: int) -> int:
    return x * 2


if __name__ == "__main__":
    import sys
    print(double(int(sys.argv[1])))
