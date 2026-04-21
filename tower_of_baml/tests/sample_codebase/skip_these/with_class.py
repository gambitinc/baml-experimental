"""Should be skipped: module defines a class, not a top-level function."""


class Counter:
    def __init__(self) -> None:
        self.n = 0

    def inc(self) -> None:
        self.n += 1
