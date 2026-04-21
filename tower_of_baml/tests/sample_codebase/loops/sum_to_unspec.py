"""Loop WITHOUT @tower-pre / @tower-spec annotations.

city should classify this as `skip: loop_needs_annotations` because we
don't have enough information to build the Hoare-triple obligations.
"""


def sum_to_no_spec(n: int) -> int:
    s = 0
    i = 1
    while i <= n:
        s = s + i
        i = i + 1
    return s
