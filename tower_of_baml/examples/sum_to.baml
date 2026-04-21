function SumTo(n: int) -> int {
    let s = 0;
    let i = 1;
    // @invariant: s == (i - 1) * i / 2 && i >= 1 && i <= n + 1
    while i <= n {
        s = s + i;
        i = i + 1;
    }
    return s;
}