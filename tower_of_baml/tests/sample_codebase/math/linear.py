"""Arithmetic: y = m*x + b."""


def linear(m: int, x: int, b: int) -> int:
    return m * x + b


if __name__ == "__main__":
    import sys
    m, x, b = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
    print(linear(m, x, b))
