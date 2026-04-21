# city — codebase-scale Python → BAML transpilation

`city` is a Rust CLI that walks a Python codebase, classifies each file
into a `tower` mode, and runs `tower` on every candidate to produce a
mirrored BAML codebase. Files that don't fit any of tower's modes are
copied through verbatim, so the destination is always a complete drop-in
sibling to the source.

## Install

```bash
cd city
cargo build --release
# binary at target/release/city
```

Requires `tower` from the sibling `tower_of_baml/` crate to be built
first (`cd tower_of_baml && cargo build --release`). city auto-discovers
the sibling release binary; override with `--tower-bin` or `$TOWER_BIN`.

## Use

```bash
city <src_dir> <dst_dir> [options]
```

`src_dir` is left untouched. `dst_dir` is created (or extended) with the
transpiled BAML files in the same directory layout, plus a
`.city_report.json` describing what happened to each Python file.

### Options

| Flag | Default | Meaning |
|---|---|---|
| `--tower-bin PATH` | auto-discovered | Override the tower binary path |
| `-k N`, `--candidates N` | `5` | Max LLM candidates per file (passed to tower) |
| `--model NAME` | `sonnet` | Claude model alias (passed to tower) |
| `-v`, `--verbose` | off | Print per-file verdicts |
| `--dry-run` | off | Classify only; don't actually invoke tower or write BAML |

## Classification

city decides what to do with each `.py` file by parsing it with
`rustpython-parser` and matching its top-level function against three
shapes:

| Shape | Mode | Example |
|---|---|---|
| `def f(...) -> int: return <int expr>` | `arithmetic` | `def add(x, y): return x + y` |
| `def f(...) -> str: return <string expr>` | `string` | `def greet(n): return "hi " + n` |
| `def f(...) -> int: <inits> + while + return` (with `@tower-pre` and `@tower-spec` in the docstring) | `loop` | see below |
| anything else | `skip` | classes, I/O, multiple statements, missing annotations |

**Loop annotations.** Loop-mode requires both a precondition and a spec
(the closed-form value the return must equal on loop exit). city reads
them from the function's docstring:

```python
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
```

Without both annotations city skips the file with reason
`loop_needs_@tower-pre_and_@tower-spec_in_docstring` rather than
guessing.

## Sample run

The repo includes a small fixture codebase at
`../tower_of_baml/tests/sample_codebase/`. Run city on it:

```bash
./target/release/city \
    ../tower_of_baml/tests/sample_codebase \
    /tmp/sample_baml -v
```

Expected output (your timings will vary, but every candidate should
verify on attempt 1):

```
[run] math/add.py → arithmetic (add)
  ✓ math/add.py
[run] math/double.py → arithmetic (double)
  ✓ math/double.py
[run] math/linear.py → arithmetic (linear)
  ✓ math/linear.py
[run] strings/greet.py → string (greet)
  ✓ strings/greet.py
[run] strings/build_url.py → string (build_url)
  ✓ strings/build_url.py
[run] loops/sum_to.py → loop (sum_to)
  ✓ loops/sum_to.py
[skip] loops/sum_to_unspec.py: loop_needs_@tower-pre_and_@tower-spec_in_docstring
[skip] skip_these/with_class.py: no_top_level_function
[skip] skip_these/empty.py: no_top_level_function
[skip] skip_these/with_io.py: unrecognized_function_shape

=== city summary ===
python files:   10
  arithmetic:   3 ok / 0 fail
  string:       2 ok / 0 fail
  loop:         1 ok / 0 fail
  skipped:      4
non-py copied:  1
```

The destination is a self-contained BAML project — `baml-cli run --from
/tmp/sample_baml --list` shows all six functions registered and
runnable on the Bex engine.

## What the report looks like

`<dst>/.city_report.json` captures every file's classification and what
happened to it:

```json
{
  "src": "...",
  "dst": "...",
  "tower_bin": "...",
  "summary": { "total_py_files": 10, "arithmetic_ok": 3, ... },
  "files": [
    { "path": "math/add.py",        "classification": "arithmetic",
      "detail": "/tmp/.../math/add.baml", "func_name": "add" },
    { "path": "loops/sum_to.py",    "classification": "loop",
      "detail": "/tmp/.../loops/sum_to.baml", "func_name": "sum_to",
      "pre": "n >= 0", "spec": "n*(n+1)/2" },
    { "path": "skip_these/with_io.py", "classification": "skip",
      "detail": "unrecognized_function_shape" },
    ...
  ]
}
```

This is the document you read after a city run to see what was
transpiled, what was skipped (and why), and where the BAML went.

## Layout

```
city/
├── README.md            # this file
├── Cargo.toml
└── src/
    ├── main.rs          # clap CLI, walk + dispatch + reporting
    ├── classify.rs      # Python AST → Mode2 (Arithmetic | Loop | String | Skip)
    └── runner.rs        # tower subprocess wrapper + binary auto-discovery
```

## Methodology note

city is glue: every per-file correctness guarantee comes from `tower`.
city's job is to figure out *which* tower mode each file is a candidate
for, and to apply tower uniformly across a tree. If a tower run rejects
a candidate (counterexample, compile failure, no usable invariant), the
file is recorded with that verdict and city moves on.
