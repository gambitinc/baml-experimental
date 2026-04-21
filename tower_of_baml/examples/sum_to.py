"""Phase 2 source: sum from 1 to n, implemented with a while loop.

The while form (rather than a direct `sum(range(1, n+1))`) is deliberate:
the transpiler's job is to produce BAML with a matching loop, and the
verifier's job is to discharge the three loop-invariant obligations
(initialization, preservation, post-condition) from the LLMLift paper.
"""


def sum_to(n: int) -> int:
    s = 0
    i = 1
    while i <= n:
        s = s + i
        i = i + 1
    return s


if __name__ == "__main__":
    import sys
    print(sum_to(int(sys.argv[1])))
