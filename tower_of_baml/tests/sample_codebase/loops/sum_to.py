"""Loop: sum 1..n.

Loop-mode transpilation needs a precondition and a specification of the
return value. city reads these from docstring annotations:

    @tower-pre:  <boolean Z3 expression over the parameters + locals>
    @tower-spec: <Z3 expression the return value must equal on loop exit>

Without both annotations, city skips loop-shaped files.
"""


def sum_to(n: int) -> int:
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
    print(sum_to(int(sys.argv[1])))
