# City — Architecture

> **Audience:** Anyone extending `city`, debugging a classification, or
> understanding how city orchestrates `tower` over a codebase.
>
> **Scope:** The `city` Rust binary in `baml-experimental/city/`. For the
> verification machinery city orchestrates, see
> `tower_of_baml/docs/ARCHITECTURE.md`.

---

## 1. What city does

Given a Python source tree and a fresh destination directory, city:

1. Walks the source recursively.
2. For each `.py` file, parses it with `rustpython-parser` and decides
   which `tower` mode (if any) it's a candidate for.
3. For each candidate, shells out to `tower` with the right flags. Mirrors
   the result into the destination tree.
4. Copies non-Python files and skipped Python files through verbatim so
   the destination is a complete drop-in alongside the source.
5. Writes `<dst>/.city_report.json` summarizing every file's outcome.

The original source directory is never modified. city is read-only over
the source.

## 2. High-level pipeline

```
   user CLI
      │
      ▼
  WalkDir(src) ───► every entry, depth-first
      │
      ▼
  is .py ?  ──► no  → cp to <dst>/<rel>          (copied_as_is++)
      │
      ▼ yes
  classify(source) ──► Mode2 enum
      │
      ├─ Skip { reason }   → cp source to <dst>/<rel>, record reason   (skipped++)
      │
      ├─ Arithmetic { fn } ┐
      ├─ String     { fn } ├─► invoke_tower(...) ──► success?
      └─ Loop { fn, pre, spec } ┘                    │
                                                     ├─ true  → write .baml, ok++
                                                     └─ false → record stderr, fail++
      │
      ▼
  write <dst>/.city_report.json
  print summary
```

Stages ordered by cost: filesystem walk → AST classify (microseconds) →
tower invocation (LLM call + Z3, several seconds). Cheap rejection up
front; expensive work only on candidates.

## 3. Module layout

```
src/
├── main.rs       clap CLI, walk + dispatch + report writer + summary printer
├── classify.rs   Python source → Mode2 (Arithmetic | Loop | String | Http | Skip)
└── runner.rs     Tower subprocess wrapper + binary auto-discovery
```

That's it — three files. city is intentionally thin glue; everything
correctness-critical lives in tower and Z3.

## 4. The classifier (classify.rs)

The classifier consumes a Python source string and returns a `Mode2`
enum. It does not invoke any LLM, run any code, or touch the network.

### 4.1 The `Mode2` enum

```rust
pub enum Mode2 {
    Arithmetic { func_name: String },
    Loop       { func_name: String, pre: String, spec: String },
    String     { func_name: String },
    Http       { func_name: String },
    Skip       { reason: String },
}
```

`reason` on `Skip` is the verbatim string written to the report and
shown in `-v` output. The four reasons in current use are:

- `parse_error: <msg>`
- `not_a_module`
- `no_top_level_function`
- `loop_needs_@tower-pre_and_@tower-spec_in_docstring`
- `unrecognized_function_shape`
- `return type \`int\` but body contains string literals`
- `int return but unsupported expression shape`
- `unsupported return type \`bool\``  /  `\`float\``
- `could not infer arithmetic vs string from body`

Adding a reason is just a string change — but try to keep them
machine-readable (snake-case-ish, no punctuation in the middle) so
downstream consumers of `.city_report.json` can grep them.

### 4.2 Classification algorithm

Pseudocode of the steps in `classify::classify`:

```
parse Python with rustpython-parser
if parse fails: Skip(parse_error)

find first top-level FunctionDef
if none: Skip(no_top_level_function)

extract docstring; look for @tower-pre and @tower-spec annotations
strip leading docstring stmt from the body for shape analysis

if body is exactly [Return(<expr>)]:
    inspect <expr> + return-type annotation:
        return type str          → String
        return type int + only int ops → Arithmetic
        return type int + has string literal → Skip(int return but body has strings)
        return type bool/float   → Skip(unsupported return type)
        no return type, body has string literals → String
        no return type, only int ops → Arithmetic
        otherwise → Skip(could not infer)

if body contains http.client.HTTPSConnection(...) AND .request("POST", ...)
   AND the function has exactly one `str`-typed parameter:
    → Http {func_name}
    (matched BEFORE loop shape — a POST call that happens inside a
     one-iteration loop shouldn't be misrouted to loop mode.)

if body has a `while` loop AND ends with a Return:
    if @tower-pre AND @tower-spec present in docstring → Loop {pre, spec}
    else → Skip(loop_needs_annotations)

otherwise → Skip(unrecognized_function_shape)
```

The whole thing is a single AST pass with four helpers
(`expr_contains_string`, `expr_uses_only_int_ops`, `has_http_shape`,
`params_are_single_string`) that walk the
return expression looking for diagnostic features.

### 4.3 Why so conservative?

city errs heavily on the side of skipping rather than producing wrong
classifications. A misclassified file would be sent to the wrong tower
mode, which would either fail at Z3 (expensive false negative) or worse,
verify against the wrong specification.

The four non-skip shapes city claims to handle correspond exactly to
tower's four modes (arithmetic, loop, string, http). Anything outside
those shapes is unhandled — not "probably handled but might fail" — so
we mark it skipped with a specific reason and move on.

When tower grows additional modes, city's classifier needs new branches
in the algorithm above. Adding a branch is mechanical:

1. Add a variant to `Mode2`.
2. Detect it in `classify`.
3. Add a `match` arm in `main.rs` that calls `run_one(..., "<new_mode>", ...)`.
4. Add a counter field to `Summary` and a `bump` arm.

### 4.4 HTTP shape detection

The http branch is the one non-obvious case worth calling out. We look
for two specific calls anywhere in the function body:

- `http.client.HTTPSConnection(...)` (or shorter paths — we accept
  `client.HTTPSConnection` and bare `HTTPSConnection` if the user did
  `from http.client import HTTPSConnection`)
- `<conn>.request("POST", ...)` — the method string must be `"POST"`;
  `GET` / `HEAD` / other methods don't currently match

…AND the function must have exactly one parameter annotated as `str`.
This mirrors tower's http-mode assumption (single string-typed input,
used as the user-message body). Functions with richer signatures skip
for now.

Detection is done by a generic AST walker in `classify.rs`
(`walk_stmt` + `walk_expr`) that descends into every `Call` node and
inspects the function target via `call_path_ends_with`. Order matters:
the http branch must run BEFORE the loop branch, otherwise a classifier
that sees `while` + POST could route an http function to loop mode and
fail verification.

## 5. The runner (runner.rs)

`invoke_tower` builds a `std::process::Command` for tower, captures
stdout + stderr + status, and returns a `TowerOutcome`. Nothing fancy.

### 5.1 Tower binary discovery

`resolve_tower_bin(explicit)` follows a four-step lookup:

1. **Explicit `--tower-bin <path>`** — wins if provided.
2. **`$TOWER_BIN`** — handy in CI / scripts.
3. **Sibling release build** — `../tower_of_baml/target/release/tower`,
   relative to city's own binary location. This is the common dev case:
   `cargo build --release` both crates and city auto-finds tower.
4. **`tower` on PATH** — last-resort fallback for installed binaries.

The discovery is best-effort: if the chosen path doesn't exist,
`invoke_tower` will still try to spawn it and surface the OS error.
We don't fail eagerly because PATH-resolved binaries can't be checked
for existence with `Path::exists` reliably.

## 6. Walk + dispatch (main.rs)

The main loop in `main()`:

```rust
for entry in WalkDir::new(&src) {
    if directory: mirror into dst, continue
    if not .py:    copy into dst, copied_as_is++, continue
    let mode = classify(read(file))
    match mode {
        Skip(r)        => copy through, skipped++
        Arithmetic{fn} => run_one(... "arithmetic" ...)
        String{fn}     => run_one(... "string" ...)
        Loop{fn,pre,spec} => run_one(... "loop", pre, spec ...)
    }
}
```

`run_one` is a thin wrapper that:

1. In `--dry-run` mode, records the planned action without invoking
   tower. (Useful to preview a city run before committing API spend.)
2. Otherwise calls `invoke_tower`, captures the outcome, and writes a
   `FileReport` entry into the running `RunReport`.

Tower's success path writes the BAML to `<dst>/<rel>.baml`. city does
not re-read or re-validate that file — tower has already proven it
equivalent. city's job ends at "the file exists at the right path."

## 7. Reporting

Two outputs:

### 7.1 `<dst>/.city_report.json`

A `RunReport` struct serialized via serde:

```json
{
  "src": "/path/to/src",
  "dst": "/path/to/dst",
  "tower_bin": "/path/to/tower",
  "summary": {
    "total_py_files": 11,
    "arithmetic_ok":  3, "arithmetic_fail": 0,
    "string_ok":      2, "string_fail":     0,
    "loop_ok":        1, "loop_fail":       0,
    "http_ok":        1, "http_fail":       0,
    "skipped":        4,
    "copied_as_is":   1
  },
  "files": [
    { "path": "math/add.py", "classification": "arithmetic",
      "detail": "/dst/math/add.baml", "func_name": "add" },
    { "path": "loops/sum_to.py", "classification": "loop",
      "detail": "...", "func_name": "sum_to",
      "pre": "n >= 0", "spec": "n*(n+1)/2" },
    { "path": "agents/classify_sentiment.py", "classification": "http",
      "detail": "/dst/agents/classify_sentiment.baml",
      "func_name": "classify_sentiment" },
    { "path": "skip_these/with_io.py", "classification": "skip",
      "detail": "unrecognized_function_shape" },
    ...
  ]
}
```

This is the canonical artifact. Any tool downstream of city should
consume `.city_report.json` rather than re-classifying or re-walking.

### 7.2 Stdout summary

A short human-readable table printed by `print_summary` after the run.
Same numbers as `summary` in the report, formatted for terminal output.
Per-file verdicts only printed under `-v`.

## 8. Error model

city does not abort on per-file failures. A tower invocation can fail
for many reasons (LLM error, compile failure, SMT counterexample,
parse error in candidate), and city records every failure in the
report and keeps going. A run "succeeds" iff:

- The source dir was readable.
- The destination dir was writable.
- Every file was either transpiled, skipped, or copied — i.e. no
  unhandled exception during walk + dispatch.

A run that successfully transpiled zero out of ten candidate files
still exits 0. The report tells you what happened; the exit code only
flags hard errors (filesystem, walker errors, can't reach tower).

This is deliberate: city's value is in being a reliable batch tool that
doesn't bail on the first failure. Look at the report.

## 9. Extending city

### Adding a new tower mode (the next likely change)

Steps, in order:

1. Add a variant to `Mode2` in `classify.rs`.
2. Teach `classify::classify` how to recognize the new shape. Add
   features to the AST walker as needed (e.g. detecting `http.client`
   imports, recognizing dict literals, etc.).
3. Add a `match` arm in `main()` that calls `run_one(..., "<new_mode>", ...)`
   with whatever extra arguments tower needs.
4. Extend `Summary` with `<mode>_ok` / `<mode>_fail` counters and the
   matching `bump` arm.
5. Extend the per-file `FileReport` if the new mode has its own
   metadata to record (analogous to `pre` / `spec` for loops).
6. Add at least one test fixture under
   `tower_of_baml/tests/sample_codebase/` that exercises the new mode.

### Adding new classification reasons

Pure string change. Update the table in §4.1 and the corresponding
`Skip { reason: ... }` site in `classify.rs`.

### Linking against tower as a library

Currently city shells out to tower. If tower exposes its
`prove_equivalent` functions as a library API, city could link directly
and skip the subprocess overhead. Tradeoff: tighter version coupling
(both crates would need to track the same z3-solver / rustpython-parser
versions), but better error fidelity and faster batch runs.

The shape would be:

```toml
# city/Cargo.toml
tower_of_baml = { path = "../tower_of_baml" }
```

…then call `tower_of_baml::verify::arithmetic::prove(...)` directly.

Not done currently because keeping the boundary at the CLI lets city
work against any installed `tower` (e.g. a system-installed release
build, a CI artifact) without rebuilding both crates together.

---

## Appendix A — Worked example

Source: `tower_of_baml/tests/sample_codebase/`.

```
city tests/sample_codebase /tmp/out -v
```

1. WalkDir yields each entry depth-first.
2. `math/add.py` → classify reads:
   ```python
   def add(x: int, y: int) -> int:
       return x + y
   ```
   → first FunctionDef is `add`, body is one Return, return type is `int`,
   expression uses only int ops → `Arithmetic { func_name: "add" }`.
3. `run_one` builds the command:
   ```
   tower add.py --mode arithmetic -o /tmp/out/math/add.baml -k 5 --model sonnet
   ```
4. Tower returns exit 0; `<dst>/math/add.baml` exists.
5. city writes a `FileReport { path: "math/add.py", classification:
   "arithmetic", detail: "/tmp/out/math/add.baml", func_name: "add" }`.
6. Process repeats for the other ten files. `agents/classify_sentiment.py`
   triggers the http branch (sees `http.client.HTTPSConnection(...)` and
   `.request("POST", ...)` in the body, one `str`-typed param) — city
   runs `tower --mode http` on it; the verifier renders both sides with
   a sentinel, normalizes, and returns `proven_equivalent`.
7. `.city_report.json` written. Summary printed:
   ```
   python files:   11
     arithmetic:   3 ok / 0 fail
     string:       2 ok / 0 fail
     loop:         1 ok / 0 fail
     http:         1 ok / 0 fail
     skipped:      4
   non-py copied:  1
   ```

Total wall time: ~35 seconds for seven tower invocations + a handful of
copies. tower's verification itself is single-digit milliseconds per
file; the LLM call dominates, with http mode adding a few hundred
milliseconds for the monkey-patched Python subprocess and BAML's
`$build_request` call.

## Appendix B — How city differs from tower

| | tower | city |
|---|---|---|
| Scope | one Python file | a whole directory tree |
| Decision | user picks `--mode` | classifier picks mode |
| Verification | runs Z3 | delegates to tower |
| Output | one `.baml` | mirrored tree + report |
| LLM dependency | yes (`claude -p`) | only via tower |
| Z3 dependency | yes (`z3-solver` crate) | none — pure orchestration |

Their dependency graphs reflect this: tower's Cargo.toml has `z3` and
`rustpython-parser`; city's has `walkdir`, `rustpython-parser`,
`serde`, but no z3. The two crates can build and ship independently.
