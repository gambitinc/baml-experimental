"""Utility: count integer matches via a while loop.

This is the loop-mode test case. city reads @tower-pre and @tower-spec
from the docstring to discharge the three Hoare triples.
"""


def tally_matches(n: int) -> int:
    """
    @tower-pre: n >= 0
    @tower-spec: n*(n+1)/2
    """
    s = 0
    i = 1
    while i <= n:
        s = s + i
        i = i + 1
    return s


if __name__ == "__main__":
    import sys
    print(tally_matches(int(sys.argv[1])))
